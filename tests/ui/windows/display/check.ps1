# Run after building Sqarvo.Desktop. Compile a headless STA check against the actual
# product DLLs and BAML, without changing the solution or starting the app.
param([ValidateSet('Debug', 'Release')] [string] $Configuration = 'Release')
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
$bin = "$root/src/Sqarvo.Desktop/bin/x64/$Configuration/net10.0-windows/win-x64"
$out = "$PSScriptRoot/obj/checks"
New-Item -ItemType Directory -Path $out -Force | Out-Null
$dotnet = (Get-Command dotnet.exe).Source
$sdk = (Get-Content -Raw "$root/global.json" | ConvertFrom-Json).sdk.version
$compiler = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
if (!(Test-Path $compiler) -or !(Test-Path "$bin/Sqarvo.dll")) {
    Write-Output "BLOCKED: require SDK $sdk and $Configuration x64 Desktop build"
    exit 3
}
Copy-Item "$bin/Sqarvo.dll","$bin/Sqarvo.Core.dll" -Destination $out -Force
$refs = 'System.Private.CoreLib','System.Runtime','System.Console','System.Collections',
        'System.ObjectModel','System.ComponentModel','System.Threading','WindowsBase',
        'System.Xaml','PresentationCore','PresentationFramework','UIAutomationTypes',
        'Sqarvo','Sqarvo.Core' | ForEach-Object { "-reference:$bin/$_.dll" }
$target = "$out/Sqarvo.DisplayChecks"
& $dotnet $compiler -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe "-out:$target.dll" @refs "$PSScriptRoot/DisplayChecks.cs"
if ($LASTEXITCODE) { exit 1 }
'{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
    Set-Content -Encoding Ascii "$target.runtimeconfig.json"
& $dotnet "$target.dll"
exit $LASTEXITCODE
