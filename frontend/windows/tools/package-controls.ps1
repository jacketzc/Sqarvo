#Requires -Version 5.1
[CmdletBinding()]
# EditorManifest is independent evidence supplied by Proxy after running the
# reviewed editor builder. Use UTF-8 JSON mapping every file under EditorRoot
# (including bin, include and licenses), with slash-separated relative keys,
# to its 64-digit SHA256. Keep the manifest outside EditorRoot.
param(
    [Parameter(Mandatory, ParameterSetName='Package')]
    [Parameter(Mandatory, ParameterSetName='Record')][string]$BuildDir,
    [Parameter(Mandatory)][string]$EditorRoot,
    [Parameter(Mandatory)][string]$EditorManifest,
    [Parameter(Mandatory, ParameterSetName='Package')][string]$OutputDirectory,
    [Parameter(Mandatory, ParameterSetName='Editor')][switch]$CheckEditor,
    [Parameter(Mandatory, ParameterSetName='Record')][switch]$RecordBuildInventory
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

function Get-Inventory([IO.DirectoryInfo]$Root) {
    $inventory = [ordered]@{}
    foreach ($file in Get-PlainFiles $Root | Sort-Object FullName) {
        $key = $file.FullName.Substring($Root.FullName.Length + 1).Replace('\','/')
        $inventory.Add($key, (Get-Hash $file.FullName))
    }
    $inventory
}

function Assert-Inventory($Actual, $Expected, [string]$Label) {
    $entries = @($Expected.PSObject.Properties)
    if ($Actual.Count -ne $entries.Count) { throw "$Label inventory file count differs." }
    foreach ($entry in $entries) {
        if ($entry.Value -isnot [string] -or $entry.Value -notmatch '^[0-9a-f]{64}$' -or
            $Actual[$entry.Name] -ne $entry.Value) {
            throw "$Label inventory mismatch: $($entry.Name)"
        }
    }
}

$editor = Get-LocalItem $EditorRoot -Directory
$editorEvidence = Get-LocalItem $EditorManifest
$editorEvidenceHash = Get-Hash $editorEvidence.FullName
$editorFiles = Get-Inventory $editor
Assert-Inventory $editorFiles (Get-Content -Raw -LiteralPath $editorEvidence.FullName | ConvertFrom-Json) 'Editor'
if ($CheckEditor) {
    Write-Output $editorEvidenceHash
    return
}

$run = Get-LocalItem $BuildDir -Directory
if (-not $RecordBuildInventory) {
    $out = Get-LocalItem $OutputDirectory -Directory
    foreach ($inputRoot in $run, $editor) {
        if ($out.FullName.TrimEnd('\') -eq $inputRoot.FullName.TrimEnd('\') -or
            $out.FullName.StartsWith($inputRoot.FullName.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw 'OutputDirectory must be outside the build and editor inputs.'
        }
    }
}
$commandFile = Get-LocalItem (Join-Path $run.FullName 'command.txt')
$command = @(Get-Content -LiteralPath $commandFile.FullName)
$msbuildExitFile = Get-LocalItem (Join-Path $run.FullName 'msbuild-exit-code.txt')
if (-not $RecordBuildInventory) {
    $exitFile = Get-LocalItem (Join-Path $run.FullName 'exit-code.txt')
    if ((Get-Content -LiteralPath $exitFile.FullName -Raw).Trim() -ne '0') {
        throw 'Controls build did not complete successfully.'
    }
}
$buildLog = Get-LocalItem (Join-Path $run.FullName 'build.log')
$binLog = Get-LocalItem (Join-Path $run.FullName 'build.binlog')
if ((Get-Content -LiteralPath $msbuildExitFile.FullName -Raw).Trim() -ne '0' -or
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
$stamp = Get-LocalItem (Join-Path $run.FullName 'controls-source.json')
$stampHash = Get-Hash $stamp.FullName
$recordedSource = Get-Content -Raw -LiteralPath $stamp.FullName | ConvertFrom-Json
$head = Invoke-SourceGit @('rev-parse', '--verify', 'HEAD')
$tree = Invoke-SourceGit @('rev-parse', '--verify', "$head^{tree}")
if ($head -ne $recordedSource.sourceCommit -or $tree -ne $recordedSource.sourceTree -or
    $editorEvidenceHash -ne $recordedSource.editorManifestSha256 -or
    (Invoke-SourceGit @('status', '--porcelain', '--untracked-files=all'))) {
    throw 'Source checkout or editor evidence differs from the controls build.'
}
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

$buildFiles = Get-Inventory $payload
$evidenceHashes = [ordered]@{
    command = Get-Hash $commandFile.FullName
    log = Get-Hash $buildLog.FullName
    binlog = Get-Hash $binLog.FullName
    msbuildExitCode = Get-Hash $msbuildExitFile.FullName
}
$inventoryPath = Join-Path $run.FullName 'controls-inventory.json'
if (-not $RecordBuildInventory) {
    $inventoryFile = Get-LocalItem $inventoryPath
    $record = Get-Content -Raw -LiteralPath $inventoryFile.FullName | ConvertFrom-Json
    if ($record.sourceStampSha256 -ne $stampHash) { throw 'Build source stamp differs from inventory.' }
    Assert-Inventory $buildFiles $record.buildOutput 'Build output'
    Assert-Inventory $evidenceHashes $record.buildEvidence 'Build evidence'
}
foreach ($name in 'scintilla', 'lexilla') {
    $dll = "$name.dll"
    if (-not $editorFiles.Contains("bin/$dll") -or
        $buildFiles[$dll] -ne $editorFiles["bin/$dll"]) {
        throw "Editor runtime does not match independent evidence: $dll"
    }
    if (-not $editorFiles.Contains("licenses/$name.txt")) { throw "Missing editor license evidence: $name" }
    Add-Payload "licenses\$name.txt" (Join-Path $editor.FullName "licenses/$name.txt")
}
$dependencyVersions['Editor'] = [ordered]@{
    reviewedBuilderCommit = '0ff25babe4e9b8b0595353c88bc711b526250952'
    independentManifestSha256 = $editorEvidenceHash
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
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$sdkFiles = @{}
$sha256 = [Security.Cryptography.SHA256]::Create()
try {
    foreach ($component in 'base', 'foundation', 'interactiveexperiences', 'winui', 'runtime', 'dwrite') {
        $id = "microsoft.windowsappsdk.$component"
        $dir = Get-LocalItem (Join-Path $cache.FullName "$id/$sdk") -Directory
        $archive = Get-LocalItem (Join-Path $dir.FullName "$id.$sdk.nupkg")
        $dependencyVersions[$id] = [ordered]@{ version = $sdk; archiveSha256 = Get-Hash $archive.FullName }
        $nuget = [IO.Compression.ZipFile]::OpenRead($archive.FullName)
        try {
            foreach ($entry in $nuget.Entries) {
                $notice = $entry.FullName -in 'license.txt', 'NOTICE.txt'
                if (-not $notice -and
                    $entry.FullName -notmatch '^(?:runtimes-framework|runtimes)/win-x64/native/.+\.(dll|exe|mui|pri|png|html)$') {
                    continue
                }
                $stream = $entry.Open()
                try { $digest = [BitConverter]::ToString($sha256.ComputeHash($stream)).Replace('-', '') }
                finally { $stream.Dispose() }
                if ($notice) {
                    $relative = "licenses\$id-$($entry.Name)"
                    Add-Payload $relative (Join-Path $dir.FullName $entry.Name)
                    if ((Get-Hash $files[$relative]) -ne $digest) { throw "SDK notice differs from archive: $relative" }
                } else {
                    $relative = $entry.FullName -replace '^(?:runtimes-framework|runtimes)/win-x64/native/', ''
                    $sdkFiles["$relative|$digest"] = $true
                }
            }
        } finally { $nuget.Dispose() }
    }
} finally { $sha256.Dispose() }

$appFiles = @('Sqarvo.exe', 'Sqarvo.pri', 'App.xbf', 'MainWindow.xbf', 'Scintilla.dll', 'lexilla.dll')
foreach ($relative in $buildFiles.Keys) {
    $extension = [IO.Path]::GetExtension($relative)
    if ($relative -match 'webview2' -and $extension -ne '.exe') { continue }
    if ($relative -eq 'RestartAgent.exe' -and $sdkFiles.ContainsKey("$relative|$($buildFiles[$relative])")) {
        continue
    }
    if ($relative -notin $appFiles) {
        if ($extension -in '.pdb', '.ilk', '.lib', '.exp', '.winmd', '.obj', '.log', '.config') { continue }
        if ($extension -notin '.dll', '.mui', '.pri', '.png', '.html' -or
            -not $sdkFiles.ContainsKey("$relative|$($buildFiles[$relative])")) {
            throw "Unexpected or unmatched build output: $relative"
        }
    }
    Add-Payload ($relative.Replace('/','\')) (Join-Path $payload.FullName $relative)
}
foreach ($required in $appFiles + @('Microsoft.ui.xaml.dll', 'Microsoft.WindowsAppRuntime.dll')) {
    if (-not $files.ContainsKey($required)) { throw "Missing Release payload: $required" }
}
foreach ($file in $files.Values) {
    if ([IO.Path]::GetExtension($file) -in '.exe', '.dll') { Assert-X64 $file }
}
Add-Payload 'licenses\Sqarvo-LICENSE' (Join-Path $source 'LICENSE')

$payloadHashes = [ordered]@{}
foreach ($relative in $files.Keys | Sort-Object) {
    $key = $relative.Replace('\','/')
    $payloadHashes[$key] = Get-Hash $files[$relative]
    if ($editorFiles.Contains($key) -and $key -in 'licenses/scintilla.txt', 'licenses/lexilla.txt' -and
        $payloadHashes[$key] -ne $editorFiles[$key]) { throw "Editor license changed: $key" }
    if ($buildFiles.Contains($key) -and $payloadHashes[$key] -ne $buildFiles[$key]) {
        throw "Build output changed during validation: $key"
    }
}
$dependencyRecord = $dependencyVersions | ConvertTo-Json -Depth 5 -Compress
if ($RecordBuildInventory) {
    $json = [ordered]@{
        sourceStampSha256 = $stampHash
        buildOutput = $buildFiles
        buildEvidence = $evidenceHashes
        payload = $payloadHashes
        dependencies = $dependencyRecord
    } | ConvertTo-Json -Depth 5
    $stream = [IO.File]::Open($inventoryPath, [IO.FileMode]::CreateNew)
    $writer = [IO.StreamWriter]::new($stream)
    try { $writer.WriteLine($json) } finally { $writer.Dispose() }
    return
}
Assert-Inventory $payloadHashes $record.payload 'Package payload'
if ($record.dependencies -cne $dependencyRecord) { throw 'Dependency sources differ from build inventory.' }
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
    $key = $relative.Replace('\','/')
    $hashes[$key] = Get-Hash $target
    if ($hashes[$key] -ne $payloadHashes[$key]) { throw "Payload changed during copy: $key" }
}
[ordered]@{
    scope = 'W1.8 basic controls acceptance only'
    configuration = 'Release'
    architecture = 'x64'
    licenseStatus = 'Available notices only; distribution license review pending.'
    sourceCommit = $head
    sourceTree = $tree
    sourceMethod = 'Clean source SHA and tree recorded before and after build.'
    buildEvidence = [ordered]@{
        inventorySha256 = Get-Hash $inventoryFile.FullName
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
