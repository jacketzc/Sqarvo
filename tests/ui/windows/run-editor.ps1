param(
    [Parameter(Mandatory)][string]$AppPath,
    [switch]$InputOnly
)

$scenario = if ($InputOnly) { 'EditorInput' } else { 'Editor' }
& (Join-Path $PSScriptRoot 'run-shell.ps1') -AppPath $AppPath -Scenario $scenario
exit $LASTEXITCODE
