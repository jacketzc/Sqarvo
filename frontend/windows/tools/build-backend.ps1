<#
.SYNOPSIS
Builds the Windows x64 Rust backend and MCP executables from backend/Cargo.lock.
.DESCRIPTION
Requires an installed x64 MSVC Rust toolchain and Visual Studio C++ build tools
with the Windows SDK. Run from an x64 Developer PowerShell if needed.
-Offline uses the existing Cargo dependency cache. Each invocation uses a
fresh build directory under OutputDirectory and prints the manifest path on
success. The manifest identifies both executables relative to its directory.
.EXAMPLE
.\frontend\windows\tools\build-backend.ps1 -Configuration Debug -Offline -OutputDirectory 'C:\builds\sqarvo'
#>
[CmdletBinding()]
param(
    [ValidateSet('Debug', 'Release')]
    [string] $Configuration = 'Release',

    [ValidateNotNullOrEmpty()]
    [string] $OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) 'sqarvo-backend-builds'),

    [switch] $Offline
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$target = 'x86_64-pc-windows-msvc'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../..')).ProviderPath
$outputRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$backend = Join-Path $root 'backend'
$lockfile = Join-Path $backend 'Cargo.lock'
$lockHash = (Get-FileHash -LiteralPath $lockfile -Algorithm SHA256).Hash
$version = (Get-Content -LiteralPath (Join-Path $root 'VERSION') -Raw).Trim()

$commit = git -C $root rev-parse --verify HEAD
if ($LASTEXITCODE -ne 0) { throw "git rev-parse failed (exit $LASTEXITCODE)." }
$sourceChanges = git -C $root status --porcelain -- backend proto VERSION
if ($LASTEXITCODE -ne 0) { throw "git status failed (exit $LASTEXITCODE)." }

$cargo = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue
if (-not $cargo) {
    $cargoHome = $env:CARGO_HOME
    if (-not $cargoHome) { $cargoHome = Join-Path $env:USERPROFILE '.cargo' }
    $cargo = Get-Command (Join-Path $cargoHome 'bin/cargo.exe') -CommandType Application
}
$rustc = Join-Path (Split-Path -Parent $cargo.Source) 'rustc.exe'

Push-Location -LiteralPath $backend
try {
    # Prevent rustup from fetching a missing toolchain during version checks.
    $previousAutoInstall = $env:RUSTUP_AUTO_INSTALL
    $env:RUSTUP_AUTO_INSTALL = '0'
    try {
        $rustVersion = & $rustc -Vv
        if ($LASTEXITCODE -ne 0) { throw "rustc -Vv failed (exit $LASTEXITCODE)." }
        if ($rustVersion -notcontains "host: $target") {
            throw "Select an installed $target Rust toolchain."
        }
        $cargoVersion = & $cargo.Source -V
        if ($LASTEXITCODE -ne 0) { throw "cargo -V failed (exit $LASTEXITCODE)." }

        $runName = 'build-' + [guid]::NewGuid().ToString('N')
        $runDirectory = Join-Path $outputRoot $runName
        New-Item -ItemType Directory -Path $runDirectory | Out-Null
        $features = 'sqarvo-backend-service/odbc18,sqarvo-mcp/odbc18'
        $buildArgs = @(
            'build', '--locked', '--target', $target, '--target-dir', $runDirectory,
            '-p', 'sqarvo-backend-service', '-p', 'sqarvo-mcp', '--bins',
            '--features', $features
        )
        $profileDirectory = 'debug'
        if ($Configuration -eq 'Release') {
            $buildArgs += '--release'
            $profileDirectory = 'release'
        }
        if ($Offline) { $buildArgs += '--offline' }

        Write-Host "Building backend and MCP ($Configuration, $target, offline=$([bool]$Offline))."
        & $cargo.Source @buildArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)." }
    }
    finally {
        $env:RUSTUP_AUTO_INSTALL = $previousAutoInstall
    }
}
finally {
    Pop-Location
}

$artifacts = foreach ($name in 'sqarvo-backend.exe', 'sqarvo-mcp.exe') {
    $relativePath = "$target/$profileDirectory/$name"
    $artifact = Get-Item -LiteralPath (Join-Path $runDirectory $relativePath)
    if ($artifact.PSIsContainer -or $artifact.Length -eq 0) {
        throw "Missing or empty executable: $name."
    }
    [ordered]@{
        path = $relativePath
        bytes = $artifact.Length
        sha256 = (Get-FileHash -LiteralPath $artifact.FullName -Algorithm SHA256).Hash
    }
}
$manifest = [ordered]@{
    version = $version
    commit = $commit
    sourceDirty = [bool]$sourceChanges
    lockfileSha256 = $lockHash
    rustc = $rustVersion -join "`n"
    cargo = $cargoVersion
    target = $target
    configuration = $Configuration
    features = $features.Split(',')
    offline = [bool]$Offline
    artifacts = @($artifacts)
}
$manifestPath = Join-Path $runDirectory 'build-info.json'
$manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $manifestPath -Encoding UTF8
Write-Output $manifestPath
