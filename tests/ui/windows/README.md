# Windows UIA smoke test

Run from Windows PowerShell in an unlocked interactive session as the same user and integrity level as the app.

```powershell
powershell.exe -NoProfile -File tests/ui/windows/run-shell.ps1 -AppPath <path-to-Sqarvo.exe>
```

The test launches its own process with a private working directory and config/data roots. The current shell has no persisted settings, credential access, or database connection. The run creates a unique directory under `results/` with `report.json` and failure diagnostics under `logs/`.

The scenario checks the native window role and the accessible window title, requests closure through UI Automation, and waits for a successful process exit. Exit codes are 0 for PASS, 1 for FAIL, and 3 for BLOCKED.

The runner checks for the unlocked default input desktop before launching the app. UI Automation runs in a separate process with a 35-second watchdog. The runner then allows up to 10 seconds for the app to exit and cleans up the two processes it launched.

## Known limitations

An interactive Windows desktop with UI Automation is required. Run on the designated test desktop. Theme and other visual properties require manual verification.
