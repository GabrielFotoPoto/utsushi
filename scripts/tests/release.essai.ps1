# Essai de la chaine de release Windows (lot 4, partie (d), L4-20 a L4-24).
# Ne cree aucun tag ni aucune release : controles statiques du workflow et construction
# locale de l'installeur, du zip et de SHA256SUMS depuis les memes executables.
# Usage : pwsh -NoProfile -File scripts/tests/release.essai.ps1

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$ReleaseDir = Join-Path $RepoRoot 'target\release'
$Exes = @('utsushi.exe', 'utsushi-decode.exe', 'utsushi-analyze-child.exe', 'utsushi-audio.exe')
$echecs = 0
function Verifier([string]$Nom, [bool]$Condition) {
    if ($Condition) { Write-Host "ok   $Nom" } else { Write-Host "ECHEC $Nom"; $script:echecs++ }
}

foreach ($exe in $Exes) {
    if (-not (Test-Path -LiteralPath (Join-Path $ReleaseDir $exe) -PathType Leaf)) {
        throw "Executables release introuvables : lancer cargo build --workspace --release --locked avant cet essai."
    }
}
$cargoText = Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Raw
if ($cargoText -notmatch '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
    throw 'Version introuvable dans Cargo.toml'
}
$version = $Matches[1]
$installerName = "utsushi-$version-windows-x64-setup.exe"
$zipName = "utsushi-$version-windows-x64.zip"
$TmpRoot = Join-Path $env:TEMP ("ZZ-TEST-release-" + [guid]::NewGuid().ToString('N'))
$JunctionsToRemove = New-Object System.Collections.Generic.List[string]
New-Item -ItemType Directory -Path $TmpRoot -Force | Out-Null
$tmpLicenses = Join-Path $TmpRoot 'THIRD-PARTY-LICENSES'
Set-Content -LiteralPath $tmpLicenses -Value 'ZZ-TEST-LICENSES' -NoNewline

try {
    $workflowPath = Join-Path $RepoRoot '.github\workflows\release.yml'
    $wfRaw = Get-Content -LiteralPath $workflowPath -Raw -Encoding UTF8
    $wfLines = @(Get-Content -LiteralPath $workflowPath -Encoding UTF8)

    $sameReleaseDir = ([regex]::Matches($wfRaw, 'target-build-1\\release')).Count -ge 2
    $buildInstallerStep = $wfRaw -match 'scripts\\build-installer\.ps1'
    $packageStep = $wfRaw -match 'scripts\\package-windows\.ps1'
    $installerArg = $wfRaw -match '-InstallerFile \$installerPath'
    $cleanupArg = $wfRaw -match '-CleanupScript \(Join-Path \$ws ''scripts\\Nettoyer-Utsushi\.ps1''\)'
    Verifier 'L4-20 workflow : installeur et zip construits depuis les memes exe, script de nettoyage inclus' ($sameReleaseDir -and $buildInstallerStep -and $packageStep -and $installerArg -and $cleanupArg)
    Verifier 'L4-20 workflow : noms d''actifs stables et SHA256SUMS contient l''installateur' (($wfRaw -match 'installer_name=\$installerName') -and ($wfRaw -match 'installer_sha256=\$installerSha') -and ($wfRaw -match 'empreinte de l''installateur absente ou divergente dans SHA256SUMS'))

    $noGlobs = ($wfRaw -notmatch 'dist/\*\.zip') -and ($wfRaw -notmatch 'dist/\*-setup\.exe')
    $uploadExact = ($wfRaw -match 'dist/\$\{\{ steps\.package\.outputs\.zip_name \}\}') -and ($wfRaw -match 'dist/\$\{\{ steps\.package\.outputs\.installer_name \}\}') -and ($wfRaw -match 'dist/SHA256SUMS')
    $attestExact = ($wfRaw -match 'dist/\$\{\{ needs\.build\.outputs\.zip_name \}\}') -and ($wfRaw -match 'dist/\$\{\{ needs\.build\.outputs\.installer_name \}\}') -and ($wfRaw -match 'dist/SHA256SUMS')
    $releaseAttachInstaller = $wfRaw -match '"dist/\$\{INSTALLER_NAME\}"'
    $releaseDraft = $wfRaw -match '--draft'
    $exactDistChecks = ([regex]::Matches($wfRaw, 'find dist -mindepth 1 -maxdepth 1 -printf')).Count -ge 2
    $exactDistMessages = ($wfRaw -match 'contenu de dist inattendu avant attestation') -and ($wfRaw -match 'contenu de dist inattendu avant creation du brouillon')
    $symlinkDirChecks = ([regex]::Matches($wfRaw, '\[ -L dist \] \|\| \[ ! -d dist \]')).Count -ge 2
    $symlinkFileChecks = ([regex]::Matches($wfRaw, '\[ -L "\$\{expected_file\}" \] \|\| \[ ! -f "\$\{expected_file\}" \]')).Count -ge 2
    $verifyTag = $wfRaw -match '--verify-tag'
    $noPortableOnly = $wfRaw -notmatch 'PortableOnly'
    Verifier 'L4-21/L4-24 workflow : chemins exacts sans joker, trois fichiers exacts dans dist, liens symboliques exclus, --verify-tag' ($noGlobs -and $uploadExact -and $attestExact -and $exactDistChecks -and $exactDistMessages -and $symlinkDirChecks -and $symlinkFileChecks -and $verifyTag -and $noPortableOnly -and $releaseAttachInstaller -and $releaseDraft -and ($wfRaw -match 'Attester la provenance du zip, de l''installateur et de SHA256SUMS'))
    Verifier 'L4-21/L4-22 workflow : empreinte de l''installateur verifiee avant attestation et brouillon' (($wfRaw -match 'EXPECTED_INSTALLER_SHA') -and ($wfRaw -match 'empreinte de l''installateur divergente avant attestation') -and ($wfRaw -match 'empreinte de l''installateur divergente avant creation du brouillon'))

    $topPerm = $wfRaw -match "(?m)^permissions:\r?\n  contents: read\r?\n"
    $startAttest = (($wfLines | Select-String -Pattern '^  attest:\s*$' | Select-Object -First 1).LineNumber)
    $startDraft = (($wfLines | Select-String -Pattern '^  draft-release:\s*$' | Select-Object -First 1).LineNumber)
    $writeIdx = @($wfLines | ForEach-Object -Begin { $i = 0 } -Process { $i++; if ($_ -match '^\s+contents: write\s*$') { $i } })
    $idIdx = @($wfLines | ForEach-Object -Begin { $i = 0 } -Process { $i++; if ($_ -match '^\s+id-token: write\s*$') { $i } })
    $attestIdx = @($wfLines | ForEach-Object -Begin { $i = 0 } -Process { $i++; if ($_ -match '^\s+attestations: write\s*$') { $i } })
    $permOk = $topPerm -and ($writeIdx.Count -eq 1) -and ($writeIdx[0] -gt $startDraft) -and ($idIdx.Count -eq 1) -and ($idIdx[0] -gt $startAttest) -and ($idIdx[0] -lt $startDraft) -and ($attestIdx.Count -eq 1) -and ($attestIdx[0] -gt $startAttest) -and ($attestIdx[0] -lt $startDraft)
    Verifier 'L4-24 workflow : contents write limite au brouillon, id-token et attestations a l''attestation' $permOk
    $badPins = @($wfLines | Where-Object { $_ -match '^\s*-?\s*uses:\s*\S+' -and $_ -notmatch '@[0-9a-f]{40}(?:\s+#.*)?$' })
    Verifier 'L4-24 workflow : toutes les actions sont epinglees par SHA, aucun secret de signature' (($badPins.Count -eq 0) -and ($wfRaw -notmatch 'secrets\.') -and ($wfRaw -notmatch 'signtool|SignPath'))
    $jobsOk = ($wfLines -contains '  audit:') -and ($wfLines -contains '  build:') -and ($wfLines -contains '  attest:') -and ($wfLines -contains '  draft-release:')
    Verifier 'L4-24 workflow : jobs distincts audit, build, attest, draft-release' $jobsOk

    # Notes de release, puce Codecs : AC-3, E-AC-3 et AAC 5.1 annonces comme lus, jamais comme refuses.
    $codecs = @($wfLines | Where-Object { $_ -match '^\s*- \*\*Codecs\*\* : ' })
    $codecsText = $codecs -join ' '
    $audioLu = if ($codecsText -match 'Audio lu : (.+?)\.(?=\s)') { $Matches[1] } else { '' }
    $refuses = if ($codecsText -match '\.\s((?:(?!\.\s).)+) sont refuses avec message') { $Matches[1] } else { '' }
    $luOk = ($audioLu -match '(?<!E-)AC-3') -and ($audioLu -match 'E-AC-3') -and ($audioLu -match 'AAC [^,]*, [^,]*5\.1$')
    $refusesOk = ($refuses -match 'Opus') -and ($refuses -match 'AAC 7\.1') -and ($refuses -notmatch 'AC-3')
    Verifier 'notes de release : AC-3, E-AC-3 et AAC 5.1 annonces comme lus, plus de limite AAC a 2 canaux' (($codecs.Count -eq 1) -and $luOk -and $refusesOk -and ($wfRaw -notmatch 'AAC limite a 2 canaux'))

    # Notes de release : la commande de reconstruction utilise les memes options que la construction publiee.
    $notes = if ($wfRaw -match "(?s)cat > notes\.md <<'EOF'(.+?)\r?\n\s*EOF\r?\n") { $Matches[1] } else { '' }
    $options = '--remap-path-prefix=$cargoHome=/cargo'
    Verifier 'notes de release : la commande de reconstruction reprend --remap-path-prefix de CARGO_HOME' (($notes -match [regex]::Escape($options)) -and ($notes -match [regex]::Escape('$cargoHome = if ($env:CARGO_HOME)')))

    $readme = Get-Content -LiteralPath (Join-Path $RepoRoot 'README.md') -Raw -Encoding UTF8
    $notice = Get-Content -LiteralPath (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -Raw -Encoding UTF8
    $readmeOk = ($readme -match 'installateur Inno Setup') -and ($readme -match 'zip portable') -and ($readme -match 'SmartScreen') -and ($readme -match 'SHA256SUMS') -and ($readme -match 'ne lancez pas le fichier')
    $noticeOk = ($notice -match 'utsushi-<version>-windows-x64-setup\.exe') -and ($notice -match 'utsushi-<version>-windows-x64\.zip') -and ($notice -notmatch 'utsushi-0\.1\.0-windows-x64') -and ($notice -match 'SmartScreen') -and ($notice -match 'SHA256SUMS') -and ($notice -match "Si l'empreinte ne correspond pas") -and ($notice -match 'ne lancez pas le fichier') -and ($notice -match 'sans droits administrateur')
    Verifier 'L4-23 README et notice : installateur, zip, SmartScreen, SHA256 et cas d''empreinte divergente' ($readmeOk -and $noticeOk)
    $cadrage = Get-Content -LiteralPath (Join-Path $RepoRoot 'docs\LOT-4-INSTALLEUR.md') -Raw -Encoding UTF8
    $cadrageOk = ($cadrage -match 'L4-20') -and ($cadrage -match 'L4-21') -and ($cadrage -match 'L4-22 \(partie d, cas d''erreur\)') -and ($cadrage -match 'L4-23') -and ($cadrage -match 'L4-24')
    $prevDoc = Get-Content -LiteralPath (Join-Path $RepoRoot 'docs\LOT-PREVERSION-WINDOWS.md') -Raw -Encoding UTF8
    Verifier 'L4-22 cadrage : criteres GIVEN/WHEN/THEN de la partie d avec cas d''erreur et P7/P10 a jour' ($cadrageOk -and ($prevDoc -match 'SHA256SUMS.*installateur') -and ($prevDoc -match 'quatre jobs distincts') -and ($prevDoc -match '--verify-tag'))

    $tmpOut = Join-Path $TmpRoot 'dist'
    $installerPath = Join-Path $tmpOut $installerName
    & (Join-Path $RepoRoot 'scripts\build-installer.ps1') `
        -Version $version `
        -ReleaseDir $ReleaseDir `
        -LicenseFile (Join-Path $RepoRoot 'LICENSE') `
        -LicensesFile $tmpLicenses `
        -ReadmeFile (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') `
        -CleanupScript (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') `
        -OutDir $tmpOut | Out-Null
    Verifier 'L4-20 installeur construit avec le nom stable' ((Test-Path -LiteralPath $installerPath -PathType Leaf) -and ((Get-Item -LiteralPath $installerPath).Length -gt 0))

    & (Join-Path $RepoRoot 'scripts\package-windows.ps1') `
        -Version $version `
        -ReleaseDir $ReleaseDir `
        -LicensesFile $tmpLicenses `
        -ReadmeFile (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') `
        -CleanupScript (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') `
        -InstallerFile $installerPath `
        -OutDir $tmpOut | Out-Null
    $zipPath = Join-Path $tmpOut $zipName
    $sumsPath = Join-Path $tmpOut 'SHA256SUMS'
    Verifier 'L4-20 zip et SHA256SUMS produits' ((Test-Path -LiteralPath $zipPath -PathType Leaf) -and (Test-Path -LiteralPath $sumsPath -PathType Leaf))

    $sumsBytes = [System.IO.File]::ReadAllBytes($sumsPath)
    $sumsText = [System.Text.Encoding]::UTF8.GetString($sumsBytes)
    $sumLines = @($sumsText -split "`n" | Where-Object { $_ -ne '' })
    $expectedNames = @($zipName, $installerName, 'utsushi.exe', 'utsushi-decode.exe', 'utsushi-analyze-child.exe', 'utsushi-audio.exe')
    $formatOk = ($sumsText -notmatch "`r") -and $sumsText.EndsWith("`n") -and ($sumLines.Count -eq 6)
    $hashesOk = $formatOk
    if ($formatOk) {
        for ($i = 0; $i -lt $sumLines.Count; $i++) {
            if ($sumLines[$i] -notmatch '^([0-9a-f]{64})  (.+)$') { $hashesOk = $false; continue }
            $hash = $Matches[1]
            $name = $Matches[2]
            if ($name -ne $expectedNames[$i]) { $hashesOk = $false; continue }
            $target = if ($name -eq $zipName) { $zipPath } elseif ($name -eq $installerName) { $installerPath } else { Join-Path $ReleaseDir $name }
            $actual = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $hash) { $hashesOk = $false }
        }
    }
    Verifier 'L4-20/L4-21 SHA256SUMS : format stable, six lignes, ordre et empreintes exactes' $hashesOk

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $expectedZip = @('LICENSE', 'Nettoyer-Utsushi.ps1', 'README-PREVERSION.md', 'THIRD-PARTY-LICENSES', 'utsushi-analyze-child.exe', 'utsushi-audio.exe', 'utsushi-decode.exe', 'utsushi.exe') | Sort-Object
    $zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
    $zipOk = $true
    try {
        $entries = @($zip.Entries | ForEach-Object { $_.FullName } | Sort-Object)
        if (($entries -join '|') -ne ($expectedZip -join '|')) { $zipOk = $false }
        foreach ($exe in $Exes) {
            $entry = @($zip.Entries | Where-Object { $_.FullName -eq $exe })[0]
            $stream = $entry.Open()
            try {
                $sha = [System.Security.Cryptography.SHA256]::Create()
                try { $hashBytes = $sha.ComputeHash($stream) } finally { $sha.Dispose() }
            } finally { $stream.Dispose() }
            $zipHash = ([BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
            $sourceHash = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir $exe) -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($zipHash -ne $sourceHash) { $zipOk = $false }
        }
        $scriptEntry = @($zip.Entries | Where-Object { $_.FullName -eq 'Nettoyer-Utsushi.ps1' })[0]
        $reader = New-Object System.IO.StreamReader($scriptEntry.Open())
        try { $zipScript = $reader.ReadToEnd() } finally { $reader.Close() }
        $sourceScript = Get-Content -LiteralPath (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') -Raw
        if ($zipScript -ne $sourceScript) { $zipOk = $false }
    } finally {
        $zip.Dispose()
    }
    Verifier 'L4-20 zip : huit fichiers, quatre exe identiques a la release, Nettoyer-Utsushi.ps1 present' $zipOk

    $pkgCommon = @{
        ReleaseDir = $ReleaseDir
        LicensesFile = $tmpLicenses
        ReadmeFile = (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md')
        CleanupScript = (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1')
    }
    $pkgScript = Join-Path $RepoRoot 'scripts\package-windows.ps1'
    $buildScript = Join-Path $RepoRoot 'scripts\build-installer.ps1'

    # a) omission de -InstallerFile sans -PortableOnly
    $omitOut = Join-Path $TmpRoot 'err-omission'
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -OutDir $omitOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'InstallerFile est obligatoire') { $throws = $true }
    }
    Verifier 'L4-22 omission de -InstallerFile sans -PortableOnly : refus, aucun SHA256SUMS' ($throws -and -not (Test-Path -LiteralPath (Join-Path $omitOut 'SHA256SUMS')))

    # b) combinaison -PortableOnly et -InstallerFile
    $bothOut = Join-Path $TmpRoot 'err-portable-plus-installer'
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -PortableOnly -InstallerFile $installerPath -OutDir $bothOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'PortableOnly est incompatible') { $throws = $true }
    }
    Verifier 'L4-22 -PortableOnly avec -InstallerFile : refus' ($throws -and -not (Test-Path -LiteralPath (Join-Path $bothOut 'SHA256SUMS')))

    # c) installateur vide de 0 octet dans OutDir
    $emptyOut = Join-Path $TmpRoot 'err-vide'
    New-Item -ItemType Directory -Path $emptyOut -Force | Out-Null
    $emptyPath = Join-Path $emptyOut $installerName
    [System.IO.File]::WriteAllBytes($emptyPath, [byte[]]@())
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile $emptyPath -OutDir $emptyOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'installateur vide') { $throws = $true }
    }
    Verifier 'L4-22 installateur vide de 0 octet : refus, aucun SHA256SUMS' ($throws -and -not (Test-Path -LiteralPath (Join-Path $emptyOut 'SHA256SUMS')))

    # d) mauvaise casse du nom d'installateur
    $caseOut = Join-Path $TmpRoot 'err-casse'
    New-Item -ItemType Directory -Path $caseOut -Force | Out-Null
    $casePath = Join-Path $caseOut ("utsushi-$version-windows-x64-SETUP.exe")
    Copy-Item -LiteralPath $installerPath -Destination $casePath
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile $casePath -OutDir $caseOut | Out-Null
    } catch {
        if ($_.Exception.Message -match "nom d'installateur inattendu|casse du nom d'installateur") { $throws = $true }
    }
    Verifier 'L4-22 mauvaise casse du nom d''installateur : refus' ($throws -and -not (Test-Path -LiteralPath (Join-Path $caseOut 'SHA256SUMS')))

    # installateur manquant et nom incorrect hors casse
    $missingOut = Join-Path $TmpRoot 'err-installer-manquant'
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile (Join-Path $TmpRoot 'absent-setup.exe') -OutDir $missingOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'installateur introuvable') { $throws = $true }
    }
    Verifier 'L4-22 installateur manquant : refus, aucun SHA256SUMS' ($throws -and -not (Test-Path -LiteralPath (Join-Path $missingOut 'SHA256SUMS')))

    $badInstaller = Join-Path $TmpRoot 'mauvais-nom.exe'
    Copy-Item -LiteralPath $installerPath -Destination $badInstaller
    $badOut = Join-Path $TmpRoot 'err-mauvais-nom'
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile $badInstaller -OutDir $badOut | Out-Null
    } catch {
        if ($_.Exception.Message -match "nom d'installateur inattendu") { $throws = $true }
    }
    Verifier 'L4-22 installateur mal nomme : refus, aucun SHA256SUMS' ($throws -and -not (Test-Path -LiteralPath (Join-Path $badOut 'SHA256SUMS')))

    # e) installateur correctement nomme mais hors de OutDir
    $outsideDir = Join-Path $TmpRoot 'err-hors-dossier'
    $outsideOut = Join-Path $TmpRoot 'err-hors-sortie'
    New-Item -ItemType Directory -Path $outsideDir -Force | Out-Null
    New-Item -ItemType Directory -Path $outsideOut -Force | Out-Null
    $outsidePath = Join-Path $outsideDir $installerName
    Copy-Item -LiteralPath $installerPath -Destination $outsidePath
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile $outsidePath -OutDir $outsideOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'installateur hors du dossier de sortie') { $throws = $true }
    }
    Verifier 'L4-22 installateur hors de OutDir : refus' ($throws -and -not (Test-Path -LiteralPath (Join-Path $outsideOut 'SHA256SUMS')))

    # f) echec reel d'ISCC via un .iss invalide
    $badIss = Join-Path $TmpRoot 'invalide.iss'
    Set-Content -LiteralPath $badIss -Value "[Setup]`r`nLigneInvalideSansEgale" -Encoding ASCII
    $badIssOut = Join-Path $TmpRoot 'err-iscc'
    $throws = $false
    try {
        & $buildScript -Version $version -ReleaseDir $ReleaseDir -LicenseFile (Join-Path $RepoRoot 'LICENSE') -LicensesFile $tmpLicenses -ReadmeFile (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -CleanupScript (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') -OutDir $badIssOut -IssPath $badIss | Out-Null
    } catch {
        if ($_.Exception.Message -match 'Error on line|echec de ISCC|ISCC') { $throws = $true }
    }
    Verifier 'L4-22 echec reel ISCC (fichier .iss invalide) : refus, aucun installeur cree' ($throws -and -not (Test-Path -LiteralPath (Join-Path $badIssOut $installerName)))

    # g) versions invalides, dont casse RC
    $versionsRejected = $true
    foreach ($badVersion in @('0.1.0-beta.1', '0.1.0-RC.1')) {
        $badVerOut = Join-Path $TmpRoot ("err-version-" + ($badVersion -replace '[^0-9A-Za-z]', '-'))
        $throws = $false
        try {
            & $pkgScript -Version $badVersion @pkgCommon -PortableOnly -OutDir $badVerOut | Out-Null
        } catch {
            if ($_.Exception.Message -match 'version invalide') { $throws = $true }
        }
        if (-not $throws -or (Test-Path -LiteralPath (Join-Path $badVerOut 'SHA256SUMS'))) { $versionsRejected = $false }
        $throws = $false
        try {
            & $buildScript -Version $badVersion -ReleaseDir $ReleaseDir -LicenseFile (Join-Path $RepoRoot 'LICENSE') -LicensesFile $tmpLicenses -OutDir (Join-Path $TmpRoot ("err-build-version-" + ($badVersion -replace '[^0-9A-Za-z]', '-'))) | Out-Null
        } catch {
            if ($_.Exception.Message -match 'version invalide') { $throws = $true }
        }
        if (-not $throws) { $versionsRejected = $false }
    }
    Verifier 'L4-22 versions invalides 0.1.0-beta.1 et 0.1.0-RC.1 : refusees' $versionsRejected

    # h) fichier altere d'un octet : divergence detectee contre SHA256SUMS
    $origInstallerHash = (Get-FileHash -LiteralPath $installerPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $alteredPath = Join-Path $TmpRoot 'installateur-altere.bin'
    Copy-Item -LiteralPath $installerPath -Destination $alteredPath
    $alteredBytes = [System.IO.File]::ReadAllBytes($alteredPath)
    $alteredBytes[$alteredBytes.Length - 1] = [byte]($alteredBytes[$alteredBytes.Length - 1] -bxor 1)
    [System.IO.File]::WriteAllBytes($alteredPath, $alteredBytes)
    $alteredHash = (Get-FileHash -LiteralPath $alteredPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $sumLinesNow = @([System.IO.File]::ReadAllLines($sumsPath))
    $expectedLine = "$origInstallerHash  $installerName"
    $alteredLine = "$alteredHash  $installerName"
    $divergenceDetected = ($alteredHash -ne $origInstallerHash) -and ($sumLinesNow -contains $expectedLine) -and (-not ($sumLinesNow -contains $alteredLine))
    Verifier 'L4-22 fichier altere d''un octet : divergence detectee contre SHA256SUMS' $divergenceDetected

    # a) jonction parente de l'installateur et du dossier de sortie
    $junctionTarget = Join-Path $TmpRoot 'cible-jonction'
    $junctionSub = Join-Path $junctionTarget 'sous-dossier'
    $junctionDir = Join-Path $TmpRoot 'jonction-parente'
    New-Item -ItemType Directory -Path $junctionSub -Force | Out-Null
    Copy-Item -LiteralPath $installerPath -Destination (Join-Path $junctionSub $installerName)
    & cmd.exe /c mklink /J "$junctionDir" "$junctionTarget" | Out-Null
    $junctionCreated = (Test-Path -LiteralPath $junctionDir) -and (((Get-Item -LiteralPath $junctionDir -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
    if ($junctionCreated) { [void]$JunctionsToRemove.Add($junctionDir) }
    $junctionOut = Join-Path $junctionDir 'sous-dossier'
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile (Join-Path $junctionOut $installerName) -OutDir $junctionOut | Out-Null
    } catch {
        if ($_.Exception.Message -match "point d'analyse|jonction|lien") { $throws = $true }
    }
    Verifier 'L4-22 jonction parente de l''installateur/OutDir (sous-dossier reel) : refus, aucun SHA256SUMS' ($junctionCreated -and $throws -and -not (Test-Path -LiteralPath (Join-Path $junctionSub 'SHA256SUMS')))

    # b) OutDir avec separateur final accepte
    $slashOut = Join-Path $TmpRoot 'dist-slash'
    New-Item -ItemType Directory -Path $slashOut -Force | Out-Null
    Copy-Item -LiteralPath $installerPath -Destination (Join-Path $slashOut $installerName)
    $throws = $false
    try {
        & $pkgScript -Version $version @pkgCommon -InstallerFile (Join-Path $slashOut $installerName) -OutDir "$slashOut\" | Out-Null
    } catch {
        $throws = $true
    }
    Verifier 'L4-22 -OutDir avec separateur final : accepte' ((-not $throws) -and (Test-Path -LiteralPath (Join-Path $slashOut 'SHA256SUMS')))

    # c) version avec saut de ligne final refusee dans package et build
    $newlineVersion = "$version`n"
    $newlinePkgOut = Join-Path $TmpRoot 'err-version-newline-pkg'
    $throwsPkg = $false
    try {
        & $pkgScript -Version $newlineVersion @pkgCommon -PortableOnly -OutDir $newlinePkgOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'version invalide') { $throwsPkg = $true }
    }
    $newlineBuildOut = Join-Path $TmpRoot 'err-version-newline-build'
    $throwsBuild = $false
    try {
        & $buildScript -Version $newlineVersion -ReleaseDir $ReleaseDir -LicenseFile (Join-Path $RepoRoot 'LICENSE') -LicensesFile $tmpLicenses -OutDir $newlineBuildOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'version invalide') { $throwsBuild = $true }
    }
    Verifier 'L4-22 version avec saut de ligne final : refusee dans package et build' ($throwsPkg -and $throwsBuild -and -not (Test-Path -LiteralPath (Join-Path $newlinePkgOut 'SHA256SUMS')) -and -not (Test-Path -LiteralPath (Join-Path $newlineBuildOut $installerName)))

    # d) chemins relatifs sous Push-Location (PWD PowerShell different du repertoire .NET)
    Push-Location -LiteralPath $TmpRoot
    try {
        $relOut = 'dist-relatif'
        New-Item -ItemType Directory -Path $relOut -Force | Out-Null
        $relInstaller = Join-Path $relOut $installerName
        Copy-Item -LiteralPath $installerPath -Destination $relInstaller
        $relThrows = $false
        try {
            & $pkgScript -Version $version @pkgCommon -InstallerFile $relInstaller -OutDir $relOut | Out-Null
        } catch {
            $relThrows = $true
        }
        $relOk = (-not $relThrows) -and (Test-Path -LiteralPath (Join-Path $relOut 'SHA256SUMS'))
        $relJunctionOut = Join-Path 'jonction-parente' 'sous-dossier'
        $relJunctionInstaller = Join-Path $relJunctionOut $installerName
        $relJunctionThrows = $false
        try {
            & $pkgScript -Version $version @pkgCommon -InstallerFile $relJunctionInstaller -OutDir $relJunctionOut | Out-Null
        } catch {
            if ($_.Exception.Message -match "point d'analyse|jonction|lien") { $relJunctionThrows = $true }
        }
        Verifier 'L4-22 chemins relatifs sous Push-Location : OutDir/installateur resolus par PowerShell et jonction relative rejetee' ($relOk -and $relJunctionThrows)
    } finally {
        Pop-Location
    }

    $noCleanupOut = Join-Path $TmpRoot 'err-sans-nettoyage'
    $throws = $false
    try {
        & $buildScript -Version $version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -OutDir $noCleanupOut -CleanupScript (Join-Path $TmpRoot 'absent-nettoyage.ps1') | Out-Null
    } catch {
        if ($_.Exception.Message -match 'fichier requis manquant') { $throws = $true }
    }
    Verifier 'L4-22 script de nettoyage manquant : l''installeur n''est pas construit' ($throws -and -not (Test-Path -LiteralPath (Join-Path $noCleanupOut $installerName)))
} finally {
    foreach ($junction in $JunctionsToRemove) {
        if (Test-Path -LiteralPath $junction) {
            try { [System.IO.Directory]::Delete($junction, $false) } catch { }
        }
    }
    if (Test-Path -LiteralPath $TmpRoot) {
        Remove-Item -LiteralPath $TmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($echecs -eq 0) {
    Write-Host 'tout passe'
    exit 0
}
Write-Host ("$echecs echec(s)")
exit 1
