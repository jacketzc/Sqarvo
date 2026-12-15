#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ArchiveDirectory,
    [Parameter(Mandatory)][string]$IntermediateDirectory,
    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'
$components = @(
    @{
        Name = 'scintilla'; Version = '569'; Archive = 'scintilla569.zip'
        Url = 'https://www.scintilla.org/scintilla569.zip'
        Hash = 'FDDC637AFA6E3A9205A5AD67C777D711A921ED2797D792F3034010C1BE1539D6'
        BuildDirectory = 'win32'; Dll = 'Scintilla.dll'
    },
    @{
        Name = 'lexilla'; Version = '555'; Archive = 'lexilla555.zip'
        Url = 'https://www.scintilla.org/lexilla555.zip'
        Hash = '713ADA097B7DA0594638E2C5723D8DEA486653C23EC2E0C12631DF7E5B7F0991'
        BuildDirectory = 'src'; Dll = 'lexilla.dll'
    }
)

$archiveRoot = (Get-Item -LiteralPath $ArchiveDirectory).FullName
$worktree = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../..'))
$buildRoot = Join-Path $worktree 'build'
$intermediate = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($IntermediateDirectory)
if ((Split-Path -Parent $intermediate) -ne $buildRoot -or (Test-Path -LiteralPath $intermediate)) {
    throw "Choose a new directory directly under $buildRoot."
}

if (-not $VerifyOnly) {
    if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64' -or $env:VCToolsVersion -ne '14.44.35207' -or
        $env:WindowsSDKVersion -notmatch '^10\.0\.26100\.0\\?$') {
        throw 'Initialize VS 2022 Build Tools for x64 with MSVC 14.44.35207 and SDK 10.0.26100.0.'
    }
    $nmake = (Get-Command nmake.exe -CommandType Application).Source
    $dumpbin = (Get-Command dumpbin.exe -CommandType Application).Source
    $sdkWinrt = Join-Path $env:WindowsSdkDir 'Include/10.0.26100.0/winrt'
    if (-not (Test-Path -LiteralPath (Join-Path $sdkWinrt 'wrl.h') -PathType Leaf)) {
        throw "Missing SDK header: $sdkWinrt/wrl.h"
    }
    Write-Host "x64 MSVC $env:VCToolsVersion SDK $env:WindowsSDKVersion NMake $nmake"
}

$null = New-Item -ItemType Directory -Path $buildRoot -Force
if ((Get-Item -LiteralPath $buildRoot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw "Build root must be a local directory: $buildRoot"
}
$null = New-Item -ItemType Directory -Path $intermediate
$sources = Join-Path $intermediate 'source'
$null = New-Item -ItemType Directory -Path $sources
foreach ($component in $components) {
    $archive = Join-Path $intermediate $component.Archive
    Copy-Item -LiteralPath (Join-Path $archiveRoot $component.Archive) -Destination $archive
    $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
    if ($actual -ne $component.Hash) {
        throw "SHA-256 mismatch for $($component.Archive): expected $($component.Hash), got $actual"
    }
    Write-Host "Verified $($component.Url) SHA-256 $actual"
}

foreach ($component in $components) {
    Expand-Archive -LiteralPath (Join-Path $intermediate $component.Archive) -DestinationPath $sources
    $source = Join-Path $sources $component.Name
    $version = (Get-Content -LiteralPath (Join-Path $source 'version.txt') -Raw).Trim()
    if ($version -ne $component.Version) {
        throw "Unexpected $($component.Name) version: $version"
    }
    Get-Item -LiteralPath (Join-Path $source 'License.txt') | Out-Null
    Write-Host "Checked $($component.Name) version.txt ($version) and License.txt"
}
if ($VerifyOnly) {
    return
}

$previousInclude = $env:INCLUDE
$previousCl = $env:CL
$previousClTail = $env:_CL_
try {
    $env:INCLUDE = "$previousInclude;$sdkWinrt"
    $env:CL = $null
    $env:_CL_ = '/MP2'
    foreach ($component in $components) {
        $source = Join-Path $sources $component.Name
        $makefile = "$($component.Name).mak"
        Push-Location -LiteralPath (Join-Path $source $component.BuildDirectory)
        try {
            Write-Host "Building in ${PWD}: nmake /f $makefile all (CL tail /MP2)"
            & $nmake /f $makefile all
            $code = $LASTEXITCODE
            Write-Host "NMake $makefile exit code $code"
            if ($code -ne 0) {
                throw "$makefile failed with exit code $code."
            }
        } finally {
            Pop-Location
        }
        $dll = Join-Path $source "bin/$($component.Dll)"
        $headers = & $dumpbin /headers $dll
        if ($LASTEXITCODE -ne 0 -or -not ($headers -match '^\s*8664 machine\s')) {
            throw "Expected an x64 DLL: $dll"
        }
        Write-Host "Verified x64 PE: $dll"
    }
} finally {
    $env:INCLUDE = $previousInclude
    $env:CL = $previousCl
    $env:_CL_ = $previousClTail
}

$output = Join-Path $intermediate 'out'
$bin = New-Item -ItemType Directory -Path (Join-Path $output 'bin')
$include = New-Item -ItemType Directory -Path (Join-Path $output 'include')
$licenses = New-Item -ItemType Directory -Path (Join-Path $output 'licenses')
foreach ($component in $components) {
    $source = Join-Path $sources $component.Name
    Copy-Item -LiteralPath (Join-Path $source "bin/$($component.Dll)") -Destination $bin.FullName
    Copy-Item -LiteralPath (Join-Path $source 'include') -Recurse -Destination (Join-Path $include.FullName $component.Name)
    Copy-Item -LiteralPath (Join-Path $source 'License.txt') -Destination (Join-Path $licenses.FullName "$($component.Name).txt")
}
Write-Host "Editor libraries ready: $output"
