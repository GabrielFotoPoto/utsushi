# Mesure en LECTURE SEULE : le droit "TOUS LES PACKAGES D'APPLICATION" (S-1-15-2-1) existe-t-il sur un dossier ? (lot pre-version, sous-lot V1)
# Les fils d'Utsushi (AppContainer) ne demarrent que si ce droit (lecture et execution) couvre le dossier des exe (docs/LOT-PREVERSION-WINDOWS.md, section 4).
# Aucun droit n'est modifie. Les chemins du profil sont ecrits avec %USERPROFILE% : aucune donnee personnelle dans la sortie.
# Usage : powershell -NoProfile -File scripts/mesure-droits-confinement.ps1 [-Dossier <chemin>[,<chemin>...]] [-Json]
# Sans -Dossier : dossiers usuels (Telechargements, Bureau, Documents, %LOCALAPPDATA%, Programs, Program Files, Temp).
param([string[]]$Dossier, [switch]$Json)
$ErrorActionPreference = 'Stop'

$SidPackages = 'S-1-15-2-1'
$Generique = @{ Read = 0x80000000L; Execute = 0x20000000L; All = 0x10000000L }

function Masquer([string]$Chemin) {
    $profil = $env:USERPROFILE
    if ($profil -and $Chemin.StartsWith($profil, [StringComparison]::OrdinalIgnoreCase)) { return '%USERPROFILE%' + $Chemin.Substring($profil.Length) }
    return $Chemin
}

function Mesurer([string]$Chemin) {
    $res = [ordered]@{ chemin = (Masquer $Chemin) }
    if (-not (Test-Path -LiteralPath $Chemin -PathType Container)) { $res.erreur = 'dossier introuvable'; return $res }
    try { $acl = Get-Acl -LiteralPath $Chemin } catch { $res.erreur = 'droits illisibles (' + $_.Exception.GetType().Name + ')'; return $res }
    # SDDL puis RawSecurityDescriptor : le nom localise du SID (francais, anglais) ne se traduit pas toujours, le masque brut est fiable.
    $dacl = (New-Object Security.AccessControl.RawSecurityDescriptor $acl.GetSecurityDescriptorSddlForm('Access')).DiscretionaryAcl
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
    $res.lisible_par_tous_les_packages = ($autorise -and -not $refus)
    $res.refus_explicite = $refus
    $res.heritage_actif = -not $acl.AreAccessRulesProtected
    return $res
}

if (-not $Dossier) {
    $Dossier = @(
        (Join-Path $env:USERPROFILE 'Downloads'), (Join-Path $env:USERPROFILE 'Desktop'), (Join-Path $env:USERPROFILE 'Documents'),
        $env:LOCALAPPDATA, (Join-Path $env:LOCALAPPDATA 'Programs'), $env:ProgramFiles, $env:TEMP) | Where-Object { $_ }
}
$os = Get-CimInstance Win32_OperatingSystem
$rapport = [ordered]@{
    windows = [ordered]@{ version = $os.Version; legende = $os.Caption }
    sid_mesure = $SidPackages
    dossiers = @($Dossier | ForEach-Object { Mesurer $_ })
}
if ($Json) { $rapport | ConvertTo-Json -Depth 5 } else {
    "Windows : $($rapport.windows.legende) ($($rapport.windows.version))"
    foreach ($d in $rapport.dossiers) {
        if ($d.erreur) { "{0} : {1}" -f $d.chemin, $d.erreur }
        else { "{0} : {1}{2}" -f $d.chemin, $(if ($d.lisible_par_tous_les_packages) { 'LISIBLE' } else { 'NON lisible' }), $(if ($d.refus_explicite) { ' (refus explicite)' } else { '' }) }
    }
}
