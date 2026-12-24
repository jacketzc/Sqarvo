# Run after building Sqarvo.slnx. Compile a headless STA check against the actual
# product DLLs and BAML, without changing the solution or starting the app.
param([ValidateSet('Debug', 'Release')] [string] $Configuration = 'Release', [switch] $Tree)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
$bin = "$root/src/Sqarvo.Desktop/bin/$Configuration/net10.0-windows/win-x64"
$out = if ($Tree) { "$PSScriptRoot/obj/tree" } else { "$PSScriptRoot/obj/checks" }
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
$source = @("$PSScriptRoot/DisplayChecks.cs")
if ($Tree) {
    # Reuse the inspection host's in-memory metadata fixture, never its entry point.
    $source = '-main:TreeChecks',"$PSScriptRoot/TreeChecks.cs",
        "$PSScriptRoot/../inspection/Host.cs","$PSScriptRoot/../inspection/ShellChecks.cs"
    foreach ($name in 'Sqarvo.Infrastructure','ICSharpCode.AvalonEdit','Google.Protobuf','Grpc.Core.Api',
        'Grpc.Net.Client','Grpc.Net.Common','Microsoft.Extensions.Logging.Abstractions') {
        Copy-Item -LiteralPath "$bin/$name.dll" -Destination $out -Force
        $refs += "-reference:$bin/$name.dll"
    }
    $refs += "-reference:$bin/System.Private.Uri.dll","-reference:$bin/System.Linq.dll",
        "-reference:$bin/System.ComponentModel.Primitives.dll","-reference:$bin/netstandard.dll",
        "-reference:$bin/System.Collections.Immutable.dll","-reference:$bin/System.Threading.Tasks.dll"
}
$target = "$out/Sqarvo.DisplayChecks"
& $dotnet $compiler -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe "-out:$target.dll" @refs @source
if ($LASTEXITCODE) { exit 1 }
'{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
    Set-Content -Encoding Ascii "$target.runtimeconfig.json"
& $dotnet "$target.dll"
exit $LASTEXITCODE
