# Builds only the two independent control checks. Never copy this directory into the app.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputDirectory,[string]$NuGetConfig)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
$target = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $target) { throw 'Use a new output directory' }
if ($NuGetConfig) { $NuGetConfig = (Resolve-Path -LiteralPath $NuGetConfig).Path }

function Get-SourceRevision {
    $status = git -C $root status --porcelain
    if ($LASTEXITCODE -or $status) { throw 'Expected a clean worktree' }
    $head = git -C $root rev-parse HEAD
    if ($LASTEXITCODE -or $head -notmatch '^[0-9a-f]{40}$') { throw 'Missing source commit' }
    return $head
}
$revision = Get-SourceRevision
$bundle = Join-Path $target 'G2'
New-Item -ItemType Directory -Path $bundle | Out-Null
Push-Location "$root/frontend/windows"
try {
    foreach ($name in 'grid','editor') {
        $project = "$PSScriptRoot/$name"
        $directory = "$bundle/$name"
        $restore = @('restore',$project,'--locked-mode','-r','win-x64','-p:SelfContained=true')
        if ($NuGetConfig) { $restore += @('--configfile',$NuGetConfig) }
        & dotnet @restore
        if ($LASTEXITCODE) { throw "$name restore failed" }
        & dotnet publish $project -c Release --no-restore -r win-x64 --self-contained true -p:DebugType=None -p:DebugSymbols=false -o $directory
        if ($LASTEXITCODE) { throw "$name build failed" }
        if ($name -eq 'editor') { & "$directory/EditorHost.exe" --check }
        else { & "$directory/GridTests.exe" --core }
        if ($LASTEXITCODE) { throw "$name noninteractive checks failed" }
    }
    if ($revision -ne (Get-SourceRevision)) { throw 'Source changed' }
    $sdk = Split-Path (Get-Command dotnet -CommandType Application | Select-Object -First 1).Source
    Copy-Item "$root/LICENSE","$sdk/LICENSE.txt","$sdk/ThirdPartyNotices.txt" $bundle
    Copy-Item "$PSScriptRoot/manual.md" $bundle
    & python -B "$root/packaging/windows/collect_notices.py" $bundle --controls
    if ($LASTEXITCODE) { throw 'Cannot collect control notices' }
    Set-Content "$bundle/Source.txt" $revision -Encoding ASCII
    Set-Content "$bundle/Editor.cmd" '@"%~dp0editor\EditorHost.exe" --manual' -Encoding ASCII
    Set-Content "$bundle/Grid.cmd" '@"%~dp0grid\GridTests.exe" --manual 10000' -Encoding ASCII
    Set-Content "$bundle/Rows.cmd" '@"%~dp0grid\GridTests.exe" --manual 1000' -Encoding ASCII
    $files = Get-ChildItem $bundle -Recurse -File
    if ($files.Name -match '^sqarvo.*\.exe$|\.sqlite$|\.pdb$') { throw 'Unexpected input' }
    $files | Sort-Object FullName | ForEach-Object {
        '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName).Hash,$_.FullName.Substring($bundle.Length+1)
    } | Set-Content "$target/manifest.sha256" -Encoding UTF8
    $zip = "$target/Sqarvo-G2-win-x64-$($revision.Substring(0,12)).zip"
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($bundle,$zip,[IO.Compression.CompressionLevel]::Optimal,$true)
    Get-FileHash -LiteralPath $zip | Format-List
} finally { Pop-Location }
