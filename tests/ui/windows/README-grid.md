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

The probe reads UIA roles and names, uses native Scroll, Toggle and Invoke
patterns, and checks logical rebinding, offscreen draft and selection
restoration, TSV contents and repeated unload. It sends no global input.

## Evidence still required

- In the designated acceptance session, locate the header by its semantic ID
  and derive the trailing resize target from its live bounds. With a real
  pointer, exercise drag, reverse drag near the horizontal scroll end, and
  release/capture loss. Verify subsequent motion does not resize and that
  scrolling preserves the changed column width. This probe does not inject
  pointer input.
- Record the UIA result for all four sizes and collect repeated mount/unmount
  resource measurements in the acceptance build. The UIA unload assertion
  checks semantic removal. Memory reclamation requires separate measurement.
- W1 uses native ScrollViewer, text and toggle-button peers. Logical IDs
  identify realized bindings. Full Grid/Table/Selection patterns and stable
  virtual peers for offscreen cells belong to W3.4.

The probe compares runtime IDs across disjoint viewports to verify native
button reuse. Actions always resolve the current logical ID. A retained
UIA peer can represent a different address after recycling.

On the designated acceptance desktop, hold a pointer press or Space on a
cell, scroll that cell offscreen using a separate input, then release.
Verify the new cell remains unselected and can be selected by a fresh
activation. Repeat the last-column reverse drag while scroll feedback
arrives after a resize. The native probe does not inject these gestures.
