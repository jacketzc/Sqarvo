#Requires -Version 5.1
param(
    [Parameter(Mandatory)][string]$BuildDir,
    [Parameter(Mandatory)][string]$EditorRoot,
    [Parameter(Mandatory)][string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'
function Test-ControlPackage([scriptblock]$Packager) {
    $result = & $Packager -BuildDir $BuildDir -EditorRoot $EditorRoot -OutputDirectory $OutputDirectory
    $result | Write-Output
    $zip = ($result -match '^PACKAGE=')[0].Substring(8)
    $sha = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    if ((Get-Content -LiteralPath "$zip.sha256" -Raw).Trim() -ne "$sha  $([IO.Path]::GetFileName($zip))") {
        throw 'ZIP digest mismatch.'
    }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $reader = [IO.StreamReader]::new($archive.GetEntry('manifest.json').Open())
        try { $manifest = ConvertFrom-Json $reader.ReadToEnd() } finally { $reader.Dispose() }
        $hashes = $manifest.payloadSha256.PSObject.Properties
        if (@($hashes).Count + 1 -ne $archive.Entries.Count -or
            $manifest.sourceCommit -notmatch '^[0-9a-f]{40}$' -or $manifest.sourceTree -notmatch '^[0-9a-f]{40}$') {
            throw 'Unexpected ZIP inventory or source identifiers.'
        }
        $hasher = [Security.Cryptography.SHA256]::Create()
        try {
            foreach ($hash in $hashes) {
                if ($hash.Name -match 'webview2|backend|sqarvo[-_.]?mcp|\.(pdb|winmd|lib|log|config)$' -or
                    ($hash.Name.EndsWith('.exe') -and $hash.Name -ne 'Sqarvo.exe')) {
                    throw "Unexpected payload: $($hash.Name)"
                }
                $stream = $archive.GetEntry($hash.Name).Open()
                try {
                    $actual = [BitConverter]::ToString($hasher.ComputeHash($stream)).Replace('-', '')
                    if ($actual -ne $hash.Value) { throw "ZIP entry digest mismatch: $($hash.Name)" }
                } finally { $stream.Dispose() }
            }
        } finally { $hasher.Dispose() }
        foreach ($required in 'Sqarvo.exe', 'Scintilla.dll', 'lexilla.dll', 'vcruntime140.dll',
            'Microsoft.ui.xaml.dll', 'licenses/Sqarvo-LICENSE', 'licenses/scintilla.txt', 'licenses/lexilla.txt') {
            if ($null -eq $archive.GetEntry($required)) { throw "Missing ZIP entry: $required" }
        }
    } finally { $archive.Dispose() }

    try {
        & $Packager -BuildDir $BuildDir -EditorRoot $BuildDir -OutputDirectory $OutputDirectory
        throw 'Mismatched EditorRoot was accepted.'
    } catch {
        if ($_ -notlike '*for the supplied build and editor paths*') { throw }
    }
    try {
        & $Packager -BuildDir $BuildDir -EditorRoot $EditorRoot -OutputDirectory $BuildDir
        throw 'Nested OutputDirectory was accepted.'
    } catch {
        if ($_ -notlike '*must be outside the build and editor inputs*') { throw }
    }
    Write-Output 'PASS: ZIP inventory, payload digests, archive digest and path rejection.'
}

Test-ControlPackage ([scriptblock]::Create(
    (Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'package-controls.ps1'))))
