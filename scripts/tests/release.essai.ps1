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

    $uploadSetup = $wfRaw -match 'dist/\*-setup\.exe'
    $releaseAttachInstaller = $wfRaw -match '"dist/\$\{INSTALLER_NAME\}"'
    $releaseDraft = $wfRaw -match '--draft'
    Verifier 'L4-21 workflow : upload, attestation et brouillon de release incluent l''installeur' ($uploadSetup -and $releaseAttachInstaller -and $releaseDraft -and ($wfRaw -match 'Attester la provenance du zip, de l''installateur et de SHA256SUMS'))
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

    $readme = Get-Content -LiteralPath (Join-Path $RepoRoot 'README.md') -Raw -Encoding UTF8
    $notice = Get-Content -LiteralPath (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -Raw -Encoding UTF8
    $readmeOk = ($readme -match 'installateur Inno Setup') -and ($readme -match 'zip portable') -and ($readme -match 'SmartScreen') -and ($readme -match 'SHA256SUMS') -and ($readme -match 'ne lancez pas le fichier')
    $noticeOk = ($notice -match 'utsushi-[0-9]+\.[0-9]+\.[0-9]+-windows-x64-setup\.exe') -and ($notice -match 'utsushi-[0-9]+\.[0-9]+\.[0-9]+-windows-x64\.zip') -and ($notice -match 'SmartScreen') -and ($notice -match 'SHA256SUMS') -and ($notice -match "Si l'empreinte ne correspond pas") -and ($notice -match 'ne lancez pas le fichier') -and ($notice -match 'sans droits administrateur')
    Verifier 'L4-23 README et notice : installateur, zip, SmartScreen, SHA256 et cas d''empreinte divergente' ($readmeOk -and $noticeOk)
    $cadrage = Get-Content -LiteralPath (Join-Path $RepoRoot 'docs\LOT-4-INSTALLEUR.md') -Raw -Encoding UTF8
    $cadrageOk = ($cadrage -match 'L4-20') -and ($cadrage -match 'L4-21') -and ($cadrage -match 'L4-22 \(partie d, cas d''erreur\)') -and ($cadrage -match 'L4-23') -and ($cadrage -match 'L4-24')
    $prevDoc = Get-Content -LiteralPath (Join-Path $RepoRoot 'docs\LOT-PREVERSION-WINDOWS.md') -Raw -Encoding UTF8
    Verifier 'L4-22 cadrage : criteres GIVEN/WHEN/THEN de la partie d avec cas d''erreur et P7/P10 a jour' ($cadrageOk -and ($prevDoc -match 'SHA256SUMS.*installateur'))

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

    $missingOut = Join-Path $TmpRoot 'err-installer-manquant'
    $throws = $false
    try {
        & (Join-Path $RepoRoot 'scripts\package-windows.ps1') -Version $version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -ReadmeFile (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -CleanupScript (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') -InstallerFile (Join-Path $TmpRoot 'absent-setup.exe') -OutDir $missingOut | Out-Null
    } catch {
        if ($_.Exception.Message -match 'L4-20 : installateur introuvable') { $throws = $true }
    }
    Verifier 'L4-22 installateur manquant : refus avant production, aucun SHA256SUMS' ($throws -and -not (Test-Path -LiteralPath (Join-Path $missingOut 'SHA256SUMS')))

    $badInstaller = Join-Path $TmpRoot 'mauvais-nom.exe'
    Copy-Item -LiteralPath $installerPath -Destination $badInstaller
    $badOut = Join-Path $TmpRoot 'err-mauvais-nom'
    $throws = $false
    try {
        & (Join-Path $RepoRoot 'scripts\package-windows.ps1') -Version $version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -ReadmeFile (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -CleanupScript (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') -InstallerFile $badInstaller -OutDir $badOut | Out-Null
    } catch {
        if ($_.Exception.Message -match "nom d'installateur inattendu") { $throws = $true }
    }
    Verifier 'L4-22 installateur mal nomme : refus avant production' ($throws -and -not (Test-Path -LiteralPath (Join-Path $badOut 'SHA256SUMS')))

    $noCleanupOut = Join-Path $TmpRoot 'err-sans-nettoyage'
    $throws = $false
    try {
        & (Join-Path $RepoRoot 'scripts\build-installer.ps1') -Version $version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -OutDir $noCleanupOut -CleanupScript (Join-Path $TmpRoot 'absent-nettoyage.ps1') | Out-Null
    } catch {
        if ($_.Exception.Message -match 'fichier requis manquant') { $throws = $true }
    }
    Verifier 'L4-22 script de nettoyage manquant : l''installeur n''est pas construit' ($throws -and -not (Test-Path -LiteralPath (Join-Path $noCleanupOut $installerName)))
} finally {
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
