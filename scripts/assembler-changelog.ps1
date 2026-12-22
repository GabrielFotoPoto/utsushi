# Assemble les fragments de changelog/<categorie>/<numero-PR>-<sujet>.md dans CHANGELOG.md.
# Usage : powershell -NoProfile -File scripts/assembler-changelog.ps1 [-Root <dossier>]
# Tous les fragments sont valides avant toute ecriture : en cas d'erreur, CHANGELOG.md et les
# fragments restent inchanges. Sans fragment, CHANGELOG.md n'est pas touche.
# Categories : securite, corrige, ajoute, modifie, code-tests-cadrage (voir changelog/README.md).

[CmdletBinding()]
param(
    [string]$Root = ''
)

$ErrorActionPreference = 'Stop'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$utf8Strict = New-Object System.Text.UTF8Encoding($false, $true)

if ([string]::IsNullOrWhiteSpace($Root)) {
    $Root = Split-Path -Parent $PSScriptRoot
}
if (-not (Test-Path -LiteralPath $Root -PathType Container)) {
    throw "Dossier introuvable : $Root"
}
$Root = (Resolve-Path -LiteralPath $Root).Path
$changelogPath = Join-Path $Root 'CHANGELOG.md'
$fragmentsDir = Join-Path $Root 'changelog'

# L'ordre des categories fixe l'ordre de creation des rubriques manquantes.
$categories = @(
    [pscustomobject]@{ Folder = 'securite'; Heading = ('### S' + [char]0x00E9 + 'curit' + [char]0x00E9) },
    [pscustomobject]@{ Folder = 'corrige'; Heading = ('### Corrig' + [char]0x00E9) },
    [pscustomobject]@{ Folder = 'ajoute'; Heading = ('### Ajout' + [char]0x00E9) },
    [pscustomobject]@{ Folder = 'modifie'; Heading = ('### Modifi' + [char]0x00E9) },
    [pscustomobject]@{ Folder = 'code-tests-cadrage'; Heading = '### Code, tests et cadrage' }
)
$categoryFolders = @($categories | ForEach-Object { $_.Folder })
$nonPublieHeading = '## Non publi' + [char]0x00E9
$filePattern = '\A([0-9]+-)?[a-z0-9]+(-[a-z0-9]+)*\.md\z'

function Get-FragmentEntries {
    param([string]$CategoryDir, [string]$CategoryFolder, [string]$CategoryHeading)
    $result = New-Object System.Collections.Generic.List[object]
    if (-not (Test-Path -LiteralPath $CategoryDir)) { return @() }
    if (-not (Test-Path -LiteralPath $CategoryDir -PathType Container)) {
        throw "Categorie invalide : $CategoryDir n'est pas un dossier"
    }
    foreach ($entry in (Get-ChildItem -LiteralPath $CategoryDir -Force)) {
        if ($entry.Name.StartsWith('.')) { continue }
        if ($entry.PSIsContainer) {
            throw "Fragment mal place : '$($entry.Name)' est un sous-dossier de $CategoryFolder"
        }
        if (-not [regex]::IsMatch($entry.Name, $filePattern)) {
            throw "Fragment mal nomme : '$($entry.Name)' dans $CategoryFolder (attendu : <sujet>.md ou <numero-PR>-<sujet>.md en minuscules ASCII avec tirets)"
        }
        try {
            $raw = $utf8Strict.GetString([System.IO.File]::ReadAllBytes($entry.FullName))
        } catch {
            throw "Fragment '$($entry.Name)' : UTF-8 invalide ou illisible ($($entry.FullName))"
        }
        if ($raw.Length -gt 0 -and [int]$raw[0] -eq 0xFEFF) { $raw = $raw.Substring(1) }
        $text = $raw.Replace("`r`n", "`n").Replace("`r", "`n").Trim()
        if ([string]::IsNullOrEmpty($text)) {
            throw "Fragment vide : $($entry.Name) dans $CategoryFolder"
        }
        $lines = $text.Split([char[]]@([char]10))
        if (-not $lines[0].StartsWith('- ')) {
            throw "Fragment invalide : $($entry.Name) doit commencer par '- '"
        }
        foreach ($line in $lines) {
            if ($line -match '^ {0,3}#{1,6}(\s|$)') {
                throw "Fragment invalide : $($entry.Name) contient un titre Markdown interdit"
            }
        }
        $result.Add([pscustomobject]@{
            Name = $entry.Name
            Path = $entry.FullName
            Category = $CategoryFolder
            Heading = $CategoryHeading
            Lines = $lines
        })
    }
    if ($result.Count -eq 0) { return @() }
    $names = @($result | ForEach-Object { $_.Name })
    [Array]::Sort($names, [System.StringComparer]::Ordinal)
    $sorted = New-Object System.Collections.Generic.List[object]
    foreach ($name in $names) {
        foreach ($item in $result) {
            if ($item.Name -ceq $name) { $sorted.Add($item); break }
        }
    }
    return $sorted.ToArray()
}

# Valide le dossier changelog et rassemble tous les fragments sans rien modifier.
$fragmentsByCategory = @{}
if (Test-Path -LiteralPath $fragmentsDir) {
    if (-not (Test-Path -LiteralPath $fragmentsDir -PathType Container)) {
        throw "Le chemin changelog n'est pas un dossier : $fragmentsDir"
    }
    foreach ($entry in (Get-ChildItem -LiteralPath $fragmentsDir -Force)) {
        if ($entry.Name.StartsWith('.')) { continue }
        if ($entry.PSIsContainer) {
            if ($categoryFolders -cnotcontains $entry.Name) {
                throw "Categorie inconnue : '$($entry.Name)' dans changelog (attendu : $($categoryFolders -join ', '))"
            }
        } elseif ($entry.Name -ceq 'README.md') {
            continue
        } else {
            throw "Fragment mal nomme : '$($entry.Name)' doit etre dans un dossier de categorie ($($categoryFolders -join ', '))"
        }
    }
    foreach ($category in $categories) {
        $dir = Join-Path $fragmentsDir $category.Folder
        $fragmentsByCategory[$category.Folder] = @(Get-FragmentEntries -CategoryDir $dir -CategoryFolder $category.Folder -CategoryHeading $category.Heading)
    }
} else {
    foreach ($category in $categories) {
        $fragmentsByCategory[$category.Folder] = @()
    }
}

$totalFragments = 0
foreach ($category in $categories) {
    $totalFragments += $fragmentsByCategory[$category.Folder].Count
}
if ($totalFragments -eq 0) {
    Write-Host 'Aucun fragment : CHANGELOG.md inchange.'
    return
}

if (-not (Test-Path -LiteralPath $changelogPath -PathType Leaf)) {
    throw "CHANGELOG.md introuvable : $changelogPath"
}
try {
    $rawChangelog = $utf8Strict.GetString([System.IO.File]::ReadAllBytes($changelogPath))
} catch {
    throw "CHANGELOG.md : UTF-8 invalide ou illisible ($changelogPath)"
}
if ($rawChangelog.Length -gt 0 -and [int]$rawChangelog[0] -eq 0xFEFF) { $rawChangelog = $rawChangelog.Substring(1) }
$newline = "`n"
if ($rawChangelog.Contains("`r`n")) { $newline = "`r`n" }
$normalized = $rawChangelog.Replace("`r`n", "`n").Replace("`r", "`n")
$endsWithNewline = $normalized.EndsWith("`n")
$rawLines = $normalized.Split([char[]]@([char]10))
$lines = New-Object System.Collections.Generic.List[string]
$limit = $rawLines.Length
if ($endsWithNewline) { $limit = $limit - 1 }
for ($i = 0; $i -lt $limit; $i++) { $lines.Add($rawLines[$i]) }

$unreleasedStart = -1
for ($i = 0; $i -lt $lines.Count; $i++) {
    if ($lines[$i].TrimEnd() -eq $nonPublieHeading) { $unreleasedStart = $i; break }
}
if ($unreleasedStart -lt 0) {
    throw "Section '## Non publie' introuvable dans CHANGELOG.md"
}

function Get-UnreleasedEnd {
    param($Lines, [int]$Start)
    for ($i = $Start + 1; $i -lt $Lines.Count; $i++) {
        if ($Lines[$i] -match '^##\s') { return $i }
    }
    return $Lines.Count
}

foreach ($category in $categories) {
    $fragments = @($fragmentsByCategory[$category.Folder])
    if ($fragments.Count -eq 0) { continue }
    $entryLines = New-Object System.Collections.Generic.List[string]
    foreach ($fragment in $fragments) {
        foreach ($line in $fragment.Lines) { $entryLines.Add($line) }
    }
    $unreleasedEnd = Get-UnreleasedEnd -Lines $lines -Start $unreleasedStart
    $headingIndex = -1
    for ($i = $unreleasedStart + 1; $i -lt $unreleasedEnd; $i++) {
        if ($lines[$i].TrimEnd() -eq $category.Heading) { $headingIndex = $i }
    }
    if ($headingIndex -lt 0) {
        $block = New-Object System.Collections.Generic.List[string]
        if ($unreleasedEnd -gt 0 -and $lines[$unreleasedEnd - 1].Trim().Length -gt 0) { $block.Add('') }
        $block.Add($category.Heading)
        $block.Add('')
        foreach ($line in $entryLines) { $block.Add($line) }
        if ($unreleasedEnd -lt $lines.Count) { $block.Add('') }
        $lines.InsertRange($unreleasedEnd, [string[]]$block.ToArray())
    } else {
        $sectionEnd = $unreleasedEnd
        for ($i = $headingIndex + 1; $i -lt $unreleasedEnd; $i++) {
            if ($lines[$i] -match '^###\s') { $sectionEnd = $i; break }
        }
        $lastContent = $headingIndex
        for ($i = $headingIndex + 1; $i -lt $sectionEnd; $i++) {
            if ($lines[$i].Trim().Length -gt 0) { $lastContent = $i }
        }
        $block = New-Object System.Collections.Generic.List[string]
        $insertAt = $lastContent + 1
        if ($lastContent -eq $headingIndex) { $block.Add('') }
        foreach ($line in $entryLines) { $block.Add($line) }
        $lines.InsertRange($insertAt, [string[]]$block.ToArray())
        $after = $insertAt + $block.Count
        if ($after -lt $lines.Count -and $lines[$after] -match '^#{2,3}\s') {
            $lines.Insert($after, '')
        }
    }
}

$output = [string]::Join($newline, $lines.ToArray())
if ($endsWithNewline) { $output += $newline }
[System.IO.File]::WriteAllText($changelogPath, $output, $utf8NoBom)

foreach ($category in $categories) {
    foreach ($fragment in @($fragmentsByCategory[$category.Folder])) {
        [System.IO.File]::Delete($fragment.Path)
    }
}
Write-Host ("Fragments assembles : $totalFragments")
