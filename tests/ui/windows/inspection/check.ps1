# Compile a private synthetic host against an x64 Release Desktop build and the current ABI.
# Default execution is headless. No App startup, desktop interaction, database or clipboard.
[CmdletBinding(DefaultParameterSetName = 'Full')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Full')][string]$AnalysisDll,
    [Parameter(Mandatory, ParameterSetName = 'Switches')][switch]$SwitchesOnly
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
$bin = "$root/src/Sqarvo.Desktop/bin/Release/net10.0-windows/win-x64"
$dotnet = (Get-Command dotnet.exe).Source
$sdk = (Get-Content -Raw "$root/global.json" | ConvertFrom-Json).sdk.version
$csc = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
if (!(Test-Path "$bin/Sqarvo.dll") -or !(Test-Path $csc)) {
    'BLOCKED: build Desktop with the pinned SDK first'
    exit 3
}
if (!$SwitchesOnly -and !(Test-Path -LiteralPath $AnalysisDll)) {
    'BLOCKED: build SQL Analysis for the full inspector check'
    exit 3
}
$out = Join-Path $PSScriptRoot ("obj/host-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $out | Out-Null
$local = 'Sqarvo','Sqarvo.Core','Sqarvo.Infrastructure','ICSharpCode.AvalonEdit','Grpc.Core.Api',
    'Grpc.Net.Client','Grpc.Net.Common','Google.Protobuf','Microsoft.Extensions.Logging.Abstractions'
foreach ($name in $local) { Copy-Item -LiteralPath "$bin/$name.dll" -Destination $out }
if (!$SwitchesOnly) {
    Copy-Item -LiteralPath $AnalysisDll -Destination "$out/sqarvo_windows_sql_analysis.dll"
}
$refs = ($local + @('netstandard','System.Private.CoreLib','System.Runtime','System.Console','System.Collections',
    'System.Private.Uri','System.Collections.Immutable','System.Linq','System.ObjectModel','System.ComponentModel',
    'System.ComponentModel.Primitives','System.Threading','System.Threading.Tasks','WindowsBase','System.Xaml','PresentationCore',
    'PresentationFramework','UIAutomationTypes')) | ForEach-Object { "-reference:$bin/$_.dll" }
$target = "$out/InspectorHost"
& $dotnet $csc -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe "-out:$target.dll" @refs "$PSScriptRoot/Host.cs" "$PSScriptRoot/ShellChecks.cs" "$root/src/Sqarvo.Desktop/Inspection/InspectionSession.cs"
if ($LASTEXITCODE) { exit 1 }
'{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
    Set-Content -Encoding Ascii "$target.runtimeconfig.json"
$hostArgs = @()
if ($SwitchesOnly) { $hostArgs = @('--switches-only') }
& $dotnet "$target.dll" @hostArgs
if ($LASTEXITCODE) { exit 1 }
"HostDll=$target.dll"
