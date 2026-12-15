$ErrorActionPreference = 'Stop'
$repo = Join-Path $PSScriptRoot '../../..'
$spec = Join-Path $repo 'docs/ui-specification'
$art = Join-Path $repo 'frontend/linux/resources/icons'
$mapping = Get-Content (Join-Path $PSScriptRoot 'icons.windows.toml') -Raw
$registered = [regex]::Matches((Get-Content "$spec/icons.toml" -Raw), '(?m)^id = "([^"]+)"\r?\nlinux = "([^"]+)"')
$glyphs = @{}
foreach ($match in [regex]::Matches($mapping, '(?m)^"([^"]+)" = \["([^"]+)", 0x([0-9A-F]+)\]')) {
    $glyphs.Add($match.Groups[1].Value, [Convert]::ToInt32($match.Groups[3].Value,16))
}
$files = @{}
foreach ($match in $registered) {
    $id = $match.Groups[1].Value
    $name = $match.Groups[2].Value
    if ($name.StartsWith('sqarvo-')) { $files.Add($id, ($name -replace '-16(?=-symbolic$)', '-{size}')) }
    elseif (!$glyphs.ContainsKey($id)) { throw "Missing glyph for $id" }
}
foreach ($match in [regex]::Matches($mapping, '(?m)^"([^"]+)" = "((?:sqarvo|inspector)-[^"]+)"')) {
    $files.Add($match.Groups[1].Value, $match.Groups[2].Value)
}
function Read-Art($root, $name) {
    [xml]$doc = Get-Content -LiteralPath "$root/$name" -Raw -Encoding UTF8
    if ($doc.DocumentElement.LocalName -ne 'svg' -or $doc.DocumentElement.NamespaceURI -ne 'http://www.w3.org/2000/svg') {
        throw "Invalid SVG root in $name"
    }
}
$unique = @{}
foreach ($pattern in $files.Values) {
    foreach ($size in 16,20,24) {
        $file = $pattern.Replace('{size}', "$size") + '.svg'
        Read-Art $art $file
        $unique[$file] = $true
    }
}
Read-Art (Join-Path $repo 'docs/assets/brand') 'sqarvo-logo.svg'
$rejected = $false
try { Read-Art $art 'sqarvo-phase3-object-create-20-missing.svg' }
catch [System.Management.Automation.ItemNotFoundException] { $rejected = $true }
if (!$rejected) { throw 'Missing asset accepted' }
"PASS static SVG and mapping probe ($($registered.Count) registered IDs, $($files.Count) SVG semantics, $($unique.Count) distinct SVGs plus brand logo, missing path rejected)"
Add-Type -AssemblyName PresentationCore
$font = [Windows.Media.GlyphTypeface]::new([uri](Join-Path $env:WINDIR 'Fonts/SegoeIcons.ttf'))
$names = $font.FamilyNames.Values -join ', '
if ($names -notmatch 'Segoe Fluent Icons') { throw "Unexpected font family $names" }
$missing = @($glyphs.Keys | Where-Object { !$font.CharacterToGlyphMap.ContainsKey($glyphs[$_]) -or $font.CharacterToGlyphMap[$glyphs[$_]] -eq 0 })
if ($missing.Count) { throw "Missing glyphs: $($missing -join ', ')" }
"PASS $names cmap for $($glyphs.Count) mappings"
