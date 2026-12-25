# Build an internal Windows engineering candidate. No remote operations.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [string]$NuGetConfig
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$output = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw 'Output directory must be new' }
if ($NuGetConfig) { $NuGetConfig = (Resolve-Path -LiteralPath $NuGetConfig).Path }
function Invoke-CheckedBuild {
    param([string]$Tool, [string[]]$Arguments)
    & $Tool @Arguments
    if ($LASTEXITCODE) { throw "$Tool failed ($LASTEXITCODE)" }
}
function Get-SourceCommit {
    $state = git -C $root status --porcelain
    if ($LASTEXITCODE -or $state) { throw 'Build from a clean worktree' }
    $sha = git -C $root rev-parse HEAD
    if ($LASTEXITCODE -or $sha -notmatch '^[a-f0-9]{40}$') { throw 'Unknown source revision' }
    return $sha
}

$revision = Get-SourceCommit
$version = (Get-Content -LiteralPath "$root/VERSION" -Raw).Trim()
if ($version -notmatch '^\d+(\.\d+)+$') { throw 'Invalid product version' }
New-Item -ItemType Directory -Path $output | Out-Null
$stage = Join-Path $output Sqarvo
$build = @('build','--release','--locked')
Push-Location "$root/frontend/windows"
try {
    $restore = @('restore','Sqarvo.slnx','--locked-mode')
    if ($NuGetConfig) { $restore += @('--configfile',$NuGetConfig) }
    Invoke-CheckedBuild dotnet $restore
    $symbols = @('-p:DebugType=None','-p:DebugSymbols=false')
    Invoke-CheckedBuild dotnet (@('build','Sqarvo.slnx','--no-restore','--no-incremental','-c','Release','-p:Platform=x64') + $symbols)
    # The solution maps x64 to the project's default output folder. PlatformTarget is x64.
    Invoke-CheckedBuild dotnet (@('publish','src/Sqarvo.Desktop','-c','Release','--no-build','--no-restore','-o',$stage,'-p:CopyOutputSymbolsToPublishDirectory=false') + $symbols)
    $desktop = Get-Item "$stage/Sqarvo.exe"
    if ($desktop.VersionInfo.ProductVersion -ne $version) { throw 'Wrong desktop version' }
    $runtime = Get-Content "$stage/Sqarvo.runtimeconfig.json" -Raw | ConvertFrom-Json
    $included = @($runtime.runtimeOptions.includedFrameworks)
    foreach ($framework in 'Microsoft.NETCore.App','Microsoft.WindowsDesktop.App') {
        if (!($included | Where-Object { $_.name -eq $framework -and $_.version -like '10.*' })) {
            throw "Missing self-contained framework $framework"
        }
    }
    foreach ($manifest in '../../backend/Cargo.toml','native/Cargo.toml') {
        $flags = @('--manifest-path',$manifest)
        if ($manifest -like '*backend*') {
            $flags += @('-p','sqarvo-backend-service','-p','sqarvo-mcp','--features','odbc18')
            $files = @('sqarvo-backend.exe','sqarvo-mcp.exe')
        } else {
            $files = @('sqarvo_windows_sql_analysis.dll')
        }
        Invoke-CheckedBuild cargo ($build + $flags)
        $metadata = cargo metadata --format-version 1 --locked --no-deps --manifest-path $manifest
        if ($LASTEXITCODE) { throw 'Cargo metadata failed' }
        $target = ($metadata | ConvertFrom-Json).target_directory
        foreach ($file in $files) {
            Copy-Item -LiteralPath (Join-Path $target "release/$file") -Destination $stage
        }
    }
    $suite = 'tests/Sqarvo.IntegrationTests/bin/Release/net10.0-windows'
    Copy-Item "$stage/sqarvo_windows_sql_analysis.dll" $suite
    Invoke-CheckedBuild dotnet @('tests/Sqarvo.CoreTests/bin/Release/net10.0/Sqarvo.CoreTests.dll')
    Invoke-CheckedBuild dotnet @("$suite/Sqarvo.IntegrationTests.dll",'--abi')
    Copy-Item "$root/LICENSE" $stage
    $sdk = Split-Path (Get-Command dotnet -CommandType Application | Select-Object -First 1).Source
    Copy-Item "$sdk/LICENSE.txt" "$stage/DOTNET-LICENSE.txt"
    Copy-Item "$sdk/ThirdPartyNotices.txt" "$stage/DOTNET-NOTICES.txt"
    Invoke-CheckedBuild python @('-B',"$PSScriptRoot/collect_notices.py",$stage)
    if ((Get-SourceCommit) -ne $revision) { throw 'Source changed during build' }
    $package = "Sqarvo-$version-win-x64-$($revision.Substring(0,12))"
    @("Source $revision", "Version $version", 'Internal verification only. Not for redistribution.') |
        Set-Content -Encoding UTF8 "$stage/BUILD.txt"
    $files = Get-ChildItem $stage -Recurse -File
    foreach ($required in 'Adwaita/COPYRIGHT','Adwaita/NOTICE.md',
        'PresentationFramework.dll','coreclr.dll','ICSharpCode.AvalonEdit.dll','Grpc.Net.Client.dll',
        'Sqarvo.Core.dll','Sqarvo.Infrastructure.dll','Sqarvo.dll','Sqarvo.exe','sqarvo_windows_sql_analysis.dll','sqarvo-backend.exe','sqarvo-mcp.exe') {
        if (!(Test-Path -LiteralPath "$stage/$required" -PathType Leaf)) { throw "Missing $required" }
    }
    if ($files.Name -match '(^R[69]\.|WebView|WinUI|_r6_|[.-]Tests|IntegrationTests|CoreTests|^isolated|sample|probe|\.sqlite|\.pdb$)') {
        throw 'Unexpected file in publish directory'
    }
    $files | Sort-Object FullName | ForEach-Object {
        '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName).Hash,$_.FullName.Substring($stage.Length+1)
    } | Set-Content -Encoding UTF8 "$output/manifest.sha256"
    $zip = "$output/$package.zip"
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($stage,$zip,[IO.Compression.CompressionLevel]::Optimal,$true)
    Get-FileHash -LiteralPath $zip | Format-List
} finally { Pop-Location }
