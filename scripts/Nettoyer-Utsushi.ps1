#Requires -Version 5.1
<#
Nettoyage complet des donnees locales et des cles HKCU d'Utsushi.
Sans privilege administrateur, sans reseau, sans journal. Affiche toujours les cibles
et demande une confirmation explicite (o) avant toute suppression. -WhatIf ne supprime rien.
Le dossier local vient du dossier connu Windows (GetFolderPath), jamais de LOCALAPPDATA.
Pour l'essai uniquement, le script est dot-source dans un processus qui remplace
Get-LocalAppDataRoot, Test-RecycleBinAvailable et Invoke-DeleteAppContainerProfile
par des doubles ; l'execution normale n'expose aucun moyen de detourner ces fonctions.
Si la Corbeille est indisponible sur le volume, la suppression definitive demandee
doit etre confirmee par le mot SUPPRIMER ; toute autre reponse annule.
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$OwnedDataNames = @(
    'preferences.toml',
    'resume.dat',
    'resume.key',
    'recent.dat',
    'exclusions.dat',
    'intro.dat',
    'utsushi.log',
    'utsushi.log.1',
    'preferences.toml.tmp',
    'resume.dat.tmp',
    'resume.key.tmp',
    'recent.dat.tmp',
    'exclusions.dat.tmp',
    'intro.dat.tmp'
)
$Extensions = @('mp4', 'mov', 'mkv', 'avi')
$ProfileNames = @('utsushi.analyze', 'utsushi.decode', 'utsushi.audio')
$ProcessNames = @('utsushi', 'utsushi-decode', 'utsushi-analyze-child', 'utsushi-audio')
$HKCU = [Microsoft.Win32.Registry]::CurrentUser
$script:Failed = $false
$script:NativeLoaded = $false

function Stop-Cleanup([string]$Message) {
    Write-Host ("Refus : " + $Message)
    exit 1
}

function Get-ExistingItem([string]$Path) {
    try {
        return Get-Item -LiteralPath $Path -Force -ErrorAction Stop
    } catch {
        return $null
    }
}

function Test-IsReparseItem($Item) {
    if ($null -eq $Item) { return $false }
    return (($Item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
}

function Assert-NoReparseChain([string]$Path) {
    $full = [System.IO.Path]::GetFullPath($Path)
    $root = [System.IO.Path]::GetPathRoot($full)
    if ($root -notmatch '^[A-Za-z]:\\$') { return $false }
    $prefix = $root
    $rootItem = Get-ExistingItem $prefix
    if (Test-IsReparseItem $rootItem) { return $false }
    $relative = $full.Substring($root.Length)
    foreach ($part in @($relative -split '\\' | Where-Object { $_ -ne '' })) {
        $prefix = Join-Path $prefix $part
        $item = Get-ExistingItem $prefix
        if ($null -ne $item) {
            if (Test-IsReparseItem $item) { return $false }
        }
    }
    return $true
}

function Test-IsUnderRoot([string]$Path, [string]$Root) {
    $p = [System.IO.Path]::GetFullPath($Path).TrimEnd('\')
    $r = [System.IO.Path]::GetFullPath($Root).TrimEnd('\')
    return $p.StartsWith($r + '\', [System.StringComparison]::OrdinalIgnoreCase)
}

function Test-HKCUKey([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $false }
    $k.Close()
    return $true
}

function Get-HKCUValueInfo([string]$SubKey, [string]$Name) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) {
        return [pscustomobject]@{ Exists = $false; Value = $null }
    }
    try {
        if (-not (@($k.GetValueNames()) -contains $Name)) {
            return [pscustomobject]@{ Exists = $false; Value = $null }
        }
        $value = $k.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        return [pscustomobject]@{ Exists = $true; Value = $value }
    } finally {
        $k.Close()
    }
}

function Test-IsEmptyHKCUKey([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $false }
    try {
        return (($k.ValueCount -eq 0) -and ($k.SubKeyCount -eq 0))
    } finally {
        $k.Close()
    }
}

function Get-UtsushiProcesses {
    return @(Get-Process -Name $ProcessNames -ErrorAction SilentlyContinue)
}

function Refuse-IfReparse([string]$Path, [string]$Label) {
    $item = Get-ExistingItem $Path
    if ($null -eq $item) { return }
    if (Test-IsReparseItem $item) {
        Stop-Cleanup ("$Label est une jonction ou un lien symbolique : " + $Path)
    }
    if (-not (Assert-NoReparseChain $Path)) {
        Stop-Cleanup ("$Label ou un parent est un point d'analyse : " + $Path)
    }
}

function Get-LocalAppDataRoot {
    return [Environment]::GetFolderPath('LocalApplicationData')
}

function Ensure-CleanupNative {
    if ($script:NativeLoaded) { return }
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class UtsushiCleanupNative {
    [StructLayout(LayoutKind.Sequential)]
    public struct SHQUERYRBINFO {
        public int cbSize;
        public long i64Size;
        public long i64NumItems;
    }
    [DllImport("userenv.dll", CharSet = CharSet.Unicode)]
    public static extern int DeleteAppContainerProfile(string pszAppContainerName);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHQueryRecycleBin(string pszRootPath, ref SHQUERYRBINFO pSHQueryRBInfo);
    public static bool RecycleBinAvailable(string root) {
        SHQUERYRBINFO info = new SHQUERYRBINFO();
        info.cbSize = Marshal.SizeOf(typeof(SHQUERYRBINFO));
        return SHQueryRecycleBin(root, ref info) == 0;
    }
}
'@ -ErrorAction Stop
    $script:NativeLoaded = $true
}

function Invoke-DeleteAppContainerProfile([string]$Name) {
    Ensure-CleanupNative
    return [UtsushiCleanupNative]::DeleteAppContainerProfile($Name)
}

function Test-RecycleBinAvailable([string]$VolumeRoot) {
    try {
        $policy = Get-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer' -Name NoRecycleFiles -ErrorAction SilentlyContinue
        if ($null -ne $policy -and $policy.NoRecycleFiles -eq 1) { return $false }
        Ensure-CleanupNative
        return [bool][UtsushiCleanupNative]::RecycleBinAvailable($VolumeRoot)
    } catch {
        return $false
    }
}

function Test-IsProfileAbsentCode([int]$Hr) {
    return (($Hr -eq -2147023728) -or ($Hr -eq -2147024894) -or ($Hr -eq -2147024893))
}

function Resolve-SafeRoot([string]$Candidate) {
    if ([string]::IsNullOrWhiteSpace($Candidate)) {
        Stop-Cleanup "LOCALAPPDATA est absent."
    }
    if (-not [System.IO.Path]::IsPathRooted($Candidate)) {
        Stop-Cleanup "LOCALAPPDATA est relatif."
    }
    if ($Candidate -match '^(\\\\|//|\\\?\\)') {
        Stop-Cleanup "LOCALAPPDATA est un chemin reseau ou etendu."
    }
    try {
        $normalized = [System.IO.Path]::GetFullPath($Candidate).TrimEnd('\')
    } catch {
        Stop-Cleanup "LOCALAPPDATA est invalide."
    }
    $root = [System.IO.Path]::GetPathRoot($normalized)
    if ($root -notmatch '^[A-Za-z]:\\$' -or $normalized -eq $root.TrimEnd('\')) {
        Stop-Cleanup "LOCALAPPDATA n'est pas un dossier local valide."
    }
    try {
        $drive = New-Object System.IO.DriveInfo($root)
        if ($drive.DriveType -ne [System.IO.DriveType]::Fixed) {
            Stop-Cleanup "LOCALAPPDATA n'est pas sur un disque local fixe."
        }
    } catch {
        Stop-Cleanup "LOCALAPPDATA est introuvable."
    }
    $item = Get-ExistingItem $normalized
    if ($null -eq $item -or -not $item.PSIsContainer) {
        Stop-Cleanup "LOCALAPPDATA est introuvable."
    }
    if (-not (Assert-NoReparseChain $normalized)) {
        Stop-Cleanup "LOCALAPPDATA ou un parent est un point d'analyse."
    }
    return $normalized
}

function Assert-CleanupStillValid {
    param(
        [string]$ExpectedRoot,
        [string]$DataDir,
        [string]$PackagesDir,
        [object[]]$DataFiles
    )
    $now = Resolve-SafeRoot (Get-LocalAppDataRoot)
    if (-not $now.Equals($ExpectedRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        Stop-Cleanup "LOCALAPPDATA a change pendant la confirmation."
    }
    if (-not (Test-IsUnderRoot $DataDir $ExpectedRoot) -or -not (Test-IsUnderRoot $PackagesDir $ExpectedRoot)) {
        Stop-Cleanup "Chemin de nettoyage hors de LOCALAPPDATA."
    }
    Refuse-IfReparse $DataDir "Le dossier de donnees"
    Refuse-IfReparse $PackagesDir "Le dossier Packages"
    $dItem = Get-ExistingItem $DataDir
    if ($null -ne $dItem -and -not $dItem.PSIsContainer) {
        Stop-Cleanup ("Le chemin des donnees locales n'est pas un dossier : " + $DataDir)
    }
    $pItem = Get-ExistingItem $PackagesDir
    if ($null -ne $pItem -and -not $pItem.PSIsContainer) {
        Stop-Cleanup ("Le chemin Packages n'est pas un dossier : " + $PackagesDir)
    }
    if ($null -ne $dItem) {
        foreach ($child in @(Get-ChildItem -LiteralPath $DataDir -Force)) {
            if (Test-IsReparseItem $child) {
                Stop-Cleanup ("Lien ou point d'analyse dans le dossier de donnees : " + $child.FullName)
            }
        }
    }
    foreach ($file in @($DataFiles)) {
        if ($null -eq $file) { continue }
        $full = $file.FullName
        if (-not (Test-IsUnderRoot $full $DataDir)) {
            Stop-Cleanup ("Cible hors du dossier de donnees : " + $full)
        }
        $item = Get-ExistingItem $full
        if ($null -ne $item) {
            if ((Test-IsReparseItem $item) -or $item.PSIsContainer) {
                Stop-Cleanup ("Cible devenue lien ou dossier : " + $full)
            }
        }
    }
    foreach ($name in $ProfileNames) {
        $profilePath = Join-Path $PackagesDir $name
        if (-not (Test-IsUnderRoot $profilePath $PackagesDir)) {
            Stop-Cleanup ("Profil hors du dossier Packages : " + $name)
        }
        Refuse-IfReparse $profilePath ("Le profil " + $name)
        $profileItem = Get-ExistingItem $profilePath
        if ($null -ne $profileItem -and -not $profileItem.PSIsContainer) {
            Stop-Cleanup ("Le chemin du profil n'est pas un dossier : " + $profilePath)
        }
    }
    $running = @(Get-UtsushiProcesses)
    if ($running.Count -gt 0) {
        Stop-Cleanup "Utsushi est encore ouvert. Aucune suppression."
    }
}

function Invoke-UtsushiCleanup {
    [CmdletBinding(SupportsShouldProcess = $true)]
    param()

    $script:Failed = $false
    $script:NativeLoaded = $false
    $localAppData = Resolve-SafeRoot (Get-LocalAppDataRoot)

$dataDir = Join-Path $localAppData 'Utsushi'
$packagesDir = Join-Path $localAppData 'Packages'
if (-not (Test-IsUnderRoot $dataDir $localAppData)) {
    Stop-Cleanup "Dossier de donnees hors de LOCALAPPDATA."
}
if (-not (Test-IsUnderRoot $packagesDir $localAppData)) {
    Stop-Cleanup "Dossier Packages hors de LOCALAPPDATA."
}
Refuse-IfReparse $dataDir "Le dossier de donnees"
Refuse-IfReparse $packagesDir "Le dossier Packages"

$dataItem = Get-ExistingItem $dataDir
if ($null -ne $dataItem -and -not $dataItem.PSIsContainer) {
    Stop-Cleanup ("Le chemin des donnees locales n'est pas un dossier : " + $dataDir)
}
$packagesItem = Get-ExistingItem $packagesDir
if ($null -ne $packagesItem -and -not $packagesItem.PSIsContainer) {
    Stop-Cleanup ("Le chemin Packages n'est pas un dossier : " + $packagesDir)
}

$profileTargets = New-Object System.Collections.Generic.List[object]
if ($null -ne $packagesItem) {
    foreach ($profile in $ProfileNames) {
        $profilePath = Join-Path $packagesDir $profile
        if (-not (Test-IsUnderRoot $profilePath $packagesDir)) {
            Stop-Cleanup ("Profil hors du dossier Packages : " + $profile)
        }
        Refuse-IfReparse $profilePath ("Le profil " + $profile)
        $profileItem = Get-ExistingItem $profilePath
        if ($null -ne $profileItem) {
            if (-not $profileItem.PSIsContainer) {
                Stop-Cleanup ("Le chemin du profil n'est pas un dossier : " + $profilePath)
            }
            [void]$profileTargets.Add([pscustomobject]@{ Name = $profile; Path = $profilePath })
        }
    }
}

$dataFiles = New-Object System.Collections.Generic.List[object]
$foreignItems = New-Object System.Collections.Generic.List[object]
$dataDirTarget = $false
if ($null -ne $dataItem) {
    $children = @(Get-ChildItem -LiteralPath $dataDir -Force)
    foreach ($child in $children) {
        if (Test-IsReparseItem $child) {
            Stop-Cleanup ("Lien ou point d'analyse dans le dossier de donnees : " + $child.FullName)
        }
        $lower = $child.Name.ToLowerInvariant()
        if (($OwnedDataNames -contains $lower) -and -not $child.PSIsContainer) {
            [void]$dataFiles.Add($child)
        } else {
            [void]$foreignItems.Add($child)
        }
    }
    if ($foreignItems.Count -eq 0) {
        $dataDirTarget = $true
    }
}

$registryKeyTargets = New-Object System.Collections.Generic.List[object]
$registryValueTargets = New-Object System.Collections.Generic.List[object]
$retainedNotes = New-Object System.Collections.Generic.List[string]

foreach ($ext in $Extensions) {
    $progid = "Utsushi.Media.$ext"
    $progidKey = "Software\Classes\$progid"
    if (Test-HKCUKey $progidKey) {
        [void]$registryKeyTargets.Add([pscustomobject]@{
            SubKey = $progidKey
            Display = "HKCU\$progidKey (cle et sous-cles)"
            OnlyIfEmpty = $false
        })
    }
    $owKey = "Software\Classes\.$ext\OpenWithProgids"
    $owValue = Get-HKCUValueInfo $owKey $progid
    if ($owValue.Exists) {
        [void]$registryValueTargets.Add([pscustomobject]@{
            SubKey = $owKey
            Name = $progid
            Display = "HKCU\$owKey -> $progid (valeur)"
        })
    }
}

$registered = Get-HKCUValueInfo 'Software\RegisteredApplications' 'Utsushi'
if ($registered.Exists) {
    if (([string]$registered.Value).Trim().Equals('Software\Utsushi\Capabilities', [System.StringComparison]::OrdinalIgnoreCase)) {
        [void]$registryValueTargets.Add([pscustomobject]@{
            SubKey = 'Software\RegisteredApplications'
            Name = 'Utsushi'
            Display = 'HKCU\Software\RegisteredApplications -> Utsushi (valeur)'
        })
    } else {
        [void]$retainedNotes.Add('HKCU\Software\RegisteredApplications\Utsushi (ne pointe pas vers Utsushi)')
    }
}

$capabilitiesKey = 'Software\Utsushi\Capabilities'
$utsushiKey = 'Software\Utsushi'
$parentWillBeEmpty = $false
if (Test-HKCUKey $utsushiKey) {
    $uk = $HKCU.OpenSubKey($utsushiKey)
    try {
        $uvals = @($uk.GetValueNames())
        $usubs = @($uk.GetSubKeyNames())
    } finally {
        $uk.Close()
    }
    if ($uvals.Count -eq 0 -and $usubs.Count -eq 0) {
        [void]$registryKeyTargets.Add([pscustomobject]@{
            SubKey = $utsushiKey
            Display = "HKCU\$utsushiKey (cle vide)"
            OnlyIfEmpty = $true
        })
    } elseif ($uvals.Count -eq 0 -and $usubs.Count -eq 1 -and $usubs[0] -eq 'Capabilities') {
        $parentWillBeEmpty = $true
    } else {
        if ($usubs -contains 'Capabilities' -or $uvals.Count -gt 0 -or $usubs.Count -gt 0) {
            # Le parent sera examine apres retrait de Capabilities : on ne le cible pas ici.
        }
    }
}
if (Test-HKCUKey $capabilitiesKey) {
    [void]$registryKeyTargets.Add([pscustomobject]@{
        SubKey = $capabilitiesKey
        Display = "HKCU\$capabilitiesKey (cle et sous-cles)"
        OnlyIfEmpty = $false
    })
}
if ($parentWillBeEmpty) {
    [void]$registryKeyTargets.Add([pscustomobject]@{
        SubKey = $utsushiKey
        Display = "HKCU\$utsushiKey (cle vide apres retrait)"
        OnlyIfEmpty = $true
    })
}

$totalTargets = $dataFiles.Count + $(if ($dataDirTarget) { 1 } else { 0 }) + $profileTargets.Count + $registryKeyTargets.Count + $registryValueTargets.Count
$running = @(Get-UtsushiProcesses)
if ($running.Count -gt 0) {
    $names = (@($running | ForEach-Object { $_.ProcessName } | Sort-Object -Unique) -join ', ')
    Stop-Cleanup ("Utsushi est encore ouvert ($names). Fermez-le puis relancez le script.")
}

Write-Host 'Nettoyage complet des donnees Utsushi'
Write-Host ("Donnees locales : " + $dataDir + $(if ($null -eq $dataItem) { ' (absent)' } else { '' }))
if ($null -eq $dataItem) {
    Write-Host '  (dossier de donnees locaux absent)'
}
if ($totalTargets -gt 0) {
    Write-Host 'Cibles a retirer :'
    foreach ($file in $dataFiles) {
        Write-Host ("  [donnees] " + $file.FullName)
    }
    if ($dataDirTarget) {
        Write-Host ("  [dossier] " + $dataDir + " (vide)")
    }
    foreach ($profile in $profileTargets) {
        Write-Host ("  [profil] " + $profile.Name + " (" + $profile.Path + ")")
    }
    foreach ($key in $registryKeyTargets) {
        Write-Host ("  [registre] " + $key.Display)
    }
    foreach ($value in $registryValueTargets) {
        Write-Host ("  [registre] " + $value.Display)
    }
}
if ($foreignItems.Count -gt 0) {
    Write-Host 'Conserves dans le dossier de donnees (hors Utsushi) :'
    foreach ($foreign in $foreignItems) {
        Write-Host ("  [conserve] " + $foreign.FullName)
    }
}
if ($retainedNotes.Count -gt 0) {
    Write-Host 'Conserves (ne designent pas Utsushi ou contiennent autre chose) :'
    foreach ($note in $retainedNotes) {
        Write-Host ("  [conserve] " + $note)
    }
}

if ($totalTargets -eq 0) {
    Write-Host 'Rien a nettoyer.'
    exit 0
}

if ($WhatIfPreference) {
    Write-Host 'Simulation (-WhatIf) : aucune suppression.'
    exit 0
}

$answer = ''
try {
    $answer = Read-Host 'Taper o pour confirmer le nettoyage (toute autre reponse annule)'
} catch {
    $answer = ''
}
$answer = ([string]$answer).TrimStart([char]0xFEFF).Trim().ToLowerInvariant()
if ($answer -ne 'o') {
    Write-Host 'Nettoyage annule : aucune modification.'
    exit 1
}

Assert-CleanupStillValid -ExpectedRoot $localAppData -DataDir $dataDir -PackagesDir $packagesDir -DataFiles $dataFiles.ToArray()

$hasFileTargets = ($dataFiles.Count -gt 0) -or ($dataDirTarget -and ((Get-ExistingItem $dataDir) -ne $null))
$rootVolume = [System.IO.Path]::GetPathRoot($localAppData)
$useRecycle = $true
if ($hasFileTargets) {
    if (-not (Test-RecycleBinAvailable $rootVolume)) {
        Write-Host ("Corbeille indisponible sur le volume " + $rootVolume + " : la suppression des fichiers et dossiers sera DEFINITIVE.")
        $confirm = ''
        try {
            $confirm = Read-Host 'Taper SUPPRIMER pour confirmer la suppression definitive (toute autre reponse annule)'
        } catch {
            $confirm = ''
        }
        $confirm = ([string]$confirm).TrimStart([char]0xFEFF).Trim().ToLowerInvariant()
        if ($confirm -ne 'supprimer') {
            Write-Host 'Nettoyage annule : aucune modification.'
            exit 1
        }
        $useRecycle = $false
    }
}

Assert-CleanupStillValid -ExpectedRoot $localAppData -DataDir $dataDir -PackagesDir $packagesDir -DataFiles $dataFiles.ToArray()
if ($useRecycle) {
    try {
        Add-Type -AssemblyName Microsoft.VisualBasic
    } catch {
        Write-Host 'ECHEC : API Corbeille indisponible, aucune suppression.'
        exit 1
    }
}

foreach ($file in $dataFiles) {
    $full = $file.FullName
    if ($useRecycle) {
        try {
            [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile(
                $full,
                [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs,
                [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin)
            if (Test-Path -LiteralPath $full) {
                throw 'fichier toujours present apres suppression'
            }
            Write-Host ("Retire (Corbeille) : " + $full)
        } catch {
            Write-Host ("ECHEC : " + $full + " : " + $_.Exception.Message)
            $script:Failed = $true
        }
    } else {
        try {
            [System.IO.File]::Delete($full)
            if (Test-Path -LiteralPath $full) {
                throw 'fichier toujours present apres suppression definitive'
            }
            Write-Host ("Supprime definitivement : " + $full)
        } catch {
            Write-Host ("ECHEC : " + $full + " : " + $_.Exception.Message)
            $script:Failed = $true
        }
    }
}

if ($dataDirTarget -and ((Get-ExistingItem $dataDir) -ne $null)) {
    $remaining = @(Get-ChildItem -LiteralPath $dataDir -Force)
    if ($remaining.Count -eq 0) {
        if ($useRecycle) {
            try {
                [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory(
                    $dataDir,
                    [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs,
                    [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin)
                if (Test-Path -LiteralPath $dataDir) {
                    throw 'dossier toujours present apres suppression'
                }
                Write-Host ("Retire (Corbeille) : " + $dataDir)
            } catch {
                Write-Host ("ECHEC : " + $dataDir + " : " + $_.Exception.Message)
                $script:Failed = $true
            }
        } else {
            try {
                [System.IO.Directory]::Delete($dataDir, $false)
                if (Test-Path -LiteralPath $dataDir) {
                    throw 'dossier toujours present apres suppression definitive'
                }
                Write-Host ("Supprime definitivement : " + $dataDir)
            } catch {
                Write-Host ("ECHEC : " + $dataDir + " : " + $_.Exception.Message)
                $script:Failed = $true
            }
        }
    } else {
        Write-Host ("Conserve (non vide) : " + $dataDir)
    }
}

foreach ($name in $ProfileNames) {
    $dir = Join-Path $packagesDir $name
    $hr = -1
    try {
        $hr = [int](Invoke-DeleteAppContainerProfile $name)
        if (Test-Path -LiteralPath $dir) {
            $hr = [int](Invoke-DeleteAppContainerProfile $name)
        }
    } catch {
        Write-Host ("ECHEC profil AppContainer : " + $name + " : " + $_.Exception.Message)
        $script:Failed = $true
        continue
    }
    if (Test-Path -LiteralPath $dir) {
        Write-Host ("ECHEC profil AppContainer laisse : " + $dir + " (code " + $hr + ")")
        $script:Failed = $true
    } elseif (Test-IsProfileAbsentCode $hr) {
        Write-Host ("Profil AppContainer deja absent : " + $name)
    } elseif ($hr -eq 0) {
        Write-Host ("Retire (profil AppContainer) : " + $name)
    } else {
        Write-Host ("ECHEC profil AppContainer : " + $name + " (code " + $hr + ")")
        $script:Failed = $true
    }
}

foreach ($value in $registryValueTargets) {
    try {
        $k = $HKCU.OpenSubKey($value.SubKey, $true)
        if ($null -eq $k) { throw 'cle absente' }
        try {
            $k.DeleteValue($value.Name, $false)
        } finally {
            $k.Close()
        }
        if ((Get-HKCUValueInfo $value.SubKey $value.Name).Exists) {
            throw 'valeur toujours presente'
        }
        Write-Host ("Retire (registre) : " + $value.Display)
    } catch {
        Write-Host ("ECHEC registre : " + $value.Display + " : " + $_.Exception.Message)
        $script:Failed = $true
    }
}

foreach ($key in $registryKeyTargets) {
    try {
        if (Test-HKCUKey $key.SubKey) {
            if ($key.OnlyIfEmpty -and -not (Test-IsEmptyHKCUKey $key.SubKey)) {
                Write-Host ("Conserve (non vide) : " + $key.Display)
                continue
            }
            if (-not $key.OnlyIfEmpty) {
                $HKCU.DeleteSubKeyTree($key.SubKey, $false)
            } else {
                $HKCU.DeleteSubKey($key.SubKey, $false)
            }
        }
        if (Test-HKCUKey $key.SubKey) {
            throw 'cle toujours presente'
        }
        Write-Host ("Retire (registre) : " + $key.Display)
    } catch {
        Write-Host ("ECHEC registre : " + $key.Display + " : " + $_.Exception.Message)
        $script:Failed = $true
    }
}

if ($script:Failed) {
    Write-Host 'Nettoyage incomplet : certaines cibles sont restees (voir ci-dessus).'
    exit 1
}
Write-Host 'Nettoyage termine.'
exit 0

}

# Isolation des essais : le script peut etre dot-source dans un processus de test qui
# remplace Get-LocalAppDataRoot, Test-RecycleBinAvailable et Invoke-DeleteAppContainerProfile.
# En production, le dossier lu vient du dossier connu Windows, jamais d'une variable d'environnement.
if ($MyInvocation.InvocationName -ne '.') {
    if ($WhatIfPreference) {
        Invoke-UtsushiCleanup -WhatIf
    } else {
        Invoke-UtsushiCleanup
    }
}
