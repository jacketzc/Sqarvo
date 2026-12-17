# Compile a private synthetic host against an x64 Release Desktop build and the current ABI.
# Default execution is headless. No App startup, desktop interaction, database or clipboard.
param([Parameter(Mandatory)][string]$AnalysisDll)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
$bin = "$root/src/Sqarvo.Desktop/bin/x64/Release/net10.0-windows/win-x64"
$dotnet = (Get-Command dotnet.exe).Source
$sdk = (Get-Content -Raw "$root/global.json" | ConvertFrom-Json).sdk.version
$csc = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
if (!(Test-Path "$bin/Sqarvo.dll") -or !(Test-Path $csc) -or !(Test-Path -LiteralPath $AnalysisDll)) {
    'BLOCKED: build Desktop and SQL Analysis with pinned tools first'
    exit 3
}
$out = Join-Path $PSScriptRoot ("obj/host-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $out | Out-Null
$local = 'Sqarvo','Sqarvo.Core','Sqarvo.Infrastructure','ICSharpCode.AvalonEdit','Grpc.Core.Api',
    'Grpc.Net.Client','Grpc.Net.Common','Google.Protobuf','Microsoft.Extensions.Logging.Abstractions'
foreach ($name in $local) { Copy-Item -LiteralPath "$bin/$name.dll" -Destination $out }
Copy-Item -LiteralPath $AnalysisDll -Destination "$out/sqarvo_windows_sql_analysis.dll"
$refs = ($local + @('netstandard','System.Private.CoreLib','System.Runtime','System.Console','System.Collections',
    'System.Private.Uri','System.Collections.Immutable','System.Linq','System.ObjectModel','System.ComponentModel',
    'System.ComponentModel.Primitives','System.Threading','System.Threading.Tasks','WindowsBase','System.Xaml','PresentationCore',
    'PresentationFramework','UIAutomationTypes')) | ForEach-Object { "-reference:$bin/$_.dll" }
$target = "$out/InspectorHost"
& $dotnet $csc -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe "-out:$target.dll" @refs "$PSScriptRoot/Host.cs" "$root/src/Sqarvo.Desktop/Inspection/InspectionSession.cs"
if ($LASTEXITCODE) { exit 1 }
'{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
    Set-Content -Encoding Ascii "$target.runtimeconfig.json"
& $dotnet "$target.dll"
if ($LASTEXITCODE) { exit 1 }
"HostDll=$target.dll"
