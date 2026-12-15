param(
    [ValidateSet('Debug', 'Release')][string]$Configuration = 'Release',
    [Parameter(Mandatory)][string]$PackageSource,
    [Parameter(Mandatory)][string]$EditorRoot,
    [string]$BuildRoot = [IO.Path]::GetTempPath(),
    [switch]$ControlsAcceptance,
    [string]$EditorManifest,
    [switch]$GridFixture,
    [string]$Python = 'python'
)

$ErrorActionPreference = 'Stop'
if ($GridFixture -and $ControlsAcceptance) {
    throw 'The synthetic grid fixture cannot be used for the controls package.'
}
$source = Get-Item -LiteralPath $PackageSource
if (-not $source.PSIsContainer -or $source.FullName.StartsWith('\\')) {
    throw 'PackageSource must be a local NuGet feed directory.'
}

$editor = Get-Item -LiteralPath $EditorRoot
if (-not $editor.PSIsContainer -or $editor.FullName.StartsWith('\')) {
    throw 'EditorRoot must be a local editor dependency output directory.'
}
foreach ($relativePath in 'include/scintilla/Scintilla.h', 'include/lexilla/Lexilla.h',
    'bin/Scintilla.dll', 'bin/lexilla.dll') {
    if (-not (Test-Path -LiteralPath (Join-Path $editor.FullName $relativePath) -PathType Leaf)) {
        throw "EditorRoot is missing $relativePath."
    }
}
$repo = Resolve-Path (Join-Path $PSScriptRoot '../../..')
function Get-CleanBuildSource {
    $dirty = & git --no-optional-locks -C $repo.Path status --porcelain --untracked-files=all
    if ($LASTEXITCODE -ne 0 -or $dirty) { throw 'Controls acceptance requires a clean source worktree.' }
    $ids = & git -C $repo.Path rev-parse --verify HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read source commit.' }
    $tree = & git -C $repo.Path rev-parse --verify "$ids^{tree}"
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read source tree.' }
    "$ids $tree"
}

if ($ControlsAcceptance) {
    if ($Configuration -ne 'Release' -or -not $EditorManifest) {
        throw 'Controls acceptance requires Release and -EditorManifest.'
    }
    $sourceBefore = Get-CleanBuildSource
    $packager = Join-Path $PSScriptRoot 'package-controls.ps1'
    $editorBefore = & $packager -EditorRoot $editor.FullName -EditorManifest $EditorManifest -CheckEditor
}

$metrics = Get-Content -Raw -LiteralPath (Join-Path $repo 'docs/ui-specification/metrics.toml')
$compact = [regex]::Match($metrics, '(?ms)^\[tier\.compact\][^\r\n]*\r?\n(.*?)(?=^\[|\z)').Groups[1].Value
function Get-CompactMetric([string]$Name) {
    $match = [regex]::Match($compact, "(?m)^${Name}\s*=\s*([1-9][0-9]*)\s*(?:#.*)?$")
    if (-not $match.Success) { throw "Missing or invalid compact metric $Name." }
    $match.Groups[1].Value
}
$fontDip = Get-CompactMetric 'font_data_cell'
$fontWeight = Get-CompactMetric 'font_weight_ui'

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
    "/p:EditorRoot=$($editor.FullName)", "/p:EditorFontDip=$fontDip", "/p:EditorFontWeight=$fontWeight",
    "/p:RestoreConfigFile=$config", "/p:RestoreSources=$($source.FullName)",
    "/p:RestorePackagesPath=$cache", '/p:RestoreNoHttpCache=true',
    "/bl:$run/build.binlog", '/fl', "/flp:LogFile=$run/build.log;Verbosity=normal"
)
if ($GridFixture) {
    & $Python -I -B -X utf8 (Join-Path $windows 'Resources/generate_resources.py') --out (Join-Path $run 'WindowsResources.g.h')
    if ($LASTEXITCODE -ne 0) { throw 'Grid fixture resource generation failed.' }
    $argsForBuild += '/p:SqarvoGridFixture=true'
}
@($msbuild) + $argsForBuild | Set-Content -LiteralPath (Join-Path $run 'command.txt')
& $msbuild @argsForBuild
$msbuildCode = $LASTEXITCODE
$code = $msbuildCode
Set-Content -LiteralPath (Join-Path $run 'msbuild-exit-code.txt') -Value $msbuildCode
try {
    if ($ControlsAcceptance -and $msbuildCode -eq 0) {
        $code = 1
        $editorAfter = & $packager -EditorRoot $editor.FullName -EditorManifest $EditorManifest -CheckEditor
        if ((Get-CleanBuildSource) -ne $sourceBefore -or $editorAfter -ne $editorBefore) {
            throw 'Source or editor inputs changed during build.'
        }
        $commit, $tree = $sourceBefore.Split(' ')
        @{
            sourceCommit = $commit
            sourceTree = $tree
            editorManifestSha256 = $editorBefore
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'controls-source.json') -Encoding UTF8
        & $packager -BuildDir $run -EditorRoot $editor.FullName -EditorManifest $EditorManifest -RecordBuildInventory
        $code = 0
    }
} catch {
    Write-Error -ErrorRecord $_ -ErrorAction Continue
} finally {
    Set-Content -LiteralPath (Join-Path $run 'exit-code.txt') -Value $code
    Write-Host "Build evidence: $run"
}
exit $code
