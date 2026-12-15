#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BuildDir,
    [Parameter(Mandatory)][string]$EditorRoot,
    [Parameter(Mandatory)][string]$OutputDirectory
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-LocalItem([string]$Path, [switch]$Directory) {
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    if ($full -notmatch '^[A-Za-z]:\\[^:]*$') { throw "Expected a local path: $Path" }
    $item = Get-Item -LiteralPath ([IO.Path]::GetFullPath($full)) -Force
    if ($item.PSIsContainer -ne $Directory.IsPresent) { throw "Unexpected path type: $full" }
    for ($ancestor = $item; $null -ne $ancestor;) {
        if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point: $($ancestor.FullName)"
        }
        $ancestor = if ($ancestor -is [IO.DirectoryInfo]) { $ancestor.Parent } else { $ancestor.Directory }
    }
    $item
}

function Get-PlainFiles([IO.DirectoryInfo]$Directory) {
    foreach ($item in Get-ChildItem -LiteralPath $Directory.FullName -Force) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point: $($item.FullName)"
        }
        if ($item.PSIsContainer) { Get-PlainFiles $item } else { $item }
    }
}

function Get-Hash([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
}

function Get-PropertyArgument([string]$Name) {
    $prefix = "/p:$Name="
    $matches = @($command | Where-Object { $_.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) })
    if ($matches.Count -ne 1) { throw "Expected exactly one build argument for $Name." }
    $matches[0].Substring($prefix.Length)
}

function Invoke-SourceGit([string[]]$Arguments) {
    $result = & git --no-optional-locks -c "safe.directory=$($source.Replace('\','/'))" -C $source @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Source Git check failed: $($Arguments -join ' ')" }
    $result
}

function Assert-X64([string]$Path) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw "Invalid PE: $Path" }
        $reader.BaseStream.Position = 0x3c
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected an x64 PE: $Path"
        }
    } finally {
        $reader.Dispose()
    }
}

$run = Get-LocalItem $BuildDir -Directory
$editor = Get-LocalItem $EditorRoot -Directory
$out = Get-LocalItem $OutputDirectory -Directory
foreach ($inputRoot in $run, $editor) {
    if ($out.FullName.TrimEnd('\') -eq $inputRoot.FullName.TrimEnd('\') -or
        $out.FullName.StartsWith($inputRoot.FullName.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'OutputDirectory must be outside the build and editor inputs.'
    }
}
$commandFile = Get-LocalItem (Join-Path $run.FullName 'command.txt')
$command = @(Get-Content -LiteralPath $commandFile.FullName)
$exitFile = Get-LocalItem (Join-Path $run.FullName 'exit-code.txt')
$buildLog = Get-LocalItem (Join-Path $run.FullName 'build.log')
$binLog = Get-LocalItem (Join-Path $run.FullName 'build.binlog')
if ((Get-Content -LiteralPath $exitFile.FullName -Raw).Trim() -ne '0' -or
    $buildLog.Length -eq 0 -or $binLog.Length -eq 0 -or
    (Get-PropertyArgument Configuration) -ne 'Release' -or (Get-PropertyArgument Platform) -ne 'x64' -or
    (Get-LocalItem (Get-PropertyArgument SqarvoBuildDir) -Directory).FullName.TrimEnd('\') -ne $run.FullName.TrimEnd('\') -or
    (Get-LocalItem (Get-PropertyArgument EditorRoot) -Directory).FullName -ne $editor.FullName) {
    throw 'Expected successful Release x64 build evidence for the supplied build and editor paths.'
}

$project = Get-LocalItem $command[1]
$projectRelative = 'frontend/windows/App/App.vcxproj'
$source = [IO.Path]::GetFullPath((Join-Path $project.DirectoryName '../../..'))
if ($project.FullName -ne (Join-Path $source $projectRelative)) { throw 'Unexpected build project.' }
$sourcePaths = @('frontend/windows/App', 'frontend/windows/Controls', 'frontend/windows/Dependencies.props',
    'frontend/windows/tools/build-app.ps1', 'docs/ui-specification/metrics.toml', 'LICENSE')
$head = Invoke-SourceGit @('rev-parse', '--verify', 'HEAD')
$buildTime = $commandFile.LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ss.fffffffZ')
# The build script records the command before invoking MSBuild, but does not stamp Git.
$reflog = @(Invoke-SourceGit @('reflog', '--format=%H %gD', '--date=unix', 'HEAD'))
$buildSeconds = ([DateTimeOffset]$commandFile.LastWriteTimeUtc).ToUnixTimeSeconds()
$entry = $reflog | Where-Object {
    $_ -match '^[0-9a-f]{40} HEAD@\{(\d+)\}$' -and [long]$Matches[1] -le $buildSeconds
} | Select-Object -First 1
if (-not $entry -or $entry.Split(' ')[0] -ne $head -or
    (Invoke-SourceGit (@('status', '--porcelain', '--untracked-files=all', '--') + $sourcePaths))) {
    throw 'Build source must still be at the clean commit recorded by its reflog at build time.'
}
$tree = Invoke-SourceGit @('rev-parse', '--verify', "$head^{tree}")
$props = Get-LocalItem (Join-Path $source 'frontend/windows/Dependencies.props')
[xml]$dependencies = Get-Content -LiteralPath $props.FullName -Raw
$sdk = [string]$dependencies.Project.PropertyGroup.SqarvoWindowsAppSdkVersion
if ($sdk -notmatch '^\d+\.\d+\.\d+$' -or $dependencies.Project.PropertyGroup.SqarvoPlatformToolset -ne 'v143') {
    throw 'Expected the pinned Windows App SDK and v143 toolset.'
}

$payload = Get-LocalItem (Join-Path $run.FullName 'x64/Release') -Directory
$cache = Get-LocalItem (Get-PropertyArgument RestorePackagesPath) -Directory
if ($cache.FullName -ne (Join-Path $run.FullName 'packages')) { throw 'Expected the per-run NuGet cache.' }
$files = @{}
$dependencyVersions = [ordered]@{}
function Add-Payload([string]$Relative, [string]$SourcePath) {
    if ($files.ContainsKey($Relative)) { throw "Duplicate package path: $Relative" }
    $files.Add($Relative, (Get-LocalItem $SourcePath).FullName)
}

foreach ($file in Get-PlainFiles $payload) {
    $relative = $file.FullName.Substring($payload.FullName.Length + 1)
    if ($file.Extension -eq '.exe' -and $relative -ne 'Sqarvo.exe') {
        # This SDK helper is copied by MSBuild even for the controls app.
        if ($relative -eq 'RestartAgent.exe') {
            $helper = Get-LocalItem (Join-Path $cache.FullName "microsoft.windowsappsdk.foundation/$sdk/runtimes-framework/win-x64/native/RestartAgent.exe")
            if ((Get-Hash $helper.FullName) -eq (Get-Hash $file.FullName)) { continue }
        }
        throw "Unexpected executable: $relative"
    }
    if ($relative -match 'webview2|backend|sqarvo[-_.]?mcp|(?:^|\\)(?:obj|debug|logs?)(?:\\|$)') { continue }
    if ($file.Extension -in '.exe', '.dll', '.pri', '.xbf', '.mui', '.png' -or
        $relative -eq 'Microsoft.UI.Xaml\Assets\map.html') {
        Add-Payload $relative $file.FullName
    }
}
foreach ($name in 'Sqarvo.exe', 'Microsoft.ui.xaml.dll', 'Microsoft.WindowsAppRuntime.dll',
    'Sqarvo.pri', 'App.xbf', 'MainWindow.xbf', 'Scintilla.dll', 'lexilla.dll') {
    if (-not $files.ContainsKey($name)) { throw "Missing Release payload: $name" }
}

foreach ($name in 'scintilla', 'lexilla') {
    $version, $archiveHash = if ($name -eq 'scintilla') {
        '569', 'FDDC637AFA6E3A9205A5AD67C777D711A921ED2797D792F3034010C1BE1539D6'
    } else {
        '555', '713ADA097B7DA0594638E2C5723D8DEA486653C23EC2E0C12631DF7E5B7F0991'
    }
    $archive = Get-LocalItem (Join-Path $editor.Parent.FullName "$name$version.zip")
    $dll = Get-LocalItem (Join-Path $editor.FullName "bin/$name.dll")
    if ((Get-Hash $archive.FullName) -ne $archiveHash -or
        (Get-Hash $dll.FullName) -ne (Get-Hash $files["$name.dll"])) {
        throw "Editor inputs do not match: $name"
    }
    Add-Payload "licenses\$name.txt" (Join-Path $editor.FullName "licenses/$name.txt")
    $dependencyVersions[$name] = @{ archiveVersion = $version; archiveSha256 = $archiveHash }
}

$msbuild = Get-LocalItem $command[0]
if ($msbuild.FullName -notmatch '^(.*\\2022\\[^\\]+)\\MSBuild\\Current\\Bin\\amd64\\MSBuild\.exe$') {
    throw 'Expected the VS 2022 x64 MSBuild recorded by build-app.ps1.'
}
$redist = Get-LocalItem (Join-Path $Matches[1] 'VC/Redist/MSVC') -Directory
$crt = Get-ChildItem -LiteralPath $redist.FullName -Directory |
    Where-Object Name -Match '^14\.\d+\.\d+$' |
    Sort-Object { [version]$_.Name } -Descending |
    Select-Object -First 1
if (-not $crt) { throw 'VC143 redistribution directory is missing.' }
$crtRoot = Get-LocalItem (Join-Path $crt.FullName 'x64/Microsoft.VC143.CRT') -Directory
foreach ($dll in Get-PlainFiles $crtRoot) {
    if ($dll.Extension -eq '.dll') { Add-Payload $dll.Name $dll.FullName }
}
foreach ($name in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    if (-not $files.ContainsKey($name)) { throw "Missing app-local VC143 runtime: $name" }
}
$dependencyVersions['VC143 CRT'] = $crt.Name
foreach ($file in $files.Values) {
    if ([IO.Path]::GetExtension($file) -in '.exe', '.dll') { Assert-X64 $file }
}

foreach ($component in 'base', 'foundation', 'interactiveexperiences', 'winui', 'runtime', 'dwrite') {
    $id = "microsoft.windowsappsdk.$component"
    $dir = Get-LocalItem (Join-Path $cache.FullName "$id/$sdk") -Directory
    $archive = Get-LocalItem (Join-Path $dir.FullName "$id.$sdk.nupkg")
    $dependencyVersions[$id] = @{ version = $sdk; archiveSha256 = Get-Hash $archive.FullName }
    foreach ($notice in 'license.txt', 'NOTICE.txt') {
        $path = Join-Path $dir.FullName $notice
        if (Test-Path -LiteralPath $path) { Add-Payload "licenses\$id-$notice" $path }
    }
}
Add-Payload 'licenses\Sqarvo-LICENSE' (Join-Path $source 'LICENSE')

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$name = "sqarvo-controls-win-x64-$([guid]::NewGuid().ToString('N'))"
$runOutput = Join-Path $out.FullName $name
New-Item -ItemType Directory -Path $runOutput | Out-Null
$package = Join-Path $runOutput 'payload'
New-Item -ItemType Directory -Path $package | Out-Null
$hashes = [ordered]@{}
foreach ($relative in $files.Keys | Sort-Object) {
    $target = Join-Path $package $relative
    [IO.Directory]::CreateDirectory((Split-Path -Parent $target)) | Out-Null
    [IO.File]::Copy($files[$relative], $target, $false)
    $hashes[$relative.Replace('\','/')] = Get-Hash $target
}
[ordered]@{
    scope = 'W1.8 basic controls acceptance only'
    configuration = 'Release'
    architecture = 'x64'
    licenseStatus = 'Available notices only; distribution license review pending.'
    sourceCommit = $head
    sourceTree = $tree
    sourceMethod = 'Clean source at packaging, HEAD corroborated by build-command timestamp and reflog.'
    buildCommandUtc = $buildTime
    buildEvidence = [ordered]@{
        commandSha256 = Get-Hash $commandFile.FullName
        logSha256 = Get-Hash $buildLog.FullName
        binlogSha256 = Get-Hash $binLog.FullName
        exitCode = 0
    }
    dependencies = $dependencyVersions
    payloadSha256 = $hashes
} | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $package 'manifest.json') -Encoding UTF8
$zip = Join-Path $runOutput "$name.zip"
$zipStream = [IO.File]::Open($zip, [IO.FileMode]::CreateNew)
try {
    $archive = [IO.Compression.ZipArchive]::new($zipStream, [IO.Compression.ZipArchiveMode]::Create, $true)
    try {
        foreach ($relative in @($hashes.Keys) + 'manifest.json') {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $archive, (Join-Path $package $relative), $relative) | Out-Null
        }
    } finally { $archive.Dispose() }
} finally { $zipStream.Dispose() }
$zipHash = Get-Hash $zip
[IO.File]::WriteAllText("$zip.sha256", "$zipHash  $name.zip`r`n")
Write-Output "PACKAGE=$zip"
Write-Output "PACKAGE_SHA256=$zipHash"
