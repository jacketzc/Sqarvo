# BrowserFixture uses a fresh file in TEMP, the actual companion and the checked-in protocol.
param([Parameter(Mandatory)][string]$Backend, [Parameter(Mandatory)][string]$AnalysisDll,
    [switch]$IsolatedDesktop, [ValidateSet('Browse','Paging')][string]$Scenario='Browse')
$ErrorActionPreference='Stop'
if (!$IsolatedDesktop -or ![Environment]::UserInteractive -or
    (Get-Process -Name Sqarvo,sqarvo-backend -ErrorAction SilentlyContinue)) { exit 3 }
$root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
$bin = "$root/src/Sqarvo.Desktop/bin/Release/net10.0-windows/win-x64"
$dotnet = (Get-Command dotnet.exe).Source
$sdk = (Get-Content -Raw "$root/global.json" | ConvertFrom-Json).sdk.version
$csc = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
$out = Join-Path ([IO.Path]::GetTempPath()) ("sqarvo-browser-host-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $out | Out-Null
$local = 'Sqarvo','Sqarvo.Core','Sqarvo.Infrastructure','ICSharpCode.AvalonEdit','Grpc.Core.Api',
    'Grpc.Net.Client','Grpc.Net.Common','Google.Protobuf','Microsoft.Extensions.Logging.Abstractions'
foreach ($name in $local) { Copy-Item -LiteralPath "$bin/$name.dll" -Destination $out }
Copy-Item -LiteralPath $AnalysisDll -Destination "$out/sqarvo_windows_sql_analysis.dll"
Copy-Item -LiteralPath $Backend -Destination "$out/sqarvo-backend.exe"
Copy-Item -LiteralPath "$root/tests/Sqarvo.IntegrationTests/bin/Release/net10.0-windows/Sqarvo.IntegrationTests.dll" -Destination $out
$refs = ($local + @('netstandard','System.Private.CoreLib','System.Runtime','System.Console','System.Collections',
    'System.Private.Uri','System.Collections.Immutable','System.Linq','System.ObjectModel','System.ComponentModel',
    'System.ComponentModel.Primitives','System.Threading','System.Threading.Tasks','WindowsBase','System.Xaml','PresentationCore',
    'PresentationFramework','UIAutomationTypes')) | ForEach-Object { "-reference:$bin/$_.dll" }
$target = "$out/BrowserHost"
& $dotnet $csc -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe "-out:$target.dll" @refs "-reference:$out/Sqarvo.IntegrationTests.dll" "$PSScriptRoot/Host.cs"
if ($LASTEXITCODE) { exit 1 }
'{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
    Set-Content -Encoding Ascii "$target.runtimeconfig.json"
$owner = Start-Process -FilePath $dotnet -WorkingDirectory $out -PassThru -ArgumentList @(
    ('"' + "$target.dll" + '"'),$Scenario)
$clock = [Diagnostics.Stopwatch]::StartNew()
try {
    do {
        Start-Sleep -Milliseconds 150
        $owner.Refresh()
        if ($owner.HasExited) { throw 'Host stopped before startup' }
    } while (!$owner.MainWindowHandle.ToInt64() -and $clock.Elapsed.TotalSeconds -lt 30)
    & "$PSScriptRoot/browser.ps1" -ProcessId $owner.Id -IsolatedDesktop -Scenario $Scenario
    $code = $LASTEXITCODE
} finally {
    if (!$owner.HasExited) { $null = $owner.CloseMainWindow() }
    if (!$owner.WaitForExit(15000)) { $owner.Kill(); throw 'Host timeout' }
    if ($owner.ExitCode -or (Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)) { throw 'Host teardown' }
}
exit $code
