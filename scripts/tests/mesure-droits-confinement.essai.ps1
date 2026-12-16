# Essai (script autonome, pas du Pester) de scripts/mesure-droits-confinement.ps1 sur des dossiers fabriques (ZZ-TEST), sans toucher aux dossiers de l'utilisateur.
# Usage : powershell -NoProfile -File scripts/tests/mesure-droits-confinement.essai.ps1 (code 0 = tout passe).
$ErrorActionPreference = 'Stop'
$script = Join-Path (Split-Path -Parent $PSScriptRoot) 'mesure-droits-confinement.ps1'
$echecs = 0
function Verifier([string]$Nom, [bool]$Condition) {
    if ($Condition) { Write-Host "ok   $Nom" } else { Write-Host "ECHEC $Nom"; $script:echecs++ }
}
function Appliquer-Droits([string[]]$Arguments) {
    & icacls @Arguments | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls a echoue (code $LASTEXITCODE) : $($Arguments -join ' ')" }
}
function Sddl([string]$Chemin) { (Get-Acl -LiteralPath $Chemin).GetSecurityDescriptorSddlForm('Access') }

$racine = Join-Path ([IO.Path]::GetTempPath()) ("ZZ-TEST-droits-" + [Guid]::NewGuid().ToString('N'))
$sans = Join-Path $racine 'sans'; $avec = Join-Path $racine 'avec'; $refus = Join-Path $racine 'refus'; $absent = Join-Path $racine 'absent'
New-Item -ItemType Directory -Path $sans, $avec, $refus | Out-Null
try {
    # Fixtures : on retire l'heritage pour ne mesurer que nos entrees.
    foreach ($d in $sans, $avec, $refus) { Appliquer-Droits @($d, '/inheritance:r', '/grant', '*S-1-5-32-544:(OI)(CI)F') }
    Appliquer-Droits @($avec, '/grant', '*S-1-15-2-1:(OI)(CI)(RX)')
    Appliquer-Droits @($refus, '/grant', '*S-1-15-2-1:(OI)(CI)(RX)', '/deny', '*S-1-15-2-1:(OI)(CI)(RX)')
    $avant = @{}; foreach ($d in $sans, $avec, $refus) { $avant[$d] = Sddl $d }

    $invalide = 'ZZ-TEST-nul' + [char]0 + 'fin'
    $json = & $script -Dossier $sans, $avec, $refus, $absent, $invalide, '' -Json | Out-String
    $texte = & $script -Dossier $sans, $avec, $refus, $absent, $invalide, '' | Out-String
    $r = $json | ConvertFrom-Json
    $parLibelle = @{}; foreach ($m in $r.dossiers) { $parLibelle[$m.libelle] = $m }

    Verifier 'dossier sans entree pour S-1-15-2-1 : droit absent' ($parLibelle['dossier-1'].droit_packages_present -eq $false)
    Verifier 'dossier avec (RX) : droit present' ($parLibelle['dossier-2'].droit_packages_present -eq $true)
    Verifier 'entree de refus : droit non present et refus signale' (($parLibelle['dossier-3'].droit_packages_present -eq $false) -and ($parLibelle['dossier-3'].refus_explicite -eq $true))
    Verifier 'dossier absent : erreur lisible, pas de plantage' ($parLibelle['dossier-4'].erreur -match 'introuvable')
    Verifier 'entree invalide (NUL) ou vide : erreur generique, le rapport continue' (($parLibelle['dossier-5'].erreur -match 'introuvable') -and ($parLibelle['dossier-6'].erreur -match 'introuvable') -and ($r.dossiers.Count -eq 6))
    Verifier 'la sortie se presente comme un indicateur' (($r.avertissement -match 'indicateur') -and ($texte -match 'indicateur'))
    $apres = @{}; foreach ($d in $sans, $avec, $refus) { $apres[$d] = Sddl $d }
    Verifier 'la mesure ne modifie aucune liste de droits (comparaison avant et apres)' (($avant.Keys | Where-Object { $avant[$_] -ne $apres[$_] }).Count -eq 0)
    Verifier 'version de Windows renseignee' ([bool]$r.windows.version)
    foreach ($sortie in @(@('JSON', $json), @('texte', $texte))) {
        $nom, $contenu = $sortie
        Verifier "sortie $nom : aucun chemin, ni nom d'utilisateur, ni nom de dossier fabrique" (-not ($contenu -match [Regex]::Escape($racine)) -and -not ($contenu -match 'ZZ-TEST-droits') -and -not ($contenu -match [Regex]::Escape($env:USERNAME)) -and -not ($contenu -match [Regex]::Escape((Split-Path -Leaf $env:USERPROFILE))))
    }
    # Dossiers usuels : libelles fixes, jamais de chemin (sortie texte).
    $usuels = & $script | Out-String
    Verifier 'dossiers usuels : libelles fixes, aucun chemin du profil' (($usuels -match 'Telechargements') -and -not ($usuels -match [Regex]::Escape((Split-Path -Leaf $env:USERPROFILE))) -and -not ($usuels -match '[A-Za-z]:[\/]'))
} finally {
    & icacls $racine /reset /t /c | Out-Null
    Remove-Item -Recurse -Force $racine -ErrorAction SilentlyContinue
}
if ($echecs -gt 0) { Write-Host "$echecs echec(s)"; exit 1 }
Write-Host 'tout passe'
