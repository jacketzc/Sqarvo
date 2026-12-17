# inspector, inspector.header.restore, inspector.pane_switch.info, inspector.pane_switch.ddl,
# inspector.object.info.columns.row, inspector.column.back, inspector.object.ddl.warning,
# inspector.object.ddl.copy, inspector.object.ddl.enlarge, inspector.object.ddl.snapshot
# Windows PowerShell STA, after check.ps1. No clipboard or database access.
param([Parameter(Mandatory)][string]$HostDll, [switch]$IsolatedDesktop)
$ErrorActionPreference = 'Stop'
$clock = [Diagnostics.Stopwatch]::StartNew()
$run = Join-Path $PSScriptRoot ("obj/run-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $run | Out-Null
$result = [ordered]@{test='inspector'; outcome='BLOCKED'; duration=0; step='environment'
    expected='isolated STA, synthetic host and SDK'; actual='unavailable'}
$process = $null
function Wait-InspectorState($description, [scriptblock]$probe) {
    $result.step = $description
    $result.expected = $description
    $wait = [Diagnostics.Stopwatch]::StartNew()
    do {
        try {
            $found = & $probe
            if ($found) { return $found }
        } catch [Windows.Automation.ElementNotAvailableException] {}
        Start-Sleep -Milliseconds 60
    } while (!$process.HasExited -and $wait.Elapsed.TotalSeconds -lt 8 -and $clock.Elapsed.TotalSeconds -lt 60)
    throw "Timeout waiting for $description"
}
function Find-InspectorElement($id, $scope = $window) {
    $condition = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
    $scope.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
}
function Get-InspectorElement($id, $scope = $window) {
    Wait-InspectorState $id { Find-InspectorElement $id $scope }
}
function Invoke-InspectorButton($id) {
    $button = Get-InspectorElement $id
    if (!$button.Current.Name -or !$button.Current.IsEnabled) { throw "Unavailable $id" }
    $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
}
function Test-InspectorText($scope) {
    $editor = Find-InspectorElement 'inspector.object.ddl' $scope
    if (!$editor) { return $false }
    $value = $editor.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current
    $value.IsReadOnly -and $value.Value -ceq $formatted
}
try {
    if (!$IsolatedDesktop -or ![Environment]::UserInteractive -or
        [Threading.Thread]::CurrentThread.ApartmentState -ne 'STA' -or
        !(Test-Path -LiteralPath $HostDll -PathType Leaf)) { throw 'Test prerequisites missing' }
    Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
    $dotnet = (Get-Command dotnet.exe).Source
    $result.outcome = 'FAIL'
    $process = Start-Process -FilePath $dotnet -PassThru -WorkingDirectory $run -ArgumentList @(
        ('"' + (Resolve-Path -LiteralPath $HostDll).Path + '"'), '--isolated-uia')
    $pidFilter = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
    $window = Wait-InspectorState 'synthetic host' {
        $w = [Windows.Automation.AutomationElement]::RootElement.FindFirst([Windows.Automation.TreeScope]::Children, $pidFilter)
        if ($w -and $w.Current.AutomationId -eq 'qa.inspection') { $w }
    }
    $panel = Get-InspectorElement 'inspector'
    $row = Get-InspectorElement 'inspector.object.info.columns.row' $panel
    if ($row.Current.Name -notlike 'id*INT') { throw 'Column name/type missing' }
    $group = (Get-InspectorElement 'inspector.object.info.columns' $panel).GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern)
    if ($group.Current.ExpandCollapseState -ne 'Expanded') { throw 'Fields initially closed' }
    $group.Collapse()
    $null = Wait-InspectorState 'collapsed fields' { $group.Current.ExpandCollapseState -eq 'Collapsed' }
    $group.Expand()
    Invoke-InspectorButton 'inspector.object.info.columns.row'
    $null = Get-InspectorElement 'inspector.column' $panel
    Invoke-InspectorButton 'inspector.column.back'
    $null = Get-InspectorElement 'inspector.object.info.columns.row' $panel
    (Get-InspectorElement 'inspector.pane_switch.ddl').GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Select()
    $formatted = 'CREATE TABLE t (','    id INT,','    x TEXT',')' -join [char]10
    $null = Wait-InspectorState 'read-only formatted text' { Test-InspectorText $panel }
    $warning = (Get-InspectorElement 'inspector.object.ddl.warning' $panel).Current.Name
    if ($warning -notmatch 'fixture' -or $warning -notmatch 'v7') { throw 'Source missing' }
    if (!(Get-InspectorElement 'inspector.object.ddl.copy' $panel).Current.IsEnabled) { throw 'Raw copy unavailable' }
    Invoke-InspectorButton 'inspector.object.ddl.enlarge'
    $snapshot = Wait-InspectorState 'owned snapshot' {
        $owned = Find-InspectorElement 'inspector.object.ddl.snapshot' $window
        if ($owned) { return $owned }
        foreach ($w in [Windows.Automation.AutomationElement]::RootElement.FindAll([Windows.Automation.TreeScope]::Children, $pidFilter)) {
            if ($w.Current.AutomationId -eq 'inspector.object.ddl.snapshot') { return $w }
        }
    }
    $null = Wait-InspectorState 'frozen display' { Test-InspectorText $snapshot }
    Invoke-InspectorButton 'qa.preview'
    $null = Wait-InspectorState 'same name in temp' { (Find-InspectorElement 'inspector.header.catalog' $panel).Current.Name -eq 'temp' }
    $null = Get-InspectorElement 'inspector.object.info.columns.row' $panel
    Invoke-InspectorButton 'inspector.header.restore'
    $null = Wait-InspectorState 'restore DDL' { Test-InspectorText $panel }
    Invoke-InspectorButton 'qa.disconnect'
    $null = Wait-InspectorState 'empty panel' { !(Find-InspectorElement 'inspector.header.name' $panel) }
    if (!(Test-InspectorText $snapshot) -or
        (Get-InspectorElement 'inspector.object.ddl.warning' $snapshot).Current.Name -cne $warning -or
        (Get-InspectorElement 'inspector.header.catalog' $snapshot).Current.Name -ne 'main') { throw 'Snapshot changed' }
    $close = [Windows.Automation.WindowPattern]::Pattern
    $snapshot.GetCurrentPattern($close).Close()
    $window.GetCurrentPattern($close).Close()
    if (!$process.WaitForExit(5000) -or $process.ExitCode -ne 0) { throw 'Host lifetime or RPC count' }
    $result.actual = $result.expected = 'snapshot preserved, host exited, four reads'
    $result.outcome = 'PASS'
} catch {
    $result.actual = $_.Exception.Message
} finally {
    if ($process -and !$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
    $result.duration = $clock.Elapsed.TotalSeconds
    ConvertTo-Json -InputObject @($result) | Set-Content -Encoding UTF8 "$run/report.json"
}
"UI TEST: $($result.outcome)"
"Passed: $([int]($result.outcome -eq 'PASS'))"
"Failed: $([int]($result.outcome -eq 'FAIL'))"
"Duration: $($result.duration)s"
if ($result.outcome -eq 'PASS') { exit 0 }
"Test: inspector / Step: $($result.step) / Expected: $($result.expected) / Actual: $($result.actual) / Error: $($result.actual) / Diagnostic: $run"
if ($result.outcome -eq 'BLOCKED') { exit 3 }
exit 1
