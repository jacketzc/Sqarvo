# Compile the page state with synthetic callbacks against the built public metadata contract.
param([Parameter(Mandatory)][string]$Dotnet, [Parameter(Mandatory)][string]$DesktopOutput)
$ErrorActionPreference = 'Stop'
$root = Split-Path (Resolve-Path $Dotnet).Path
$compiler = Join-Path $root "sdk\$(& $Dotnet --version)\Roslyn\bincore\csc.dll"
$refs = Get-ChildItem "$root\packs\Microsoft.NETCore.App.Ref\10.*\ref\net10.0" -Directory |
    Sort-Object FullName -Descending | Select-Object -First 1
$work = Join-Path ([IO.Path]::GetTempPath()) ("browser-page-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
$source = "$PSScriptRoot\..\..\..\..\frontend\windows\src\Sqarvo.Desktop\Browser\BrowserPage.cs"
$references = Get-ChildItem -LiteralPath $refs.FullName -Filter '*.dll' | ForEach-Object { "/reference:$($_.FullName)" }
Copy-Item -LiteralPath "$DesktopOutput\Sqarvo.Infrastructure.dll" -Destination $work
& $Dotnet $compiler /nologo /nullable:enable /warnaserror /target:exe "/out:$work\page.dll" @references `
    "/reference:$work\Sqarvo.Infrastructure.dll" $source "$PSScriptRoot\BrowserPageTests.cs"
if ($LASTEXITCODE) { exit $LASTEXITCODE }
'{"runtimeOptions":{"tfm":"net10.0","framework":{"name":"Microsoft.NETCore.App","version":"10.0.0"}}}' |
    Set-Content -Encoding ASCII "$work\page.runtimeconfig.json"
& $Dotnet "$work\page.dll"
exit $LASTEXITCODE
