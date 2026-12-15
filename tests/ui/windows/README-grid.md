# W1.6 independent Windows grid acceptance

Component IDs are `data_page.grid`, `data_page.grid.header` and `data_page.grid.cell`.
The fixture generates display values on demand for 1,000 × 20, 100,000 × 30,
1,000,000 × 20 and 10,000 × 200. It exercises the host without a database.

## Build and mount

Use a separate x64 Release WinUI acceptance project/configuration with the
same Windows SDK, Windows App SDK, C++/WinRT and v143 toolset as
`frontend/windows/Dependencies.props`. Include these translation units:

- `frontend/windows/Controls/Grid/GridHost.cpp`
- `frontend/windows/Controls/Grid/GridFixture.cpp`
- `frontend/windows/Core/Grid/GridModel.cpp`

Use `/std:c++20 /EHsc /permissive- /W4 /utf-8 /MD` and the existing App
definitions `WIN32_LEAN_AND_MEAN;NOMINMAX`. Add the acceptance App directory
and its generated projection headers to the include search path. Compile the
host and fixture with the project's `pch.h` (`/Yu"pch.h"`, using the PCH
produced by `pch.cpp`). Compile `GridModel.cpp` with precompiled headers
disabled for that file. Keep the existing WinUI/XAML build and runtime setup.

In the acceptance window, keep a `std::unique_ptr<sqarvo::grid::GridFixture>`
as a UI-thread-owned member. Include `Controls/Grid/GridFixture.hpp` from
`frontend/windows`, construct it after XAML initialization, and set the
window content to `fixture->element()`. Destroy the owner on the UI thread
when the window closes.

Pass `GridMetrics` using the chosen density from
`docs/ui-specification/metrics.toml`. The aggregate order is
`table_grid_row_height`, `table_grid_header_height`,
`table_grid_column_min`, `table_grid_resize_hit`, `table_grid_font`, and
`table_grid_cell_padding`. Pass `table_grid_column_max` as the fixture's
initial column width. Give the window a finite layout with both scroll axes
available for the smallest dataset.

The reusable host accepts a UI-thread cache reader, a viewport slot budget
and a sparse draft budget. The caller owns page identity, typed edits and
clipboard publication. For acceptance, the fixture exposes the TSV payload
through a text control and keeps the system clipboard untouched.

## Run in the designated acceptance session

Use an isolated copy of the existing `run-shell.ps1` runner alongside the
probe, with its probe filename changed to `grid-probe.ps1`. Keep its isolated
working directory, desktop guard, watchdog, process cleanup and exit checks.
The probe accepts the runner's `-AppProcessId` and `-ResultPath`, writes
`step`, `expected`, `actual`, `error` and completed checks, and closes the
fixture window via `WindowPattern` after a successful run. The runner's
existing shell-title success text must be adapted for the acceptance copy
to preserve the probe's grid evidence.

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
