# Windows editor UIA scenario

The standalone W1.5 editor uses the prebuilt x64 dependency output. From the
repository root, build each configuration with the existing offline NuGet feed.

```powershell
powershell.exe -NoProfile -File frontend/windows/tools/build-app.ps1 -Configuration Debug -PackageSource <offline-feed> -EditorRoot <editor-out>
powershell.exe -NoProfile -File frontend/windows/tools/build-app.ps1 -Configuration Release -PackageSource <offline-feed> -EditorRoot <editor-out>
```

Both DLLs are required and copied beside the executable. The build reads the
compact font size and weight from the shared metrics. The viewport uses WinUI
theme brushes for the view background, foreground and syntax accent. If opaque
brushes are unavailable, the editor uses Scintilla's native colors. Selection
and other unmapped styles retain native defaults. The Windows monospace family
is Consolas.

Run this scenario for each executable on a designated, unlocked Windows test
desktop at the same integrity level as the app. Keep the session foreground
available for keyboard input.

```powershell
powershell.exe -NoProfile -File tests/ui/windows/run-editor.ps1 -AppPath <path-to-Sqarvo.exe>
```

The scenario finds the named Edit through UIA within the launched window,
checks actual keyboard focus, types synthetic SQL, selects and deletes it,
checks undo, and requests closure with the UIA Window pattern. Native
`WM_GETTEXT` reads the buffer after keyboard actions. The probe verifies child
HWND destruction, and the runner verifies app exit code 0. The runner follows
the shell scenario's isolation and watchdog conventions. It writes a unique
`results/run.*/report.json` and failure logs. Exit codes are 0 for PASS, 1 for
FAIL and 3 for BLOCKED.

## Remaining acceptance

Real CJK IME, multi-monitor DPI, minimization and restoration, overlay
interaction, Narrator and visual styles require separate verification.
The minimal UIA provider exposes name and role. Text and selection patterns,
cross-region Tab/F6 navigation, SQL Analysis C ABI and read-only DDL formatting
are outside this standalone scenario.
