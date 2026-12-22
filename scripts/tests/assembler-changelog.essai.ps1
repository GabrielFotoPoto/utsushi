# Essai du script d'assemblage des fragments de changelog.
# Usage : powershell -NoProfile -File scripts/tests/assembler-changelog.essai.ps1
# Les essais travaillent dans des dossiers ZZ-TEST-* temporaires et ne touchent pas CHANGELOG.md.

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$ScriptPath = Join-Path $RepoRoot 'scripts\assembler-changelog.ps1'
if (-not (Test-Path -LiteralPath $ScriptPath -PathType Leaf)) {
    throw "Script introuvable : $ScriptPath"
}

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$Utf8Strict = New-Object System.Text.UTF8Encoding($false, $true)
$e = [char]0x00E9
$oe = [char]0x0153
$hNonPublie = '## Non publi' + $e
$hCorrige = '### Corrig' + $e
$hAjoute = '### Ajout' + $e
$hSecurite = '### S' + $e + 'curit' + $e
$hModifie = '### Modifi' + $e
$hCode = '### Code, tests et cadrage'
$echecs = 0

function Verifier([string]$Nom, [bool]$Condition) {
    if ($Condition) {
        Write-Host "ok   $Nom"
    } else {
        Write-Host "ECHEC $Nom"
        $script:echecs++
    }
}

function New-TempRoot([string]$Name) {
    $dir = Join-Path $env:TEMP ('ZZ-TEST-changelog-' + $Name + '-' + [guid]::NewGuid().ToString('N'))
    [void][System.IO.Directory]::CreateDirectory($dir)
    return $dir
}

function Remove-TempRoot([string]$Dir) {
    if (Test-Path -LiteralPath $Dir) {
        Remove-Item -LiteralPath $Dir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Write-Utf8File([string]$Path, [string]$Text, [switch]$Crlf) {
    $parent = Split-Path -Parent $Path
    if (-not [string]::IsNullOrEmpty($parent)) {
        [void][System.IO.Directory]::CreateDirectory($parent)
    }
    if ($Crlf) { $Text = $Text -replace "`r?`n", "`r`n" }
    [System.IO.File]::WriteAllText($Path, $Text, $Utf8NoBom)
}

function Write-Utf8Bytes([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if (-not [string]::IsNullOrEmpty($parent)) {
        [void][System.IO.Directory]::CreateDirectory($parent)
    }
    [System.IO.File]::WriteAllBytes($Path, $Utf8NoBom.GetBytes($Text))
}

function Read-Utf8File([string]$Path) {
    return $Utf8Strict.GetString([System.IO.File]::ReadAllBytes($Path))
}

function Bytes-Equal([byte[]]$A, [byte[]]$B) {
    if ($A.Length -ne $B.Length) { return $false }
    for ($i = 0; $i -lt $A.Length; $i++) {
        if ($A[$i] -ne $B[$i]) { return $false }
    }
    return $true
}

function Invoke-Assemble([string]$Root) {
    try {
        & $ScriptPath -Root $Root
        return @{ Ok = $true; Error = '' }
    } catch {
        return @{ Ok = $false; Error = $_.Exception.Message }
    }
}

$baseLines = @(
    '# Journal des changements',
    '',
    $hNonPublie,
    '',
    $hCorrige,
    '',
    '- Existant corrige ZZ-TEST',
    '',
    $hAjoute,
    '',
    '- Existant ajoute ZZ-TEST',
    '',
    $hCode,
    '',
    '- Existant code ZZ-TEST',
    '',
    '## [0.1.0] - 2026-01-01',
    '',
    '- Ancienne version ZZ-TEST'
)
$baseText = ($baseLines -join "`n") + "`n"

# Critere 1 : deux branches qui ajoutent chacune un fragment se fusionnent sans conflit.
$root = New-TempRoot 'merge'
try {
    Write-Utf8File (Join-Path $root 'CHANGELOG.md') $baseText -Crlf
    Write-Utf8File (Join-Path $root 'changelog\README.md') "# Fragments ZZ-TEST`n"
    & git -C $root init -q
    & git -C $root config user.email 'zz-test@exemple.test'
    & git -C $root config user.name 'ZZ-TEST'
    & git -C $root config core.autocrlf false
    & git -C $root add -A
    & git -C $root commit -q -m 'base ZZ-TEST'
    $baseBranch = (& git -C $root rev-parse --abbrev-ref HEAD).Trim()
    & git -C $root checkout -q -b branche-a
    Write-Utf8File (Join-Path $root 'changelog\ajoute\101-alpha.md') "- Alpha ZZ-TEST`n"
    & git -C $root add -A
    & git -C $root commit -q -m 'fragment A ZZ-TEST'
    & git -C $root checkout -q $baseBranch
    & git -C $root checkout -q -b branche-b
    Write-Utf8File (Join-Path $root 'changelog\ajoute\102-beta.md') "- Beta ZZ-TEST`n"
    & git -C $root add -A
    & git -C $root commit -q -m 'fragment B ZZ-TEST'
    & git -C $root checkout -q branche-a
    $mergeOutput = & git -C $root merge --no-edit branche-b 2>&1
    $mergeCode = $LASTEXITCODE
    $aPresent = Test-Path -LiteralPath (Join-Path $root 'changelog\ajoute\101-alpha.md')
    $bPresent = Test-Path -LiteralPath (Join-Path $root 'changelog\ajoute\102-beta.md')
    Verifier 'fusion de deux fragments sans conflit' ($mergeCode -eq 0 -and $aPresent -and $bPresent)
    if ($mergeCode -ne 0) { Write-Host ($mergeOutput -join "`n") }
} finally {
    Remove-TempRoot $root
}

# Critere 2 : sections correctes, ordre stable, accents UTF-8, fragments retires.
$root = New-TempRoot 'valides'
try {
    $accents = 'Entr' + $e + 'e 102 : r' + $e + 'glage pr' + $e + 'cision ' + $oe + 'uvre (ZZ-TEST)'
    $accentsDetail = '  - d' + $e + 'tail indent' + $e + ' ' + $oe + ' (ZZ-TEST)'
    $frag101 = '- Premier ajout ZZ-TEST'
    $frag102 = '- ' + $accents + "`n" + $accentsDetail
    $frag103 = '- Correction 103 ZZ-TEST'
    $frag104 = '- Script 104 ZZ-TEST'
    $fragSansNumero = '- Sujet sans numero ZZ-TEST'
    Write-Utf8File (Join-Path $root 'CHANGELOG.md') $baseText -Crlf
    Write-Utf8File (Join-Path $root 'changelog\README.md') "# Fragments ZZ-TEST`n"
    $paths = @(
        (Join-Path $root 'changelog\ajoute\102-accents.md'),
        (Join-Path $root 'changelog\ajoute\101-alpha.md'),
        (Join-Path $root 'changelog\corrige\103-fix.md'),
        (Join-Path $root 'changelog\code-tests-cadrage\104-script.md'),
        (Join-Path $root 'changelog\ajoute\avi-opendml.md')
    )
    Write-Utf8File $paths[0] ($frag102 + "`n")
    Write-Utf8File $paths[1] ($frag101 + "`n") -Crlf
    Write-Utf8File $paths[2] ($frag103 + "`n")
    Write-Utf8File $paths[3] ($frag104 + "`n")
    Write-Utf8File $paths[4] ($fragSansNumero + "`n")
    $result = Invoke-Assemble $root
    Verifier 'fragments valides : succes' $result.Ok
    if (-not $result.Ok) { Write-Host ("  " + $result.Error) }
    $expectedLines = @(
        '# Journal des changements',
        '',
        $hNonPublie,
        '',
        $hCorrige,
        '',
        '- Existant corrige ZZ-TEST',
        $frag103,
        '',
        $hAjoute,
        '',
        '- Existant ajoute ZZ-TEST',
        $frag101,
        ('- ' + $accents),
        $accentsDetail,
        $fragSansNumero,
        '',
        $hCode,
        '',
        '- Existant code ZZ-TEST',
        $frag104,
        '',
        '## [0.1.0] - 2026-01-01',
        '',
        '- Ancienne version ZZ-TEST'
    )
    $expectedText = (($expectedLines -join "`r`n") + "`r`n")
    $changelogPath = Join-Path $root 'CHANGELOG.md'
    $actualText = Read-Utf8File $changelogPath
    Verifier 'fragments valides : contenu exact, sections, ordre, accents, CRLF' ($actualText -ceq $expectedText)
    if ($actualText -cne $expectedText) {
        Write-Host '--- attendu ---'
        Write-Host $expectedText
        Write-Host '--- obtenu ---'
        Write-Host $actualText
    }
    $allRemoved = $true
    foreach ($p in $paths) { if (Test-Path -LiteralPath $p) { $allRemoved = $false } }
    Verifier 'fragments valides : fragments utilises retires' $allRemoved
    Verifier 'fragments valides : README.md conserve' (Test-Path -LiteralPath (Join-Path $root 'changelog\README.md'))
    $bytes = [System.IO.File]::ReadAllBytes($changelogPath)
    Verifier 'fragments valides : UTF-8 sans BOM' (-not ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF))
} finally {
    Remove-TempRoot $root
}

# Creation des rubriques manquantes dans l'ordre stable des categories.
$root = New-TempRoot 'creation'
try {
    $changelogPath = Join-Path $root 'CHANGELOG.md'
    $emptyUnreleased = @(
        '# Journal des changements',
        '',
        $hNonPublie,
        '',
        '## [0.1.0] - 2026-01-01',
        '',
        '- Ancienne version ZZ-TEST'
    )
    Write-Utf8File $changelogPath (($emptyUnreleased -join "`n") + "`n")
    Write-Utf8File (Join-Path $root 'changelog\securite\301-securite.md') "- Securite 301 ZZ-TEST`n"
    Write-Utf8File (Join-Path $root 'changelog\corrige\201-corrige.md') "- Corrige 201 ZZ-TEST`n"
    Write-Utf8File (Join-Path $root 'changelog\ajoute\202-ajoute.md') "- Ajoute 202 ZZ-TEST`n"
    Write-Utf8File (Join-Path $root 'changelog\modifie\302-modifie.md') "- Modifie 302 ZZ-TEST`n"
    Write-Utf8File (Join-Path $root 'changelog\code-tests-cadrage\203-code.md') "- Code 203 ZZ-TEST`n"
    $result = Invoke-Assemble $root
    Verifier 'sections creees : succes' $result.Ok
    $expectedCreation = @(
        '# Journal des changements',
        '',
        $hNonPublie,
        '',
        $hSecurite,
        '',
        '- Securite 301 ZZ-TEST',
        '',
        $hCorrige,
        '',
        '- Corrige 201 ZZ-TEST',
        '',
        $hAjoute,
        '',
        '- Ajoute 202 ZZ-TEST',
        '',
        $hModifie,
        '',
        '- Modifie 302 ZZ-TEST',
        '',
        $hCode,
        '',
        '- Code 203 ZZ-TEST',
        '',
        '## [0.1.0] - 2026-01-01',
        '',
        '- Ancienne version ZZ-TEST'
    )
    $expectedCreationText = (($expectedCreation -join "`n") + "`n")
    $actualCreationText = Read-Utf8File $changelogPath
    Verifier 'sections creees : ordre, contenu et version preserves' ($actualCreationText -ceq $expectedCreationText)
    if ($actualCreationText -cne $expectedCreationText) {
        Write-Host '--- attendu ---'
        Write-Host $expectedCreationText
        Write-Host '--- obtenu ---'
        Write-Host $actualCreationText
    }
} finally {
    Remove-TempRoot $root
}

# Critere 3 : fragment mal nomme, vide, categorie inconnue ou contenu invalide laissent tout intact.
function Test-InvalidFragment {
    param([string]$Name, [string]$RelativePath, [byte[]]$Content, [string]$Pattern)
    $root = New-TempRoot ('invalide-' + $Name)
    try {
        $changelogPath = Join-Path $root 'CHANGELOG.md'
        Write-Utf8File $changelogPath $baseText -Crlf
        Write-Utf8File (Join-Path $root 'changelog\README.md') "# Fragments ZZ-TEST`n"
        $validPath = Join-Path $root 'changelog\ajoute\900-valide.md'
        Write-Utf8File $validPath "- Fragment valide ZZ-TEST`n"
        $invalidPath = Join-Path $root $RelativePath
        $parent = Split-Path -Parent $invalidPath
        [void][System.IO.Directory]::CreateDirectory($parent)
        [System.IO.File]::WriteAllBytes($invalidPath, $Content)
        $beforeChangelog = [System.IO.File]::ReadAllBytes($changelogPath)
        $beforeValid = [System.IO.File]::ReadAllBytes($validPath)
        $beforeInvalid = [System.IO.File]::ReadAllBytes($invalidPath)
        $result = Invoke-Assemble $root
        $clear = (-not $result.Ok) -and ($result.Error -match $Pattern)
        Verifier ($Name + ' : erreur claire') $clear
        if (-not $clear) { Write-Host ('  ok=' + $result.Ok + ' message=' + $result.Error) }
        Verifier ($Name + ' : CHANGELOG.md inchange') (Bytes-Equal ([System.IO.File]::ReadAllBytes($changelogPath)) $beforeChangelog)
        Verifier ($Name + ' : fragment valide conserve') ((Test-Path -LiteralPath $validPath) -and (Bytes-Equal ([System.IO.File]::ReadAllBytes($validPath)) $beforeValid))
        Verifier ($Name + ' : fragment fautif conserve') ((Test-Path -LiteralPath $invalidPath) -and (Bytes-Equal ([System.IO.File]::ReadAllBytes($invalidPath)) $beforeInvalid))
    } finally {
        Remove-TempRoot $root
    }
}

Test-InvalidFragment 'mal nomme' 'changelog\ajoute\Notes.md' ($Utf8NoBom.GetBytes("- Mauvais nom ZZ-TEST`n")) 'mal nomme'
Test-InvalidFragment 'vide' 'changelog\corrige\105-vide.md' ($Utf8NoBom.GetBytes(" `n`n")) 'vide'
Test-InvalidFragment 'categorie inconnue' 'changelog\inconnue\106-x.md' ($Utf8NoBom.GetBytes("- Entree ZZ-TEST`n")) 'Categorie inconnue'
Test-InvalidFragment 'utf8 invalide' 'changelog\ajoute\107-utf8.md' ([byte[]](0x2D, 0x20, 0xFF, 0x80, 0x0A)) 'UTF-8 invalide'
Test-InvalidFragment 'sans puce' 'changelog\ajoute\108-sans-puce.md' ($Utf8NoBom.GetBytes("Texte sans puce ZZ-TEST`n")) 'commencer par'
Test-InvalidFragment 'titre interdit' 'changelog\ajoute\109-titre.md' ($Utf8NoBom.GetBytes("- Entree ZZ-TEST`n### Injection`n")) 'titre Markdown'

# Critere 4 : aucun fragment, CHANGELOG.md inchange (octet pour octet).
$root = New-TempRoot 'aucun'
try {
    $changelogPath = Join-Path $root 'CHANGELOG.md'
    Write-Utf8File $changelogPath $baseText -Crlf
    Write-Utf8File (Join-Path $root 'changelog\README.md') "# Fragments ZZ-TEST`n"
    $before = [System.IO.File]::ReadAllBytes($changelogPath)
    $result = Invoke-Assemble $root
    Verifier 'aucun fragment : succes' $result.Ok
    Verifier 'aucun fragment : CHANGELOG.md inchange' (Bytes-Equal ([System.IO.File]::ReadAllBytes($changelogPath)) $before)
} finally {
    Remove-TempRoot $root
}
$root = New-TempRoot 'aucun-dossier'
try {
    $changelogPath = Join-Path $root 'CHANGELOG.md'
    Write-Utf8File $changelogPath $baseText
    $before = [System.IO.File]::ReadAllBytes($changelogPath)
    $result = Invoke-Assemble $root
    Verifier 'dossier changelog absent : succes' $result.Ok
    Verifier 'dossier changelog absent : CHANGELOG.md inchange' (Bytes-Equal ([System.IO.File]::ReadAllBytes($changelogPath)) $before)
} finally {
    Remove-TempRoot $root
}

# Critere 5 et cohabitation : copie du vrai CHANGELOG.md, avec ses entrees directes et ses
# sections dupliquees ; les entrees existantes restent identiques, les fragments s'ajoutent.
$root = New-TempRoot 'reel'
try {
    $realChangelog = Join-Path $RepoRoot 'CHANGELOG.md'
    $changelogPath = Join-Path $root 'CHANGELOG.md'
    [System.IO.File]::Copy($realChangelog, $changelogPath)
    Write-Utf8File (Join-Path $root 'changelog\README.md') "# Fragments ZZ-TEST`n"
    $addedAjoute = '- Entr' + $e + 'e 991 ZZ-TEST'
    $addedCorrige = '- Correction 992 ZZ-TEST'
    $ajouteFrag = Join-Path $root 'changelog\ajoute\991-test-ajoute.md'
    $corrigeFrag = Join-Path $root 'changelog\corrige\992-test-corrige.md'
    Write-Utf8File $ajouteFrag ($addedAjoute + "`n")
    Write-Utf8File $corrigeFrag ($addedCorrige + "`n")
    $beforeText = Read-Utf8File $realChangelog
    $beforeNorm = $beforeText.Replace("`r`n", "`n")
    $result = Invoke-Assemble $root
    Verifier 'fichier reel : succes' $result.Ok
    if (-not $result.Ok) { Write-Host ('  ' + $result.Error) }
    Verifier 'fichier reel : fragments retires' (-not (Test-Path -LiteralPath $ajouteFrag) -and -not (Test-Path -LiteralPath $corrigeFrag))
    $afterText = Read-Utf8File $changelogPath
    $afterNorm = $afterText.Replace("`r`n", "`n")
    $beforeLines = $beforeNorm.TrimEnd([char[]]@([char]10)).Split([char[]]@([char]10))
    $afterLines = $afterNorm.TrimEnd([char[]]@([char]10)).Split([char[]]@([char]10))
    # Une rubrique absente de la section Non publie est creee : titre, ligne vide, entree, ligne vide.
    # Ces lignes exactes, et elles seules, s'ajoutent a l'entree ; tout autre ecart reste une erreur.
    $creates = @{}
    $inUnreleased = $false
    $unreleasedHeadings = @()
    foreach ($line in $beforeLines) {
        if ($line -match '^##\s') { $inUnreleased = $line.TrimEnd() -ceq $hNonPublie }
        elseif ($inUnreleased -and $line -match '^###\s') { $unreleasedHeadings += $line.TrimEnd() }
    }
    foreach ($heading in @($hAjoute, $hCorrige)) { $creates[$heading] = $unreleasedHeadings -cnotcontains $heading }
    $added = New-Object System.Collections.Generic.HashSet[int]
    $seenAjoute = 0
    $seenCorrige = 0
    for ($i = 0; $i -lt $afterLines.Count; $i++) {
        if ($seenAjoute -eq 0 -and $afterLines[$i] -ceq $addedAjoute) { $seenAjoute = 1; $heading = $hAjoute }
        elseif ($seenCorrige -eq 0 -and $afterLines[$i] -ceq $addedCorrige) { $seenCorrige = 1; $heading = $hCorrige }
        else { continue }
        [void]$added.Add($i)
        if ($creates[$heading] -and $i -ge 2 -and $afterLines[$i - 2] -ceq $heading -and $afterLines[$i - 1] -ceq '' -and $afterLines[$i + 1] -ceq '') {
            foreach ($index in @(($i - 2), ($i - 1), ($i + 1))) { [void]$added.Add($index) }
        }
    }
    $kept = New-Object System.Collections.Generic.List[string]
    for ($i = 0; $i -lt $afterLines.Count; $i++) {
        if (-not $added.Contains($i)) { $kept.Add($afterLines[$i]) }
    }
    Verifier 'fichier reel : entrees existantes conservees a l identique' (($kept.ToArray() -join "`n") -ceq ($beforeLines -join "`n"))
    Verifier 'fichier reel : deux entrees ajoutees' ($seenAjoute -eq 1 -and $seenCorrige -eq 1)
    $ajouteHeadingSeen = $false
    $corrigeHeadingSeen = $false
    $ajouteIndex = [Array]::IndexOf($afterLines, $addedAjoute)
    for ($i = $ajouteIndex - 1; $i -ge 0; $i--) {
        if ($afterLines[$i] -match '^###\s') {
            if ($afterLines[$i].TrimEnd() -ceq $hAjoute) { $ajouteHeadingSeen = $true }
            break
        }
    }
    $corrigeIndex = [Array]::IndexOf($afterLines, $addedCorrige)
    for ($i = $corrigeIndex - 1; $i -ge 0; $i--) {
        if ($afterLines[$i] -match '^###\s') {
            if ($afterLines[$i].TrimEnd() -ceq $hCorrige) { $corrigeHeadingSeen = $true }
            break
        }
    }
    Verifier 'fichier reel : chaque entree dans sa rubrique' ($ajouteHeadingSeen -and $corrigeHeadingSeen)
    $headingCountsOk = $true
    foreach ($heading in @($hAjoute, $hCorrige)) {
        $expectedCount = @($beforeLines | Where-Object { $_.TrimEnd() -ceq $heading }).Count + [int]$creates[$heading]
        $afterCount = @($afterLines | Where-Object { $_.TrimEnd() -ceq $heading }).Count
        if ($afterCount -ne $expectedCount) { $headingCountsOk = $false }
    }
    Verifier 'fichier reel : sections existantes non fusionnees ni supprimees' $headingCountsOk
} finally {
    Remove-TempRoot $root
}

if ($echecs -eq 0) {
    Write-Host 'tout passe'
    exit 0
}
Write-Host ("$echecs echec(s)")
exit 1
