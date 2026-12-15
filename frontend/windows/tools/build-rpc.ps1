[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$BuildDir,
    [ValidateSet('Debug', 'Release')]
    [string]$Configuration = 'Release',
    [ValidateRange(1, 128)]
    [int]$Parallel = 4,
    [string]$InstalledDir,
    [string]$VcpkgRoot = $env:VCPKG_ROOT,
    [string]$VisualStudio
)

$ErrorActionPreference = 'Stop'

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    Write-Host ('> "{0}" {1}' -f $Program, (($Arguments | ForEach-Object { '"' + $_ + '"' }) -join ' '))
    & $Program @Arguments
    $code = $LASTEXITCODE
    Write-Host "Exit code: $code"
    if ($code -ne 0) { exit $code }
}

if (-not $VisualStudio) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $VisualStudio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $VisualStudio) { throw 'Visual Studio x64 C++ Build Tools were not found.' }
}
$VisualStudio = (Resolve-Path -LiteralPath $VisualStudio).Path
$msvcVersion = '14.44.35207'
$sdkVersion = '10.0.26100.0'
Push-Location (Join-Path $VisualStudio 'Common7\Tools')
try {
    $devCommand = "VsDevCmd.bat -no_logo -arch=x64 -host_arch=x64 -vcvars_ver=$msvcVersion -winsdk=$sdkVersion && set"
    $devEnvironment = & $env:ComSpec /d /c $devCommand
    if ($LASTEXITCODE -ne 0) {
        throw "VsDevCmd failed with exit code $LASTEXITCODE for MSVC $msvcVersion and Windows SDK ${sdkVersion}."
    }
} finally {
    Pop-Location
}
$devVariables = @{}
foreach ($line in $devEnvironment) {
    if ($line -match '^([^=]+)=(.*)$') {
        $devVariables[$Matches[1]] = $Matches[2]
    }
}
$actualMsvc = ([string]$devVariables['VCToolsVersion']).TrimEnd('\')
$actualSdk = ([string]$devVariables['WindowsSDKVersion']).TrimEnd('\')
if ($actualMsvc -ne $msvcVersion -or $actualSdk -ne $sdkVersion) {
    throw "Expected MSVC $msvcVersion and Windows SDK $sdkVersion, but VsDevCmd selected MSVC '$actualMsvc' and Windows SDK '$actualSdk'."
}
foreach ($variable in $devVariables.GetEnumerator()) {
    [Environment]::SetEnvironmentVariable($variable.Key, $variable.Value, 'Process')
}

$cmakeRoot = Join-Path $VisualStudio 'Common7\IDE\CommonExtensions\Microsoft\CMake'
$cmake = Join-Path $cmakeRoot 'CMake\bin\cmake.exe'
$ctest = Join-Path $cmakeRoot 'CMake\bin\ctest.exe'
$ninja = Join-Path $cmakeRoot 'Ninja\ninja.exe'
if (-not $VcpkgRoot) { $VcpkgRoot = Join-Path $VisualStudio 'VC\vcpkg' }
$toolchain = Join-Path (Resolve-Path -LiteralPath $VcpkgRoot).Path 'scripts\buildsystems\vcpkg.cmake'
$source = Split-Path -Parent $PSScriptRoot
$build = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BuildDir)

$options = @('-S', $source, '-B', $build, '-G', 'Ninja Multi-Config',
    "-DCMAKE_MAKE_PROGRAM=$ninja", "-DCMAKE_TOOLCHAIN_FILE=$toolchain",
    '-DVCPKG_TARGET_TRIPLET=x64-windows')
if ($InstalledDir) {
    $installed = (Resolve-Path -LiteralPath $InstalledDir).Path
    $options += @('-DVCPKG_MANIFEST_INSTALL=OFF', "-DVCPKG_INSTALLED_DIR=$installed")
} else {
    $options += @('-DVCPKG_MANIFEST_INSTALL=ON', "-DVCPKG_INSTALLED_DIR=$build/vcpkg_installed")
}

Invoke-Checked $cmake $options
Invoke-Checked $cmake @('--build', $build, '--config', $Configuration, '--parallel', $Parallel)
Invoke-Checked $ctest @('--test-dir', $build, '-C', $Configuration, '--output-on-failure')
