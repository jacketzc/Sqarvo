# W1.6 independent Windows grid acceptance

Component IDs are `data_page.grid`, `data_page.grid.header` and `data_page.grid.cell`.
The fixture generates display values on demand for 1,000 × 20, 100,000 × 30,
1,000,000 × 20 and 10,000 × 200. It exercises the host without a database.

## Build and mount

Build a separate x64 Release fixture from the repository root using Windows
PowerShell 5.1. Supply the local NuGet feed, verified editor output, and a
Python 3.11+ executable. The generated header lives in the new build directory.

```powershell
frontend/windows/tools/build-app.ps1 -Configuration Release -PackageSource $feed -EditorRoot $editor -GridFixture -Python $python
```

The switch compiles the grid fixture and its drag regression assertions.
The fixture reads the compact grid metrics from the generated catalog.
It is excluded from normal builds and cannot be combined with
`-ControlsAcceptance`. Use the build evidence path printed by the script
as `$build` below.

The reusable host accepts a UI-thread cache reader, a viewport slot budget
and a sparse draft budget. The caller owns page identity, typed edits and
clipboard publication. For acceptance, the fixture exposes the TSV payload
through a text control and keeps the system clipboard untouched.

## Run in the designated acceptance session

Run the shared isolated runner with its grid scenario.

```powershell
tests/ui/windows/run-shell.ps1 -Scenario Grid -AppPath "$build\x64\Release\Sqarvo.exe"
```

The probe closes the fixture via WindowPattern. Inspect the per-run
`uia.json` for completed checks and `report.json` for the exit status.

The probe runs all four sizes, then reopens 1,000 × 20 in the same process.
Each mount must start with `Column 0`, `R0C0` and Toggle Off. After selection,
draft and TSV checks, the probe scrolls both axes to the end. It reads the
selected button's new logical ID and resolves it again under the grid.
That button must have the same runtime ID, the new cell and column names,
enabled state and Toggle Off. Scrolling back must restore the original
draft and selection. The probe uses native UIA patterns without global input.

The outer WinUI Grid exposes a DataGrid peer (`data_page.grid.provider`).
The nested Pane (`data_page.grid`) still supplies ScrollPattern. On each
mount the probe requires GridPattern on the DataGrid, checks its full logical
row and column counts and compares GetItem results with the native Toggle
buttons by UIA identity. It checks the origin, the last cell, the rebound
slot and the restored draft. A negative row, a column beyond the end and
offscreen addresses must yield no cell. GetItem only searches the current
pool and never scrolls or creates an offscreen control.

## Release and resource evidence

Before closing, the probe keeps only the GridPattern that returned the
restored draft. The fixture checks live WinRT weak
references to the host root, ScrollViewer, pooled header labels and cell
buttons before detaching them. It polls those references on the UI thread
after closing. The Close grid button exposes the page number and live/total
counts through UIA ItemStatus. In addition to semantic removal, each page
must reach zero live references in every group within the probe's wait.
Missing controls, empty pools and stale page reports cannot pass.

Only after both checks pass does the probe call `GetItem(0, 0)` on that
same pattern. A returned cell fails the test. The WinUI bridge may already
be gone, so this call alone also permits a COM `E_FAIL` (`0x80004005`).
Any other COM error fails the test. An `E_FAIL` during a live lookup or
either release check also fails the test.

In `uia.json`, `checks` records the rebound address, tree removal, native
counts and stale lookup result (including the HRESULT for `E_FAIL`) per page.
`samples` records the fixture process's private bytes, working set in bytes
and handle count at baseline and at the mounted, scrolled and released
stages of each page. Compare the first and last cycles under the same
conditions. These observations have no pass threshold. Expired references
only establish the lifetime of the tracked controls. Process memory and
handle trends require separate review.

## Evidence still required

- In the designated acceptance session, locate the header by its semantic ID
  and derive the trailing resize target from its live bounds. With a real
  pointer, exercise drag, reverse drag near the horizontal scroll end, and
  release/capture loss. Verify subsequent motion does not resize and that
  scrolling preserves the changed column width. This probe does not inject
  pointer input.
- Retain the acceptance build's `uia.json` and `report.json` for all five
  cycles and review the process samples across repeated runs.
- W1 covers visible GetItem lookups only. Full Grid/Table/Selection support
  and stable virtual peers for offscreen cells belong to W3.4.

On the designated acceptance desktop, hold a pointer press or Space on a
cell, scroll that cell offscreen using a separate input, then release.
Verify the new cell remains unselected and can be selected by a fresh
activation. Repeat the last-column reverse drag while scroll feedback
arrives after a resize. The native probe does not inject these gestures.
