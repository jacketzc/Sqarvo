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
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$owner = Start-Process -FilePath $dotnet -WorkingDirectory $out -PassThru -ArgumentList @(
    ('"' + "$target.dll" + '"'),$Scenario)
$window = $null
$clock = [Diagnostics.Stopwatch]::StartNew()
try {
    $processCondition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ProcessIdProperty, $owner.Id)
    $windowCondition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::AutomationIdProperty, 'qa.browser')
    $condition = [Windows.Automation.AndCondition]::new($processCondition,$windowCondition)
    do {
        Start-Sleep -Milliseconds 150
        if ($owner.HasExited) { throw 'Host stopped before startup' }
        $window = [Windows.Automation.AutomationElement]::RootElement.FindFirst(
            [Windows.Automation.TreeScope]::Children,$condition)
    } while (!$window -and $clock.Elapsed.TotalSeconds -lt 30)
    if (!$window) { throw 'Browser fixture window unavailable' }
    & "$PSScriptRoot/browser.ps1" -ProcessId $owner.Id -WindowHandle $window.Current.NativeWindowHandle -IsolatedDesktop -Scenario $Scenario
    $code = $LASTEXITCODE
} finally {
    try {
        if (!$owner.HasExited -and $window) {
            $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
        }
    } finally {
        if (!$owner.WaitForExit(15000)) { $owner.Kill(); throw 'Host timeout' }
        if ($owner.ExitCode -or (Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)) { throw 'Host teardown' }
    }
}
exit $code
