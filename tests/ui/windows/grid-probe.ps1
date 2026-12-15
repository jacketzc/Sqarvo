# Components: data_page.grid, data_page.grid.header, data_page.grid.cell.
param(
    [Parameter(Mandatory)][int]$AppProcessId,
    [Parameter(Mandatory)][string]$ResultPath
)
$ErrorActionPreference = 'Stop'
$result = [ordered]@{ step = ''; expected = ''; actual = ''; error = ''; checks = @() }
$code = 1

function Find-Control($root, $id, $role) {
    $byId = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
    $byRole = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty, $role)
    $root.FindFirst('Descendants', [Windows.Automation.AndCondition]::new($byId, $byRole))
}

function Wait-Check($step, $expected, [scriptblock]$check) {
    $result.step = $step
    $result.expected = $expected
    $result.actual = ''
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        try { $actual = & $check } catch [Windows.Automation.ElementNotAvailableException] { $actual = $null }
        if ($actual) {
            $result.actual = [string]$actual
            $result.checks += "$step - $actual"
            return
        }
        Start-Sleep -Milliseconds 50
    } while ($timer.Elapsed.TotalSeconds -lt 4)
    throw "Timed out waiting for $expected"
}

try {
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $role = [Windows.Automation.ControlType]
    $byPid = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ProcessIdProperty, $AppProcessId)
    $byWindow = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty, $role::Window)
    $windowCondition = [Windows.Automation.AndCondition]::new($byPid, $byWindow)
    $desktop = [Windows.Automation.AutomationElement]::RootElement
    Wait-Check 'Locate fixture' 'Process-owned fixture window' {
        $candidate = $desktop.FindFirst('Children', $windowCondition)
        if ($candidate -and (Find-Control $candidate 'grid-fixture.open.1000.20' $role::Button)) { 'Fixture ready' }
    }
    $window = $desktop.FindFirst('Children', $windowCondition)

    foreach ($size in @('1000.20', '100000.30', '1000000.20', '10000.200')) {
        $open = Find-Control $window "grid-fixture.open.$size" $role::Button
        $open.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Check "Mount $size" 'Named grid with first header and cell' {
            $grid = Find-Control $window 'data_page.grid' $role::Pane
            $header = Find-Control $window 'data_page.grid.header.0' $role::Text
            if ($grid -and $grid.Current.Name -ceq ([string][char]0x6570 + [char]0x636e + [char]0x7f51 + [char]0x683c) -and
                $header -and (Find-Control $grid 'data_page.grid.cell.0.0' $role::Button)) { 'Grid, header and cell available' }
        }
        $grid = Find-Control $window 'data_page.grid' $role::Pane
        $cell = Find-Control $grid 'data_page.grid.cell.0.0' $role::Button
        $cell.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Toggle()
        Wait-Check "Select $size" 'First cell selected' {
            if ($cell.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'On') { 'Selected' }
        }
        (Find-Control $window 'grid-fixture.draft' $role::Button).GetCurrentPattern(
            [Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Check "Draft $size" 'Draft is exposed by the original logical cell' {
            if ($cell.Current.Name -ceq 'draft') { 'Draft visible' }
        }
        (Find-Control $window 'grid-fixture.copy' $role::Button).GetCurrentPattern(
            [Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Check "Copy $size" 'TSV payload contains selected draft' {
            $tsv = Find-Control $window 'grid-fixture.tsv' $role::Text
            if ($tsv -and $tsv.Current.Name -ceq 'draft') { 'Draft TSV read' }
        }

        $scroll = $grid.GetCurrentPattern([Windows.Automation.ScrollPattern]::Pattern)
        $before = @($grid.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition) |
            Where-Object { $_.Current.AutomationId -like 'data_page.grid.cell.*' } |
            ForEach-Object { $_.GetRuntimeId() -join '.' })
        $scroll.SetScrollPercent(100, 100)
        $rows, $columns = $size.Split('.')
        $last = "data_page.grid.cell.$([int]$rows - 1).$([int]$columns - 1)"
        Wait-Check "Scroll $size" 'Last logical cell exists and first binding is gone' {
            $tail = Find-Control $grid $last $role::Button
            if ($tail -and -not (Find-Control $grid 'data_page.grid.cell.0.0' $role::Button)) { $tail.Current.AutomationId }
        }
        Wait-Check "Reuse interactive cell $size" 'A live button peer is reused at a new address' {
            $tail = Find-Control $grid $last $role::Button
            $firstSlot = $grid.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition) |
                Where-Object { $_.Current.AutomationId -like 'data_page.grid.cell.*' -and ($before -contains ($_.GetRuntimeId() -join '.')) } |
                Select-Object -First 1
            if ($tail -and $firstSlot -and
                $tail.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'Off') {
                'Button reused; the new address is unselected'
            }
        }
        $scroll.SetScrollPercent(0, 0)
        Wait-Check "Restore $size" 'First logical cell is still selected' {
            $first = Find-Control $grid 'data_page.grid.cell.0.0' $role::Button
            if ($first -and $first.Current.Name -ceq 'draft' -and $first.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'On') { 'Selection restored' }
        }
        (Find-Control $window 'grid-fixture.close' $role::Button).GetCurrentPattern(
            [Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Check "Release $size" 'Grid and header removed' {
            if (-not (Find-Control $window 'data_page.grid' $role::Pane) -and
                -not (Find-Control $window 'data_page.grid.header.0' $role::Text)) { 'Unmounted' }
        }
    }
    (Find-Control $window 'grid-fixture.limit' $role::Button).GetCurrentPattern(
        [Windows.Automation.InvokePattern]::Pattern).Invoke()
    Wait-Check 'Slot budget exceeded' 'Accessible viewport limit and no realized cells' {
        $limit = Find-Control $window 'data_page.grid.viewport_limit' $role::Text
        if ($limit -and $limit.Current.Name -and -not $limit.Current.IsOffscreen -and
            -not (Find-Control $window 'data_page.grid.cell.0.0' $role::Button)) { $limit.Current.Name }
    }
    (Find-Control $window 'grid-fixture.fit' $role::Button).GetCurrentPattern(
        [Windows.Automation.InvokePattern]::Pattern).Invoke()
    Wait-Check 'Slot budget recovered' 'Original page becomes usable when viewport fits' {
        if (-not (Find-Control $window 'data_page.grid.viewport_limit' $role::Text) -and
            (Find-Control $window 'data_page.grid.cell.0.0' $role::Button)) { 'Cell available again' }
    }
    $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    $code = 0
} catch {
    $result.error = $_.Exception.Message
} finally {
    $result | ConvertTo-Json | Set-Content -LiteralPath $ResultPath -Encoding UTF8
}
exit $code
