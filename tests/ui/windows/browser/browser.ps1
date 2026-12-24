<#
object_tree.tree, object_tree.search.box, object_tree.tree.row.catalog, object_tree.tree.row.group,
objects_page.filter, objects_page.table, objects_page.status, objects_page.toolbar.refresh, objects_page.more
Run from the isolated Windows PowerShell 5.1 STA harness. Proxy owns the fresh process,
test database, watchdog and teardown. Start on Objects with one SQLite session (English).
Browse/Enter/DoubleClick: main has t_first and v_first. Paging: t000..t100, no other tables.
Multi: t_first and t_second, ResultId observes the host's first open. Empty: no main tables.
Retry: after the initial main read failed under a fixture lock, release it before this case.
For activation supply the AutomationId of the external result and its exact accessible name.
#>
param(
    [int]$ProcessId, [switch]$IsolatedDesktop,
    [ValidateSet('Browse','Paging','Retry','Enter','DoubleClick','Multi','Empty')][string]$Scenario = 'Browse',
    [string]$ResultId, [string]$ResultName, [int]$WindowHandle, [switch]$Headless
)
$ErrorActionPreference = 'Stop'
if ($Headless) {
    # Detached browser controls only. Host supplies synthetic RPC replies, never its window entry point.
    $root = (Resolve-Path "$PSScriptRoot/../../../../frontend/windows").Path
    $bin = "$root/src/Sqarvo.Desktop/bin/Release/net10.0-windows/win-x64"
    $dotnet = (Get-Command dotnet.exe).Source
    $sdk = (Get-Content -Raw "$root/global.json" | ConvertFrom-Json).sdk.version
    $csc = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
    if (!(Test-Path "$bin/Sqarvo.dll") -or !(Test-Path $csc)) { 'BLOCKED: build Release x64 first'; exit 3 }
    $out = Join-Path "$root/src/Sqarvo.Desktop/obj" ("browser-" + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $out | Out-Null
    $local = 'Sqarvo','Sqarvo.Core','Sqarvo.Infrastructure','ICSharpCode.AvalonEdit','Grpc.Core.Api',
        'Grpc.Net.Client','Grpc.Net.Common','Google.Protobuf','Microsoft.Extensions.Logging.Abstractions'
    foreach ($name in $local) { Copy-Item -LiteralPath "$bin/$name.dll" -Destination $out }
    $refs = ($local + @('netstandard','System.Private.CoreLib','System.Runtime','System.Console','System.Collections',
        'System.Private.Uri','System.Collections.Immutable','System.Linq','System.ObjectModel','System.ComponentModel',
        'System.ComponentModel.Primitives','System.Threading','System.Threading.Tasks','WindowsBase','System.Xaml',
        'PresentationCore','PresentationFramework','UIAutomationTypes')) | ForEach-Object { "-reference:$bin/$_.dll" }
    $target = "$out/BrowserControls"
    & $dotnet $csc -nologo -noconfig -nostdlib -warnaserror+ -nullable:enable -target:exe -main:BrowserControls `
        -define:BROWSER_CONTROLS "-out:$target.dll" @refs "$PSScriptRoot/BrowserPageTests.cs" `
        "$PSScriptRoot/../inspection/Host.cs" "$PSScriptRoot/../inspection/ShellChecks.cs" `
        "$root/src/Sqarvo.Desktop/Inspection/InspectionSession.cs"
    if ($LASTEXITCODE) { exit 1 }
    '{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
        Set-Content -Encoding Ascii "$target.runtimeconfig.json"
    & $dotnet "$target.dll"
    exit $LASTEXITCODE
}
$timer = [Diagnostics.Stopwatch]::StartNew()
$report = Join-Path ([IO.Path]::GetTempPath()) ("browser-uia-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $report | Out-Null
$case = [ordered]@{test="objects_page.$Scenario"; step='environment'; outcome='BLOCKED'
    expected='isolated fixture process and STA'; actual='unavailable'; duration=0}
function Find-BrowserElement($scope, $id) {
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
    $scope.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
}
function Wait-BrowserElement($scope, $id, $name = '*') {
    $case.step = "locate $id"
    $case.expected = "visible named control matching $name"
    $limit = [Diagnostics.Stopwatch]::StartNew()
    do {
        try {
            $item = Find-BrowserElement $scope $id
            if ($item -and !$item.Current.IsOffscreen -and $item.Current.IsEnabled -and
                $item.Current.Name -and $item.Current.Name -clike $name) { return $item }
        } catch [Windows.Automation.ElementNotAvailableException] { }
        Start-Sleep -Milliseconds 80
    } while ($limit.Elapsed.TotalSeconds -lt 15 -and !$process.HasExited)
    $state = if ($item) {
        "enabled=$($item.Current.IsEnabled) offscreen=$($item.Current.IsOffscreen) named=$([bool]$item.Current.Name)"
    } else { 'absent' }
    Write-Host "UIA $id $state; scope class=$($scope.Current.ClassName) id=$($scope.Current.AutomationId)"
    throw 'UIA condition timed out'
}
function Invoke-BrowserButton($id) {
    $button = Wait-BrowserElement $window $id
    $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
}
function Select-BrowserItem($item) {
    $item.GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Select()
}
function Get-BrowserRow($name) {
    Wait-BrowserElement $grid "objects_page.table.row.$name" "*$name*"
}
function Set-BrowserText($id, $value) {
    $box = Wait-BrowserElement $window $id
    $box.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).SetValue($value)
}
try {
    if (!$IsolatedDesktop -or !$ProcessId -or ![Environment]::UserInteractive -or
        [Threading.Thread]::CurrentThread.ApartmentState -ne 'STA') { throw 'Isolation required' }
    Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Windows.Forms
    $process = Get-Process -Id $ProcessId
    $handle = if ($WindowHandle) { [IntPtr]$WindowHandle } else { $process.MainWindowHandle }
    if (!$handle.ToInt64()) { throw 'No fixture window' }
    $window = [Windows.Automation.AutomationElement]::FromHandle($handle)
    if ($window.Current.ProcessId -ne $ProcessId) { throw 'Wrong fixture window' }
    $activation = $Scenario -in @('Enter','DoubleClick')
    if (($activation -or $Scenario -eq 'Multi') -and (!$ResultId -or !$ResultName)) { throw 'External observer required' }
    $case.outcome = 'FAIL'
    $tree = Wait-BrowserElement $window 'object_tree.tree'
    $grid = Wait-BrowserElement $window 'objects_page.table'
    if ($tree.Current.ControlType -ne [Windows.Automation.ControlType]::Tree -or
        $grid.Current.ControlType -ne [Windows.Automation.ControlType]::DataGrid) { throw 'Unexpected role' }
    $main = Wait-BrowserElement $tree 'object_tree.tree.row.catalog.main' 'main'
    $expand = $main.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern)
    if ($expand.Current.ExpandCollapseState -eq 'Collapsed') { $expand.Expand() }

    if ($Scenario -eq 'Empty') {
        $null = Wait-BrowserElement $window 'objects_page.empty' '(No objects of this kind in this scope)'
    } elseif ($Scenario -eq 'Multi') {
        $first = Get-BrowserRow 't_first'
        $second = Get-BrowserRow 't_second'
        $first.SetFocus()
        Select-BrowserItem $first
        $selection = [Windows.Automation.SelectionItemPattern]::Pattern
        $second.GetCurrentPattern($selection).AddToSelection()
        if (!$first.GetCurrentPattern($selection).Current.IsSelected -or
            !$second.GetCurrentPattern($selection).Current.IsSelected -or
            [Windows.Automation.AutomationElement]::FocusedElement.Current.ProcessId -ne $ProcessId) {
            throw 'Multiple selection required'
        }
        [Windows.Forms.SendKeys]::SendWait('{ENTER}')
        $case.step = 'multi-select Enter'
        $case.expected = 'no dispatch and both rows still selected'
        $limit = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ((Find-BrowserElement $window $ResultId) -or
                !$first.GetCurrentPattern($selection).Current.IsSelected -or
                !$second.GetCurrentPattern($selection).Current.IsSelected) { throw 'Unexpected dispatch or selection' }
            Start-Sleep -Milliseconds 80
        } while ($limit.Elapsed.TotalSeconds -lt 1)
        Select-BrowserItem $first
        $first.SetFocus()
        [Windows.Forms.SendKeys]::SendWait('{ENTER}')
        $opened = Wait-BrowserElement $window $ResultId
        if ($opened.Current.Name -cne $ResultName) { throw 'Single-selection control failed' }
    } elseif ($Scenario -eq 'Retry') {
        Invoke-BrowserButton 'objects_page.retry'
        $null = Get-BrowserRow 't_first'
    } elseif ($Scenario -eq 'Paging') {
        $null = Get-BrowserRow 't000'
        Set-BrowserText 'objects_page.filter' 'T100'
        $null = Wait-BrowserElement $window 'objects_page.empty' 'No matching loaded objects'
        Invoke-BrowserButton 'objects_page.more'
        $null = Get-BrowserRow 't100'
        $null = Wait-BrowserElement $window 'objects_page.status' '*1 of 101*'
    } else {
        $null = Get-BrowserRow 't_first'
        Select-BrowserItem (Wait-BrowserElement $main 'object_tree.tree.row.group.views' 'Views')
        $row = Get-BrowserRow 'v_first'
        if (!$row.Current.HelpText -or $row.Current.HelpText -cnotlike '*main*v_first*') {
            throw 'Missing namespace or action hint'
        }
        if (!$activation) {
            Select-BrowserItem $row
            $case.step = 'view definition'
            $inspector = Wait-BrowserElement $window 'inspector'
            Select-BrowserItem (Wait-BrowserElement $inspector 'inspector.pane_switch.ddl')
            $null = Wait-BrowserElement $inspector 'inspector.object.ddl.copy'
            $definition = Wait-BrowserElement $inspector 'inspector.object.ddl'
            $value = $definition.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current
            if (!$value.IsReadOnly -or $value.Value -notmatch 'v_first' -or $value.Value -notmatch 't_first') {
                throw 'Unexpected SQLite definition'
            }
            Select-BrowserItem (Wait-BrowserElement $inspector 'inspector.pane_switch.info')
            $views = Wait-BrowserElement $main 'object_tree.tree.row.group.views'
            $views.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()
            $null = Wait-BrowserElement $views 'object_tree.tree.row.object.v_first'
            Set-BrowserText 'object_tree.search.box' 'V_FIRST'
            $null = Wait-BrowserElement $tree 'object_tree.tree.row.object.v_first'
            Set-BrowserText 'object_tree.search.box' ''
            Set-BrowserText 'objects_page.filter' 'absent'
            $null = Wait-BrowserElement $window 'objects_page.empty' 'No matching loaded objects'
            Set-BrowserText 'objects_page.filter' 'V_FIRST'
            $null = Get-BrowserRow 'v_first'
            Invoke-BrowserButton 'objects_page.toolbar.refresh'
            $null = Wait-BrowserElement $window 'objects_page.status' '*1 of 1*'
            $filter = Wait-BrowserElement $window 'objects_page.filter'
            if ($filter.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value -cne 'V_FIRST') {
                throw 'Filter reset'
            }
            Select-BrowserItem (Wait-BrowserElement $main 'object_tree.tree.row.group.tables')
            $null = Get-BrowserRow 't_first'
            if (Find-BrowserElement $grid 'objects_page.table.row.v_first') { throw 'Stale view' }
        } else {
            $case.step = $Scenario
            $case.expected = 'single selection opens the requested view in the host'
            if (Find-BrowserElement $window $ResultId) { throw 'Observer already present' }
            Select-BrowserItem $row
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class BrowserInput {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags,int x,int y,int data,IntPtr extra);
}
'@
            if ([BrowserInput]::GetForegroundWindow() -ne $handle) { throw 'Fixture lost focus' }
            if ($Scenario -eq 'Enter') {
                $row.SetFocus()
                [Windows.Forms.SendKeys]::SendWait('{ENTER}')
            } else {
                $point = $row.GetClickablePoint()
                if (![BrowserInput]::SetCursorPos($point.X, $point.Y)) { throw 'No pointer' }
                foreach ($flag in 2,4,2,4) { [BrowserInput]::mouse_event($flag,0,0,0,[IntPtr]::Zero) }
            }
            $opened = Wait-BrowserElement $window $ResultId
            if ($opened.Current.Name -cne $ResultName) { throw 'Wrong target' }
        }
    }
    $case.outcome = 'PASS'
    $case.actual = 'matched'
} catch {
    $case.actual = $_.Exception.GetType().Name
    Write-Output "Test $($case.test) / Step $($case.step) / Expected $($case.expected) / Actual $($case.actual) / Error UIA / Diagnostic $report"
}
$case.duration = [Math]::Round($timer.Elapsed.TotalSeconds, 2)
ConvertTo-Json -InputObject @($case) | Set-Content -Encoding UTF8 (Join-Path $report 'report.json')
Write-Output "UI TEST: $($case.outcome)"
Write-Output "Passed: $([int]($case.outcome -eq 'PASS'))"
Write-Output "Failed: $([int]($case.outcome -eq 'FAIL'))"
Write-Output "Duration: $($case.duration)s"
if ($case.outcome -eq 'BLOCKED') { exit 3 }
if ($case.outcome -ne 'PASS') { exit 1 }
exit 0
