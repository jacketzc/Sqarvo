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

Run each executable on a designated, unlocked Windows test desktop at the
same integrity level as the app. The default scenario needs the foreground
to observe initial focus and restoration.

## Full scenario (default)

```powershell
powershell.exe -NoProfile -File tests/ui/windows/run-editor.ps1 -AppPath <path-to-Sqarvo.exe>
```

The `editor.input-restore-close` scenario covers `tabs.query.editor`. Before
each native message the probe checks the launched process, root window,
child ancestry and Scintilla class. It targets only that child HWND with a
250 ms timeout. Scintilla messages carry only integers. Text is read through
`WM_GETTEXT`. The probe uses no global input or clipboard.

1. Locate the visible, enabled, named UIA Edit in the launched window. Check
   its focusable, control and content properties and observe initial focus.
2. Insert `1` and undo to the empty buffer. Send `A中🙂文Z` through `WM_CHAR`,
   one UTF-16 code unit at a time. Compare the exact text and UTF-8 byte
   length. Check the caret and the previous and next character boundaries
   for both Chinese characters and U+1F642. Select U+1F642 at bytes `[4, 8)`.
3. Minimize and restore via UIA WindowPattern with the selection active.
   Observe focus returning without calling SetFocus. Find the named Edit
   again and check its properties, HWND, text, anchor and caret.
4. Replace the selection with `B` and verify the collapsed caret. Check
   the full buffer after `WM_UNDO` and `SCI_REDO` of that single replacement.
   This avoids relying on how consecutive typing is grouped for undo.
5. Check focus and request closure through UIA. Verify child HWND destruction
   and app exit code 0.

If the launched window cannot obtain the foreground at the initial check,
the probe records that observation and runs the independent input and close
checks. After HWND destruction, the runner still waits up to 10 seconds for
app exit. Exit code 0 preserves **BLOCKED** and the report identifies the
blocked focus step and completed checks. A timeout or nonzero exit
produces **FAIL**. A failed input or close assertion
still produces **FAIL**, as does missing editor focus while the app is in
the foreground. The full scenario requires all focus and restore checks to pass.

## Targeted input only (explicit)

```powershell
powershell.exe -NoProfile -File tests/ui/windows/run-editor.ps1 -AppPath <path-to-Sqarvo.exe> -InputOnly
```

`editor.targeted-input-close` uses the same editor probe, ownership checks,
UIA properties, text and selection assertions, replacement, undo/redo and
closure checks. It verifies HWND destruction and process exit code 0.
It requires an unlocked test desktop but neither reads nor requests foreground
focus and never minimizes the window. A PASS applies only to this test ID.
Run the default scenario separately for focus and selection restoration.

Both runs isolate app data and write a unique `results/run.*/report.json`
with the selected test ID and failure diagnostics when applicable. The probe
has a 35-second watchdog and the app has 10 seconds to exit after a successful
probe. Exit codes are 0 for PASS, 1 for FAIL and 3 for BLOCKED.

## Remaining acceptance

Synthetic messages exercise the editor message path only. Real keyboard input,
shortcuts, CJK IME composition, candidates, commit and cancellation, multi-monitor
DPI, overlay interaction, Narrator and visual styles require separate verification.
Selection and buffer checks use native messages. UIA text and selection patterns,
cross-region Tab/F6 navigation, SQL Analysis C ABI and read-only DDL formatting
are outside this standalone scenario.
