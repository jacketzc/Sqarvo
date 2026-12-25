# shell.window. Test genuine startup, normal close and reload using only per-run window.json.
param([switch]$IsolatedDesktop)
$ErrorActionPreference = 'Stop'
if (!$IsolatedDesktop -or ![Environment]::UserInteractive -or
    (Get-Process -Name Sqarvo,sqarvo-backend -ErrorAction SilentlyContinue)) {
    'UI TEST: BLOCKED'
    exit 3
}
$root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
$bin = "$root/src/Sqarvo.Desktop/bin/Release/net10.0-windows/win-x64"
$dotnet = (Get-Command dotnet.exe).Source
$sdk = (Get-Content -Raw "$root/global.json" | ConvertFrom-Json).sdk.version
$compiler = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
$out = Join-Path ([IO.Path]::GetTempPath()) ("sqarvo-geometry-host-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $out | Out-Null
$local = 'Sqarvo','Sqarvo.Core','Sqarvo.Infrastructure','ICSharpCode.AvalonEdit','Grpc.Core.Api',
    'Grpc.Net.Client','Grpc.Net.Common','Google.Protobuf','Microsoft.Extensions.Logging.Abstractions'
foreach ($name in $local) { Copy-Item -LiteralPath "$bin/$name.dll" -Destination $out }
Copy-Item -LiteralPath "$root/tests/Sqarvo.IntegrationTests/bin/Release/net10.0-windows/Sqarvo.IntegrationTests.dll" -Destination $out
$refs = ($local + @('System.Private.CoreLib','System.Runtime','System.Console','System.Collections',
        'System.ObjectModel','System.ComponentModel','System.Threading','WindowsBase',
        'System.Xaml','PresentationCore','PresentationFramework','UIAutomationTypes')) |
        ForEach-Object { "-reference:$bin/$_.dll" }
$target = "$out/Sqarvo.DisplayChecks"
& $dotnet $compiler -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe "-out:$target.dll" @refs "-reference:$out/Sqarvo.IntegrationTests.dll" "$PSScriptRoot/GeometryHost.cs"
if ($LASTEXITCODE) { exit 1 }
'{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
    Set-Content -Encoding Ascii "$target.runtimeconfig.json"
$timer = [Diagnostics.Stopwatch]::StartNew()
& $dotnet "$target.dll"
$code = $LASTEXITCODE
"Duration: $($timer.Elapsed.TotalSeconds)s"
exit $code
