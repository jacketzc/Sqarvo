param(
    [ValidateSet('Debug', 'Release')][string]$Configuration = 'Release',
    [Parameter(Mandatory)][string]$PackageSource,
    [string]$BuildRoot = [IO.Path]::GetTempPath()
)

$ErrorActionPreference = 'Stop'
$source = Get-Item -LiteralPath $PackageSource
if (-not $source.PSIsContainer -or $source.FullName.StartsWith('\\')) {
    throw 'PackageSource must be a local NuGet feed directory.'
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$msbuild = & $vswhere -latest -products '*' -version '[17.0,18.0)' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'MSBuild/Current/Bin/amd64/MSBuild.exe' |
    Select-Object -First 1
if (-not $msbuild) { throw 'VS 2022 x64 MSBuild and C++ tools are required.' }

$windows = Split-Path $PSScriptRoot
$project = Join-Path $windows 'App/App.vcxproj'
$root = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BuildRoot)
$runId = [guid]::NewGuid().ToString('N').Substring(0, 12)
$run = Join-Path $root "sqw1-$runId"
$cache = Join-Path $run 'packages'
New-Item -ItemType Directory -Path $cache | Out-Null

# Restore uses this dedicated feed configuration and an empty per-run package cache.
$config = Join-Path $run 'NuGet.Config'
$feed = [Security.SecurityElement]::Escape($source.FullName)
@"
<configuration>
  <packageSources><clear /><add key="offline" value="$feed" /></packageSources>
  <fallbackPackageFolders><clear /></fallbackPackageFolders>
</configuration>
"@ | Set-Content -LiteralPath $config -Encoding UTF8

$argsForBuild = @(
    $project, '/restore', '/m', '/nologo', '/nr:false',
    "/p:Configuration=$Configuration", '/p:Platform=x64',
    "/p:SqarvoBuildDir=$run/",
    "/p:RestoreConfigFile=$config", "/p:RestoreSources=$($source.FullName)",
    "/p:RestorePackagesPath=$cache", '/p:RestoreNoHttpCache=true',
    "/bl:$run/build.binlog", '/fl', "/flp:LogFile=$run/build.log;Verbosity=normal"
)
@($msbuild) + $argsForBuild | Set-Content -LiteralPath (Join-Path $run 'command.txt')
& $msbuild @argsForBuild
$code = $LASTEXITCODE
Set-Content -LiteralPath (Join-Path $run 'exit-code.txt') -Value $code
Write-Host "Build evidence: $run"
exit $code
