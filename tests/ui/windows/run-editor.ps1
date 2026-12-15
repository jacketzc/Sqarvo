param([Parameter(Mandatory)][string]$AppPath)

& (Join-Path $PSScriptRoot 'run-shell.ps1') -AppPath $AppPath -Scenario Editor
exit $LASTEXITCODE
