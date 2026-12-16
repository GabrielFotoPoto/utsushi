# Essai du script scripts/mesure-droits-confinement.ps1 sur des dossiers fabriques (ZZ-TEST), sans toucher aux dossiers de l'utilisateur.
# Usage : powershell -NoProfile -File scripts/tests/mesure-droits-confinement.Tests.ps1 (code 0 = tout passe).
$ErrorActionPreference = 'Stop'
$script = Join-Path (Split-Path -Parent $PSScriptRoot) 'mesure-droits-confinement.ps1'
$echecs = 0
function Verifier([string]$Nom, [bool]$Condition) {
    if ($Condition) { Write-Host "ok   $Nom" } else { Write-Host "ECHEC $Nom"; $script:echecs++ }
}

$racine = Join-Path ([IO.Path]::GetTempPath()) ("ZZ-TEST-droits-" + [Guid]::NewGuid().ToString('N'))
$sans = Join-Path $racine 'sans'; $avec = Join-Path $racine 'avec'; $refus = Join-Path $racine 'refus'
New-Item -ItemType Directory -Path $sans, $avec, $refus | Out-Null
try {
    # Dossier fabriqué : on retire l'héritage pour ne mesurer que nos ACE.
    foreach ($d in $sans, $avec, $refus) { & icacls $d /inheritance:r /grant "*S-1-5-32-544:(OI)(CI)F" | Out-Null }
    & icacls $avec /grant "*S-1-15-2-1:(OI)(CI)(RX)" | Out-Null
    & icacls $refus /grant "*S-1-15-2-1:(OI)(CI)(RX)" /deny "*S-1-15-2-1:(OI)(CI)(RX)" | Out-Null

    $json = & $script -Dossier $sans, $avec, $refus, (Join-Path $racine 'absent') -Json | Out-String
    $r = $json | ConvertFrom-Json
    $parNom = @{}; foreach ($m in $r.dossiers) { $parNom[(Split-Path -Leaf $m.chemin)] = $m }

    Verifier 'dossier sans ACE pour S-1-15-2-1 : lisible = false' ($parNom['sans'].lisible_par_tous_les_packages -eq $false)
    Verifier 'dossier avec (RX) : lisible = true' ($parNom['avec'].lisible_par_tous_les_packages -eq $true)
    Verifier 'ACE de refus : lisible = false et refus signale' (($parNom['refus'].lisible_par_tous_les_packages -eq $false) -and ($parNom['refus'].refus_explicite -eq $true))
    Verifier 'dossier absent : erreur lisible, pas de plantage' ($parNom['absent'].erreur -match 'introuvable')
    Verifier 'la mesure ne modifie aucun droit' ((& icacls $sans | Out-String) -notmatch 'S-1-15-2-1|APPLICATION PACKAGE|PACKAGES D')
    Verifier 'version de Windows renseignee' ([bool]$r.windows.version)
    Verifier 'aucune donnee personnelle : pas de nom d utilisateur dans la sortie' (-not ($json -match [Regex]::Escape($env:USERNAME)))
} finally {
    & icacls $racine /reset /t /c | Out-Null
    Remove-Item -Recurse -Force $racine -ErrorAction SilentlyContinue
}
if ($echecs -gt 0) { Write-Host "$echecs echec(s)"; exit 1 }
Write-Host 'tout passe'
