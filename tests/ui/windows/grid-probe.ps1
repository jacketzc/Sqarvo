# Components: data_page.grid, data_page.grid.header, data_page.grid.cell.
param(
    [Parameter(Mandatory)][int]$AppProcessId,
    [Parameter(Mandatory)][string]$ResultPath
)
$ErrorActionPreference = 'Stop'
$result = [ordered]@{ step = ''; expected = ''; actual = ''; error = ''; checks = @(); samples = @() }
$code = 1

function Record-Sample($phase) {
    $app = [Diagnostics.Process]::GetProcessById($AppProcessId)
    try {
        $app.Refresh()
        $result.samples += [ordered]@{
            page = $page
            size = $size
            phase = $phase
            privateBytes = $app.PrivateMemorySize64
            workingSetBytes = $app.WorkingSet64
            handles = $app.HandleCount
        }
    } finally {
        $app.Dispose()
    }
}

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

function Assert-NoGridItem($reason, [int]$row, [int]$column, [switch]$Invalid) {
    $result.step = "GridPattern $reason ($row,$column) page $page"
    $result.expected = 'No item for this address'
    $result.actual = ''
    $item = $null
    try {
        $item = $pattern.GetItem($row, $column)
        $result.actual = 'No item'
    } catch [Windows.Automation.ElementNotAvailableException] {
        $result.actual = 'Element unavailable'
    } catch [ArgumentException] {
        if (-not $Invalid) { throw }
        $result.actual = 'Invalid address'
    }
    if ($null -ne $item) {
        $result.actual = 'Unexpected item'
        throw 'GridPattern returned an unavailable cell'
    }
    $result.checks += "$($result.step) - $($result.actual)"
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

    $page = 0
    $size = ''
    Record-Sample 'baseline'
    foreach ($size in @('1000.20', '100000.30', '1000000.20', '10000.200', '1000.20')) {
        ++$page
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
        $rows, $columns = [int[]]$size.Split('.')
        $result.step = "GridPattern page $page ($size)"
        $result.expected = 'Native DataGrid with GridPattern'
        $result.actual = ''
        $provider = Find-Control $window 'data_page.grid.provider' $role::DataGrid
        $pattern = $provider.GetCurrentPattern([Windows.Automation.GridPattern]::Pattern)
        Wait-Check "GridPattern page $page ($size)" 'Logical dimensions and same first button' {
            $info = $pattern.Current
            $first = $pattern.GetItem(0, 0)
            if ($info.RowCount -eq $rows -and $info.ColumnCount -eq $columns -and
                $first -and [Windows.Automation.Automation]::Compare($first, $cell)) {
                "$($info.RowCount) x $($info.ColumnCount), same first button"
            }
        }
        Assert-NoGridItem 'negative row' -1 0 -Invalid
        Assert-NoGridItem 'past last column' 0 $columns -Invalid
        Assert-NoGridItem 'offscreen end' ($rows - 1) ($columns - 1)
        Wait-Check "Fresh page $page ($size)" 'Original header, value and no selection' {
            $header = Find-Control $window 'data_page.grid.header.0' $role::Text
            if ($header -and $header.Current.Name -ceq 'Column 0' -and
                $cell.Current.Name -ceq 'R0C0' -and $cell.Current.IsEnabled -and
                $cell.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'Off') {
                'Column 0, R0C0, Off'
            }
        }
        Record-Sample 'mounted'
        $selectedSlot = $cell.GetRuntimeId() -join '.'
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
        $last = "data_page.grid.cell.$([int]$rows - 1).$([int]$columns - 1)"
        Wait-Check "Scroll $size" 'Last logical cell exists and first binding is gone' {
            $tail = Find-Control $grid $last $role::Button
            if ($tail -and -not (Find-Control $grid 'data_page.grid.cell.0.0' $role::Button)) { $tail.Current.AutomationId }
        }
        Assert-NoGridItem 'recycled origin' 0 0
        Wait-Check "GridPattern end $size" 'Same last button after scrolling' {
            $tail = Find-Control $grid $last $role::Button
            $item = $pattern.GetItem(($rows - 1), ($columns - 1))
            if ($tail -and $item -and [Windows.Automation.Automation]::Compare($item, $tail)) { $last }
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
        Wait-Check "Rebind selected button $size" 'Same slot exposes its new address, value and Off state' {
            $id = $cell.Current.AutomationId
            if ($id -cmatch '^data_page\.grid\.cell\.(\d+)\.(\d+)$') {
                $row = [int]$Matches[1]
                $column = [int]$Matches[2]
                $rebound = Find-Control $grid $id $role::Button
                $header = Find-Control $window "data_page.grid.header.$column" $role::Text
                if ($row -gt 0 -and $row -lt [int]$rows -and $column -lt [int]$columns -and
                    $header -and $header.Current.Name -ceq "Column $column" -and
                    $rebound -and ($rebound.GetRuntimeId() -join '.') -ceq $selectedSlot -and
                    [Windows.Automation.Automation]::Compare($pattern.GetItem($row, $column), $rebound) -and
                    $rebound.Current.Name -ceq "R${row}C$column" -and $rebound.Current.IsEnabled -and
                    $rebound.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'Off') {
                    "$selectedSlot -> $id, R${row}C$column, Off"
                }
            }
        }
        Record-Sample 'scrolled'
        $scroll.SetScrollPercent(0, 0)
        Wait-Check "Restore $size" 'First logical cell is still selected' {
            $first = Find-Control $grid 'data_page.grid.cell.0.0' $role::Button
            if ($first -and $first.Current.Name -ceq 'draft' -and $first.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'On') { 'Selection restored' }
        }
        Wait-Check "GridPattern restore $size" 'Original button with its draft' {
            $item = $pattern.GetItem(0, 0)
            if ($item -and $item.Current.Name -ceq 'draft' -and
                [Windows.Automation.Automation]::Compare($item, $cell)) { 'Same button, draft' }
        }
        # Keep the same pattern that just returned the restored draft through both release checks.
        $provider = $cell = $scroll = $grid = $null
        [GC]::Collect()
        [GC]::WaitForPendingFinalizers()
        (Find-Control $window 'grid-fixture.close' $role::Button).GetCurrentPattern(
            [Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Check "Release page $page ($size)" 'Grid, header and first cell removed' {
            if (-not (Find-Control $window 'data_page.grid.provider' $role::DataGrid) -and
                -not (Find-Control $window 'data_page.grid' $role::Pane) -and
                -not (Find-Control $window 'data_page.grid.header.0' $role::Text) -and
                -not (Find-Control $window 'data_page.grid.cell.0.0' $role::Button)) { 'Unmounted' }
        }
        Wait-Check "Native release page $page ($size)" 'All tracked controls expired for this page' {
            $close = Find-Control $window 'grid-fixture.close' $role::Button
            $result.actual = $close.Current.ItemStatus
            if ($result.actual -cmatch "^page=$page root=0/1 scroll=0/1 headers=0/[1-9]\d* cells=0/[1-9]\d*$") {
                $result.actual
            }
        }
        # A torn-down WinUI bridge can fail before GetItem reaches the peer.
        # Only this stale call, after independent proof of release, may report E_FAIL.
        try {
            Assert-NoGridItem 'unmounted' 0 0
        } catch [Runtime.InteropServices.COMException] {
            $hr = $_.Exception.HResult
            if ($hr -ne 0x80004005) { throw }
            $result.actual = 'Old GridPattern returned E_FAIL (0x{0:X8}) after native release' -f $hr
            $result.checks += "$($result.step) - $($result.actual)"
        }
        $pattern = $null
        [GC]::Collect()
        [GC]::WaitForPendingFinalizers()
        Record-Sample 'released'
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
    $result | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $ResultPath -Encoding UTF8
}
exit $code
