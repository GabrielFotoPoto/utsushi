# INDICATEUR en LECTURE SEULE : le droit "TOUS LES PACKAGES D'APPLICATION" (S-1-15-2-1) figure-t-il sur un dossier ? (lot pre-version, sous-lot V1)
# Ce n'est PAS un verdict de demarrage : le produit controle les droits effectifs de CHAQUE executable (appcontainer.rs, launch.rs) et accepte
# aussi le SID propre du profil du fils ; seul un essai du produit dit si le lecteur demarre (docs/LOT-PREVERSION-WINDOWS.md, section 4).
# Aucun droit n'est modifie. Aucun chemin n'est ecrit : chaque dossier recoit un libelle sur (nom usuel fixe ou "dossier-N"), erreurs comprises.
# Usage : powershell -NoProfile -File scripts/mesure-droits-confinement.ps1 [-Dossier <chemin>[,<chemin>...]] [-Json]
# Sans -Dossier : dossiers usuels (Telechargements, Bureau, Documents, LocalAppData, Programs, ProgramFiles, Temp).
param([string[]]$Dossier, [switch]$Json)
$ErrorActionPreference = 'Stop'

$SidPackages = 'S-1-15-2-1'
$Generique = @{ Read = 0x80000000L; Execute = 0x20000000L; All = 0x10000000L }

function Mesurer([string]$Libelle, [string]$Chemin) {
    $res = [ordered]@{ libelle = $Libelle }
    # Entree invalide (vide, NUL, caracteres interdits) : meme erreur generique que pour un dossier absent, le rapport continue.
    try { $existe = [bool]$Chemin -and (Test-Path -LiteralPath $Chemin -PathType Container) } catch { $existe = $false }
    if (-not $existe) { $res.erreur = 'dossier introuvable'; return $res }
    try { $acl = Get-Acl -LiteralPath $Chemin } catch { $res.erreur = 'droits illisibles (' + $_.Exception.GetType().Name + ')'; return $res }
    try {
        # SDDL puis RawSecurityDescriptor : le nom localise du SID (francais, anglais) ne se traduit pas toujours, le masque brut est fiable.
        $dacl = (New-Object Security.AccessControl.RawSecurityDescriptor $acl.GetSecurityDescriptorSddlForm('Access')).DiscretionaryAcl
    } catch { $res.erreur = 'liste de droits illisible (' + $_.Exception.GetType().Name + ')'; return $res }
    $autorise = $false; $refus = $false
    foreach ($ace in $dacl) {
        if (-not ($ace -is [Security.AccessControl.CommonAce]) -or $ace.SecurityIdentifier.Value -ne $SidPackages) { continue }
        $m = [int64]$ace.AccessMask -band 0xFFFFFFFFL
        $lecture = ($m -band ($Generique.Read -bor $Generique.All -bor 0x1)) -ne 0
        $execution = ($m -band ($Generique.Execute -bor $Generique.All -bor 0x20)) -ne 0
        $fichiers = ([int]$ace.AceFlags -band 1) -ne 0   # OBJECT_INHERIT_ACE
        if ([int]$ace.AceType -eq 1 -and ($lecture -or $execution)) { $refus = $true }
        if ([int]$ace.AceType -eq 0 -and $lecture -and $execution -and $fichiers) { $autorise = $true }
    }
    $res.droit_packages_present = ($autorise -and -not $refus)
    $res.refus_explicite = $refus
    $res.heritage_actif = -not $acl.AreAccessRulesProtected
    return $res
}

if ($Dossier) {
    $cibles = for ($i = 0; $i -lt $Dossier.Count; $i++) { @{ Libelle = "dossier-$($i + 1)"; Chemin = $Dossier[$i] } }
} else {
    $cibles = @(
        @{ Libelle = 'Telechargements'; Chemin = (Join-Path $env:USERPROFILE 'Downloads') },
        @{ Libelle = 'Bureau'; Chemin = (Join-Path $env:USERPROFILE 'Desktop') },
        @{ Libelle = 'Documents'; Chemin = (Join-Path $env:USERPROFILE 'Documents') },
        @{ Libelle = 'LocalAppData'; Chemin = $env:LOCALAPPDATA },
        @{ Libelle = 'LocalAppData-Programs'; Chemin = (Join-Path $env:LOCALAPPDATA 'Programs') },
        @{ Libelle = 'ProgramFiles'; Chemin = $env:ProgramFiles },
        @{ Libelle = 'Temp'; Chemin = $env:TEMP })
}
$os = Get-CimInstance Win32_OperatingSystem
$rapport = [ordered]@{
    avertissement = "indicateur seulement : le produit controle chaque executable et accepte aussi le SID du profil ; seul un essai du produit dit si le lecteur demarre"
    windows = [ordered]@{ version = $os.Version; legende = $os.Caption }
    sid_mesure = $SidPackages
    dossiers = @($cibles | ForEach-Object { Mesurer $_.Libelle $_.Chemin })
}
if ($Json) { $rapport | ConvertTo-Json -Depth 5 } else {
    "Indicateur seulement (voir l'avertissement du mode -Json) : le produit controle chaque executable."
    "Windows : $($rapport.windows.legende) ($($rapport.windows.version))"
    foreach ($d in $rapport.dossiers) {
        if ($d.erreur) { "{0} : {1}" -f $d.libelle, $d.erreur }
        else { "{0} : droit {1}{2}" -f $d.libelle, $(if ($d.droit_packages_present) { 'present' } else { 'absent' }), $(if ($d.refus_explicite) { ' (refus explicite)' } else { '' }) }
    }
}
