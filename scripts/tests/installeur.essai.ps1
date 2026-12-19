# Essai autonome de l'installeur Windows Inno Setup (lot 4, docs/LOT-4-INSTALLEUR.md).
# Usage : pwsh -NoProfile -File scripts/tests/installeur.essai.ps1 [-ReleaseDir <chemin>] [-Version <x.y.z>]
# Installe sous le compte courant seulement, dans le dossier par defaut %LOCALAPPDATA%\Programs\Utsushi,
# puis desinstalle et verifie qu'il ne reste ni fichier ni cle creee par l'essai (registre HKCU).
# Refuse de s'executer si une installation ou des cles Utsushi existent deja, ou si Utsushi tourne.
# Les donnees locales de l'utilisateur (%LOCALAPPDATA%\Utsushi) ne sont jamais modifiees ; leur contenu est compare.
# En local, scripts/verify.ps1 ne lance cet essai que si UTSUSHI_ESSAI_INSTALLEUR=1 ; la CI le lance toujours.

[CmdletBinding()]
param(
    [string]$ReleaseDir = '',
    [string]$Version = ''
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if ([string]::IsNullOrWhiteSpace($ReleaseDir)) {
    $ReleaseDir = Join-Path $RepoRoot 'target\release'
}
if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargo = Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Raw
    if ($cargo -match '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw 'Version introuvable dans Cargo.toml ; passer -Version.'
    }
}

$echecs = 0
function Verifier([string]$Nom, [bool]$Condition) {
    if ($Condition) { Write-Host "ok   $Nom" } else { Write-Host "ECHEC $Nom"; $script:echecs++ }
}

function Get-IconPixelHash([System.Drawing.Icon]$Icon) {
    $bitmap = $Icon.ToBitmap()
    try {
        $stream = New-Object System.IO.MemoryStream
        $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
        $sha = [System.Security.Cryptography.SHA256]::Create()
        return "$($bitmap.Width)x$($bitmap.Height):" + [BitConverter]::ToString($sha.ComputeHash($stream.ToArray()))
    } finally { $bitmap.Dispose() }
}

$Extensions = @('mp4', 'mov', 'mkv', 'avi')
$ProgidOf = @{
    mp4 = 'Utsushi.Media.mp4'
    mov = 'Utsushi.Media.mov'
    mkv = 'Utsushi.Media.mkv'
    avi = 'Utsushi.Media.avi'
}
$TypeNameOf = @{
    mp4 = 'Video MP4'
    mov = 'Video MOV'
    mkv = 'Video MKV'
    avi = 'Video AVI'
}
$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\Utsushi'
$DataDir = Join-Path $env:LOCALAPPDATA 'Utsushi'
$ShortcutPath = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Utsushi.lnk'
$UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{B7F3C2A1-5D4E-4A6B-9C8D-1E2F3A4B5C6D}_is1'
$HKCU = [Microsoft.Win32.Registry]::CurrentUser

function Test-RegKey([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $false }
    $k.Close()
    return $true
}
function Get-RegValue([string]$SubKey, [string]$Name) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $null }
    try {
        return $k.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally { $k.Close() }
}
function Get-RegValueKind([string]$SubKey, [string]$Name) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $null }
    try {
        if (-not (Test-RegValueName $k $Name)) { return $null }
        return $k.GetValueKind($Name).ToString()
    } finally { $k.Close() }
}
function Test-RegValueName($Key, [string]$Name) {
    return (@($Key.GetValueNames()) -contains $Name)
}
function Get-RegValueNames([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return @() }
    try { return @($k.GetValueNames() | Sort-Object) } finally { $k.Close() }
}
function Get-RegSubKeyNames([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return @() }
    try { return @($k.GetSubKeyNames() | Sort-Object) } finally { $k.Close() }
}
function Test-RegKeyEmpty([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $true }
    try { return (($k.ValueCount -eq 0) -and ($k.SubKeyCount -eq 0)) } finally { $k.Close() }
}
function Test-RegKeyNoValues([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $true }
    try { return ($k.ValueCount -eq 0) } finally { $k.Close() }
}
function Snapshot-RegKey([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return '<absent>' }
    try {
        $lines = New-Object System.Collections.Generic.List[string]
        foreach ($name in @($k.GetValueNames() | Sort-Object)) {
            $value = $k.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $kind = $k.GetValueKind($name).ToString()
            $text = if ($value -is [byte[]]) { [Convert]::ToBase64String($value) } else { [string]$value }
            $lines.Add("$name|$kind|$text")
        }
        $lines.Add("SUBKEYS|" + (@($k.GetSubKeyNames() | Sort-Object) -join ','))
        return ($lines -join "`n")
    } finally { $k.Close() }
}
function Get-RegTreeModel([string]$SubKey) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return [pscustomobject][ordered]@{ exists = $false } }
    try {
        $values = New-Object System.Collections.ArrayList
        foreach ($name in @($k.GetValueNames() | Sort-Object)) {
            $kind = $k.GetValueKind($name).ToString()
            $value = $k.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $data = if ($null -eq $value) { $null } elseif ($value -is [byte[]]) { [Convert]::ToBase64String($value) } else { [string]$value }
            [void]$values.Add([pscustomobject][ordered]@{ name = $name; kind = $kind; data = $data })
        }
        $subkeys = New-Object System.Collections.ArrayList
        foreach ($sub in @($k.GetSubKeyNames() | Sort-Object)) {
            $child = Get-RegTreeModel "$SubKey\$sub"
            [void]$subkeys.Add([pscustomobject][ordered]@{ name = $sub; tree = $child })
        }
        return [pscustomobject][ordered]@{ exists = $true; values = @($values); subkeys = @($subkeys) }
    } finally { $k.Close() }
}
function Snapshot-RegTree([string]$SubKey) {
    return ((Get-RegTreeModel $SubKey) | ConvertTo-Json -Depth 100 -Compress)
}
function Get-RegValueMap([string]$SubKey, [string]$Prefix = '') {
    $map = @{}
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $map }
    try {
        foreach ($name in @($k.GetValueNames())) {
            $kind = $k.GetValueKind($name).ToString()
            $value = $k.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $data = if ($null -eq $value) { '<null>' } elseif ($value -is [byte[]]) { [Convert]::ToBase64String($value) } else { [string]$value }
            $path = if ($Prefix) { "$Prefix\$name" } else { $name }
            $map[$path] = "$kind|$data"
        }
        foreach ($sub in @($k.GetSubKeyNames())) {
            $childPrefix = if ($Prefix) { "$Prefix\$sub" } else { $sub }
            $child = Get-RegValueMap "$SubKey\$sub" $childPrefix
            foreach ($childKey in $child.Keys) { $map[$childKey] = $child[$childKey] }
        }
    } finally { $k.Close() }
    return $map
}
function Compare-RegValueMaps($Before, $After) {
    $diff = New-Object System.Collections.Generic.List[string]
    $keys = @(@($Before.Keys) + @($After.Keys) | Sort-Object -Unique)
    foreach ($key in $keys) {
        $b = if ($Before.ContainsKey($key)) { $Before[$key] } else { '<absent>' }
        $a = if ($After.ContainsKey($key)) { $After[$key] } else { '<absent>' }
        if ($b -ne $a) { $diff.Add($key) }
    }
    return @($diff)
}
function Get-MergedExtensionDefault([string]$Ext) {
    $k = [Microsoft.Win32.Registry]::ClassesRoot.OpenSubKey(".$Ext")
    if ($null -eq $k) { return '<absent>' }
    try { return [string]$k.GetValue('', '<absent>') } finally { $k.Close() }
}
function Get-UserChoiceSnapshot {
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($ext in $Extensions) {
        foreach ($path in @(
            "Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.$ext\UserChoice",
            "Software\Microsoft\Windows\Shell\Associations\FileAssociations\.$ext\UserChoice"
        )) {
            $lines.Add("$path|$(Snapshot-RegKey $path)")
        }
    }
    return ($lines -join "`n")
}
function Snapshot-DataDir {
    if (-not (Test-Path -LiteralPath $DataDir)) { return '<absent>' }
    $lines = Get-ChildItem -LiteralPath $DataDir -Force -Recurse | Sort-Object FullName | ForEach-Object {
        $rel = $_.FullName.Substring($DataDir.Length)
        if ($_.PSIsContainer) { "D|$rel" } else { "F|$rel|$((Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash)" }
    }
    return ($lines -join "`n")
}
function Get-AclSddl([string]$Path) {
    return (Get-Acl -LiteralPath $Path).GetSecurityDescriptorSddlForm('Access')
}
function Test-IsReparsePoint([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return $false }
    return (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
}
function Get-InheritedAclSignature([string]$Path) {
    $rules = @((Get-Acl -LiteralPath $Path).Access | Where-Object { $_.IsInherited } | ForEach-Object {
        "$($_.IdentityReference.Value)|$($_.FileSystemRights)|$($_.AccessControlType)|$($_.InheritanceFlags)|$($_.PropagationFlags)"
    } | Sort-Object)
    return ($rules -join "`n")
}
function Get-CanonicalAceLines([string]$Path) {
    $acl = Get-Acl -LiteralPath $Path
    $sddl = $acl.GetSecurityDescriptorSddlForm('Access')
    $lines = @()
    foreach ($m in [regex]::Matches($sddl, '\(([^()]*)\)')) {
        $p = $m.Groups[1].Value -split ';'
        if ($p.Count -ge 6) {
            $flags = $p[1] -replace 'ID', ''
            $r = $p[2]
            if ($r -match '^(?i)(0x1200a9|GRGX|GXGR)$') { $r = 'RX' }
            $sid = $p[5]
            if ($sid -eq 'AC') { $sid = 'S-1-15-2-1' }
            $lines += ($p[0] + '|' + $flags + '|' + $r + '|' + $p[3] + '|' + $p[4] + '|' + $sid)
        }
    }
    return @($lines | Sort-Object -Unique)
}
function Test-ExeContainerAce([string]$Path, [string]$ControlPath) {
    if ((Get-Acl -LiteralPath $Path).AreAccessRulesProtected) { return $false }
    if ((Get-Acl -LiteralPath $ControlPath).AreAccessRulesProtected) { return $false }
    $exeLines = @(Get-CanonicalAceLines $Path)
    $ctlLines = @(Get-CanonicalAceLines $ControlPath)
    if ($exeLines.Count -ne $ctlLines.Count + 1) { return $false }
    $remaining = New-Object System.Collections.ArrayList
    foreach ($x in $ctlLines) { [void]$remaining.Add($x) }
    $added = @()
    foreach ($x in $exeLines) {
        $idx = $remaining.IndexOf($x)
        if ($idx -ge 0) { $remaining.RemoveAt($idx) } else { $added += $x }
    }
    if ($remaining.Count -ne 0) { return $false }
    if ($added.Count -ne 1) { return $false }
    if ($added[0] -ne 'A||RX|||S-1-15-2-1') { return $false }
    return $true
}
function Test-NoExplicitAce([string]$Path) {
    return (@((Get-Acl -LiteralPath $Path).Access | Where-Object { -not $_.IsInherited }).Count -eq 0)
}
function Test-NoOtherExplicitAces([string]$Dir) {
    if (-not (Test-NoExplicitAce $Dir)) { return $false }
    foreach ($name in @('LICENSE', 'README-PREVERSION.md', 'THIRD-PARTY-LICENSES', 'Nettoyer-Utsushi.ps1', 'unins000.exe', 'unins000.dat', 'unins000.msg')) {
        $p = Join-Path $Dir $name
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            if (-not (Test-NoExplicitAce $p)) { return $false }
        }
    }
    return $true
}
function Test-PathHasNoUtsushiFiles([string]$Dir) {
    foreach ($name in @('utsushi.exe', 'utsushi-decode.exe', 'utsushi-analyze-child.exe', 'utsushi-audio.exe', 'LICENSE', 'README-PREVERSION.md', 'THIRD-PARTY-LICENSES', 'Nettoyer-Utsushi.ps1')) {
        if (Test-Path -LiteralPath (Join-Path $Dir $name)) { return $false }
    }
    if (Test-Path -LiteralPath (Join-Path $Dir 'Utsushi')) { return $false }
    return $true
}
function Remove-RegTree([string]$SubKey) {
    if (Test-RegKey $SubKey) { $HKCU.DeleteSubKeyTree($SubKey, $false) }
}
function Remove-RegValueIfPresent([string]$SubKey, [string]$Name) {
    if (Test-RegKey $SubKey) {
        $k = $HKCU.OpenSubKey($SubKey, $true)
        if ($null -ne $k) {
            try {
                if (Test-RegValueName $k $Name) { $k.DeleteValue($Name, $false) }
            } finally { $k.Close() }
        }
    }
}
function Start-Setup([string]$Setup, [string[]]$ExtraArgs = @()) {
    $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') + $ExtraArgs
    $p = Start-Process -FilePath $Setup -ArgumentList $argList -PassThru
    if (-not $p.WaitForExit(120000)) {
        try { $p.Kill() } catch { }
        throw "Delai depasse (120 s) pour l'installeur $Setup"
    }
    return $p.ExitCode
}
function Invoke-Uninstall {
    $un = Join-Path $InstallDir 'unins000.exe'
    if (-not (Test-Path -LiteralPath $un)) { return -1 }
    $p = Start-Process -FilePath $un -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -PassThru
    if (-not $p.WaitForExit(120000)) {
        try { $p.Kill() } catch { }
        throw 'Delai depasse (120 s) pour le desinstalleur'
    }
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and (Test-Path -LiteralPath $InstallDir)) {
        Start-Sleep -Milliseconds 200
    }
    return $p.ExitCode
}
function Find-OurUninstallKeys {
    $found = @()
    $base = $HKCU.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Uninstall')
    if ($null -eq $base) { return @() }
    try {
        foreach ($name in @($base.GetSubKeyNames())) {
            $k = $base.OpenSubKey($name)
            if ($null -eq $k) { continue }
            try {
                $display = [string]$k.GetValue('DisplayName', '')
                $location = [string]$k.GetValue('InstallLocation', '')
                if ($display -match '^Utsushi' -or $location.TrimEnd('\') -ieq $InstallDir) { $found += $name }
            } finally { $k.Close() }
        }
    } finally { $base.Close() }
    return $found
}

# ---- Preconditions : ne jamais toucher une installation ou des cles existantes ----
if (Test-Path -LiteralPath $InstallDir) {
    throw "Installation ou dossier existant detecte : $InstallDir ; essai refuse sans rien modifier."
}
if (Test-Path -LiteralPath $ShortcutPath) {
    throw "Raccourci Utsushi existant detecte : $ShortcutPath ; essai refuse sans rien modifier."
}
$runningFromInstallDir = @(Get-Process -Name 'utsushi', 'utsushi-decode', 'utsushi-analyze-child', 'utsushi-audio' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -and $_.Path.StartsWith($InstallDir, [System.StringComparison]::OrdinalIgnoreCase) } catch { $false }
})
if ($runningFromInstallDir.Count -gt 0) {
    throw 'Un processus Utsushi tourne ; essai refuse sans rien modifier.'
}
foreach ($ext in $Extensions) {
    if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") {
        throw "Cle ProgID Utsushi deja presente pour .$ext ; essai refuse sans rien modifier."
    }
    if (Test-RegKey "Software\Classes\.$ext\OpenWithProgids") {
        $k = $HKCU.OpenSubKey("Software\Classes\.$ext\OpenWithProgids")
        try {
            if (Test-RegValueName $k $ProgidOf[$ext]) {
                throw "Valeur Utsushi deja presente dans .$ext\\OpenWithProgids ; essai refuse sans rien modifier."
            }
        } finally { $k.Close() }
    }
}
if (Test-RegKey 'Software\Utsushi') { throw 'Cle HKCU\Software\Utsushi deja presente ; essai refuse sans rien modifier.' }
if ($null -ne (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) {
    throw 'Valeur Utsushi deja presente dans RegisteredApplications ; essai refuse sans rien modifier.'
}
if (Test-RegKey $UninstallKey) { throw 'Entree de desinstallation Utsushi deja presente ; essai refuse sans rien modifier.' }
if ((Find-OurUninstallKeys).Count -gt 0) { throw 'Une entree de desinstallation Utsushi existe deja ; essai refuse sans rien modifier.' }
$fakeOtherKey = 'Software\Classes\ZZ-TEST-Autre.Media'
$fakeOtherValue = 'ZZ-TEST-Autre.Media'
if (Test-RegKey $fakeOtherKey) { throw 'Cle de test ZZ-TEST-Autre.Media deja presente ; nettoyer avant.' }

foreach ($exe in @('utsushi.exe', 'utsushi-decode.exe', 'utsushi-analyze-child.exe', 'utsushi-audio.exe')) {
    if (-not (Test-Path -LiteralPath (Join-Path $ReleaseDir $exe) -PathType Leaf)) {
        throw "Executable livrable manquant : $(Join-Path $ReleaseDir $exe) (lancer cargo build --workspace --release --locked)."
    }
}

$tmpRoot = Join-Path ([IO.Path]::GetTempPath()) ("ZZ-TEST-installeur-" + [Guid]::NewGuid().ToString('N'))
$tmpOut = Join-Path $tmpRoot 'out'
New-Item -ItemType Directory -Path $tmpOut -Force | Out-Null
$tmpLicenses = Join-Path $tmpRoot 'THIRD-PARTY-LICENSES'
Set-Content -LiteralPath $tmpLicenses -Value 'ZZ-TEST-THIRD-PARTY-LICENSES' -NoNewline
$installed = $false
$fakeOtherValueCreated = $false
$actualPreCaptured = @{}
$actualPreExtExists = @{}
$actualPreBackup = @{}
$actualPreValueMaps = @{}
$preInstallSnapshot = @{}
$preInstallExists = @{}
$preExtDefault = @{}
$preUserChoice = $null
$preDefaults = @{}
$preData = $null
$preShortcut = $false
$emptyPreExtensions = @()
$absentBeforeExts = @()

try {
    # ---- Sauvegarde complete de l'etat reel avant toute modification, puis fixtures ----
    foreach ($ext in $Extensions) {
        $subKey = "Software\Classes\.$ext"
        $actualPreExtExists[$ext] = Test-RegKey $subKey
        $actualPreValueMaps[$ext] = Get-RegValueMap $subKey
        if ($actualPreExtExists[$ext]) {
            $backup = Join-Path $tmpRoot "avant-$ext.reg"
            & reg.exe export "HKCU\$subKey" $backup /y | Out-Null
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $backup -PathType Leaf)) {
                throw "Sauvegarde reg export impossible pour $subKey (code $LASTEXITCODE)"
            }
            $actualPreBackup[$ext] = $backup
        }
        $actualPreCaptured[$ext] = $true
    }
    # Cas GIVEN « cle .ext et OpenWithProgids preexistantes vides » : fixture vide sur une
    # extension absente (en gardant au moins une autre extension absente pour le cas suivant).
    $absentCandidates = @($Extensions | Where-Object { -not $actualPreExtExists[$_] -and $_ -ne 'mp4' })
    $fixtureExt = $null
    if ($absentCandidates.Count -ge 2) {
        $fixtureExt = $absentCandidates[0]
    } else {
        $emptyExisting = @($Extensions | Where-Object {
            $actualPreExtExists[$_] -and (Test-RegKeyNoValues "Software\Classes\.$_") -and (Test-RegKeyEmpty "Software\Classes\.$_\OpenWithProgids")
        })
        if ($emptyExisting.Count -gt 0) { $fixtureExt = $emptyExisting[0] }
    }
    if ($fixtureExt) {
        $k = $HKCU.CreateSubKey("Software\Classes\.$fixtureExt\OpenWithProgids")
        $k.Close()
    }
    # Pour une cle .ext preexistante sans OpenWithProgids, creer le sous-cle vide avant l'instantane.
    foreach ($ext in $Extensions) {
        if ($actualPreExtExists[$ext] -and -not (Test-RegKey "Software\Classes\.$ext\OpenWithProgids")) {
            $k = $HKCU.CreateSubKey("Software\Classes\.$ext\OpenWithProgids")
            $k.Close()
        }
    }
    # L4-7 : faux autre lecteur cree AVANT l'installation et l'instantane complet.
    $reg = $HKCU.CreateSubKey('Software\Classes\.mp4\OpenWithProgids')
    try {
        $reg.SetValue($fakeOtherValue, '', [Microsoft.Win32.RegistryValueKind]::String)
        $fakeOtherValueCreated = $true
    } finally { $reg.Close() }
    $reg2 = $HKCU.CreateSubKey($fakeOtherKey)
    try { $reg2.SetValue('', 'ZZ-TEST') } finally { $reg2.Close() }

    # Instantane complet recursif de chaque cle .ext AVANT l'installation.
    foreach ($ext in $Extensions) {
        $preInstallExists[$ext] = Test-RegKey "Software\Classes\.$ext"
        $preInstallSnapshot[$ext] = Snapshot-RegTree "Software\Classes\.$ext"
        $preExtDefault[$ext] = Get-RegValue "Software\Classes\.$ext" ''
        if ($preInstallExists[$ext]) {
            if ((Test-RegKeyNoValues "Software\Classes\.$ext") -and (Test-RegKeyEmpty "Software\Classes\.$ext\OpenWithProgids")) {
                $emptyPreExtensions += $ext
            }
        } else {
            $absentBeforeExts += $ext
        }
    }
    $preUserChoice = Get-UserChoiceSnapshot
    foreach ($ext in $Extensions) { $preDefaults[$ext] = Get-MergedExtensionDefault $ext }
    $preData = Snapshot-DataDir
    $preShortcut = Test-Path -LiteralPath $ShortcutPath

    # ---- Controles statiques du script Inno ----
    $iss = Get-Content -LiteralPath (Join-Path $RepoRoot 'installer\utsushi.iss') -Raw
    Verifier 'L4-1 script Inno : PrivilegesRequired=lowest' ($iss -match '(?m)^PrivilegesRequired=lowest\s*$')
    $roots = [regex]::Matches($iss, '(?m)^Root:\s*([A-Za-z0-9]+);') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
    Verifier 'L4-1 script Inno : registre HKCU uniquement (aucun HKLM)' (($roots -join ',') -eq 'HKCU')
    Verifier 'L4-8 script Inno : droit S-1-15-2-1 par icacls, cible fichiers seulement' (($iss -match 'S-1-15-2-1') -and ($iss -match 'icacls') -and -not ($iss -match 'Permissions:') -and -not ($iss -match '\(OI\)') -and -not ($iss -match '\(CI\)'))
    Verifier 'L4-8 script Inno : refus des points d''analyse et chemins non locaux' (($iss -match 'FILE_ATTRIBUTE_REPARSE_POINT') -and ($iss -match 'GetDriveTypeW') -and ($iss -match 'ValidateInstallLocation') -and ($iss -match 'PrepareToInstall'))
    $issCleanup = Get-Content -LiteralPath (Join-Path $RepoRoot 'installer\utsushi.iss') -Raw
    Verifier 'L4-14 script Inno : Nettoyer-Utsushi.ps1 livre et case de desinstallation decochee par defaut' (($issCleanup -match 'Nettoyer-Utsushi\.ps1') -and ($issCleanup -match 'CheckBox\.Checked := False') -and ($issCleanup -match 'DeleteFile\(CleanupTempScript\)'))
    $IconPath = Join-Path $RepoRoot 'assets\icone\utsushi.ico'
    $iconDirective = [regex]::Match($iss, '(?m)^SetupIconFile=(.+?)\s*$')
    $buildInstaller = Get-Content -LiteralPath (Join-Path $RepoRoot 'scripts\build-installer.ps1') -Raw
    $iconSetupDirective = $iconDirective.Success -and ($iconDirective.Groups[1].Value -eq '{#IconFile}') -and ($iss -match 'GetEnv\("UTSUSHI_ICON_FILE"\)')
    $iconPassedByBuild = ($buildInstaller -match '''UTSUSHI_ICON_FILE''\s*=\s*\$IconFile') -and ($buildInstaller -match 'Join-Path \$RepoRoot ''assets\\icone\\utsushi\.ico''')
    Verifier 'L4-32 script Inno : SetupIconFile transmis par build-installer.ps1 (UTSUSHI_ICON_FILE), icone du depot par defaut, fichier present' ($iconSetupDirective -and $iconPassedByBuild -and (Test-Path -LiteralPath $IconPath -PathType Leaf))
    Verifier 'L4-32 script Inno : UninstallDisplayIcon vers utsushi.exe' ($iss -match '(?m)^UninstallDisplayIcon=\{app\}\\utsushi\.exe(,0)?\s*$')
    Verifier 'L4-3 script Inno : aucun appel SetAppAsDefault ni ecriture UserChoice' (-not ($iss -match 'SetAppAsDefault') -and -not ($iss -match 'UserChoice\\') -and -not ($iss -match '\[Run\]') -and -not ($iss -match 'Download'))
    $regDeletes = @([regex]::Matches($iss, "RegDeleteKeyIfEmpty\(\s*HKCU\s*,\s*'([^']+)'\)") | ForEach-Object { $_.Groups[1].Value })
    Verifier 'L4-2 script Inno : aucune suppression de cle .ext ni OpenWithProgids' (-not ($iss -match 'uninsdeletekeyifempty') -and (@($regDeletes | Where-Object { $_ -match 'Software\\Classes\\' }).Count -eq 0))
    Verifier 'L4-2 cas prealable : cle .ext et OpenWithProgids preexistantes vides presentes avant installation' ($emptyPreExtensions.Count -gt 0)
    if ($absentBeforeExts.Count -gt 0) {
        Verifier 'L4-2 cas prealable : cle .ext et OpenWithProgids absentes avant installation' $true
    } else {
        Write-Host 'ok   L4-2 cas prealable : cles .ext deja presentes (non touchees), cas absentes non applicable'
    }

    # ---- Compilation de l'installeur ----
    & (Join-Path $RepoRoot 'scripts\build-installer.ps1') -Version $Version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -OutDir $tmpOut | Out-Host
    $setup = Join-Path $tmpOut "utsushi-$Version-windows-x64-setup.exe"
    Verifier 'L4-1 installeur compile' (Test-Path -LiteralPath $setup -PathType Leaf)

    # ---- L4-32 : l'icone embarquee dans l'installeur est celle de utsushi.exe ----
    Add-Type -AssemblyName System.Drawing
    $setupIcon = [System.Drawing.Icon]::ExtractAssociatedIcon($setup)
    $refIcon = New-Object System.Drawing.Icon($IconPath, 32, 32)
    Verifier 'L4-32 icone embarquee dans l''installeur identique a assets/icone/utsushi.ico (32x32)' ((Get-IconPixelHash $setupIcon) -eq (Get-IconPixelHash $refIcon))
    $setupIcon.Dispose()
    $refIcon.Dispose()

    # ---- L4-8 cas d'erreur : dossier d'installation ou parent = point d'analyse ----
    $InstallParent = Split-Path -Parent $InstallDir
    $preParentExists = Test-Path -LiteralPath $InstallParent
    $preParentAcl = if ($preParentExists) { Get-AclSddl $InstallParent } else { '<absent>' }
    if (-not $preParentExists) { New-Item -ItemType Directory -Path $InstallParent -Force | Out-Null }
    $junctionTarget = Join-Path $tmpRoot 'ZZ-TEST-cible-jonction'
    New-Item -ItemType Directory -Path $junctionTarget -Force | Out-Null
    $sentinel = Join-Path $junctionTarget 'ZZ-TEST-sentinel.txt'
    Set-Content -LiteralPath $sentinel -Value 'ZZ-TEST-sentinel' -NoNewline
    $targetAcl = Get-AclSddl $junctionTarget
    $sentinelAcl = Get-AclSddl $sentinel
    $sentinelHash = (Get-FileHash -LiteralPath $sentinel -Algorithm SHA256).Hash
    & cmd.exe /c mklink /J "$InstallDir" "$junctionTarget" | Out-Null
    $linkMade = ($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath $InstallDir) -and (Test-IsReparsePoint $InstallDir)
    Verifier 'L4-8 essai : jonction temporaire creee dans le dossier de test' $linkMade
    if ($linkMade) {
        $codeJunction = Start-Setup $setup
        Verifier 'L4-8 refus : installation dans une jonction echoue (code non nul)' ($codeJunction -ne 0)
        Verifier 'L4-8 refus : aucune ecriture ni droit dans la cible de la jonction' ((Test-Path -LiteralPath $sentinel -PathType Leaf) -and ((Get-FileHash -LiteralPath $sentinel -Algorithm SHA256).Hash -eq $sentinelHash) -and ((Get-AclSddl $junctionTarget) -eq $targetAcl) -and ((Get-AclSddl $sentinel) -eq $sentinelAcl) -and (Test-PathHasNoUtsushiFiles $junctionTarget))
        Verifier 'L4-8 refus : aucun registre, raccourci ni entree de desinstallation cree' ((-not (Test-RegKey 'Software\Utsushi')) -and (-not (Test-RegKey 'Software\Classes\Utsushi.Media.mp4')) -and ($null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) -and (-not (Test-RegKey $UninstallKey)) -and (-not (Test-Path -LiteralPath $ShortcutPath)))
        & cmd.exe /c rmdir "$InstallDir" | Out-Null
        Verifier 'L4-8 essai : jonction retiree sans toucher la cible' ((-not (Test-Path -LiteralPath $InstallDir)) -and (Test-Path -LiteralPath $sentinel -PathType Leaf))
    }
    $parentLink = Join-Path $tmpRoot 'ZZ-TEST-lien-parent'
    & cmd.exe /c mklink /J "$parentLink" "$junctionTarget" | Out-Null
    $parentLinkMade = ($LASTEXITCODE -eq 0) -and (Test-IsReparsePoint $parentLink)
    Verifier 'L4-8 essai : jonction parente temporaire creee' $parentLinkMade
    if ($parentLinkMade) {
        $codeParent = Start-Setup $setup @("/DIR=$parentLink\Utsushi")
        Verifier 'L4-8 refus : installation sous un parent jonction echoue (code non nul)' ($codeParent -ne 0)
        Verifier 'L4-8 refus parent : aucune ecriture ni droit hors du dossier' ((Test-Path -LiteralPath $sentinel -PathType Leaf) -and ((Get-AclSddl $junctionTarget) -eq $targetAcl) -and ((Get-AclSddl $sentinel) -eq $sentinelAcl) -and (Test-PathHasNoUtsushiFiles $junctionTarget) -and (-not (Test-Path -LiteralPath (Join-Path $InstallDir 'utsushi.exe'))))
        Verifier 'L4-8 refus parent : aucun registre, raccourci ni entree de desinstallation cree' ((-not (Test-RegKey 'Software\Utsushi')) -and (-not (Test-RegKey 'Software\Classes\Utsushi.Media.mp4')) -and ($null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) -and (-not (Test-RegKey $UninstallKey)) -and (-not (Test-Path -LiteralPath $ShortcutPath)))
        & cmd.exe /c rmdir "$parentLink" | Out-Null
    }

    # ---- Installation (par utilisateur, sans droits administrateur) ----
    $normalLog = Join-Path $tmpRoot 'setup-normal.log'
    $code = Start-Setup $setup @("/LOG=$normalLog")
    if (($code -ne 0) -and (Test-Path -LiteralPath $normalLog)) {
        Write-Host '--- journal installeur (extrait) ---'
        Get-Content -LiteralPath $normalLog | Select-Object -Last 80 | ForEach-Object { Write-Host $_ }
    }
    $installed = Test-Path -LiteralPath $InstallDir
    Verifier 'L4-1 installation silencieuse reussit (code 0, dossier utilisateur cree)' (($code -eq 0) -and $installed)

    # Fichiers installes : les huit fichiers attendus, identiques aux sources, plus le desinstalleur Inno.
    $expectedHashes = [ordered]@{
        'utsushi.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi.exe') -Algorithm SHA256).Hash
        'utsushi-decode.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi-decode.exe') -Algorithm SHA256).Hash
        'utsushi-analyze-child.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi-analyze-child.exe') -Algorithm SHA256).Hash
        'utsushi-audio.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi-audio.exe') -Algorithm SHA256).Hash
        'LICENSE' = (Get-FileHash -LiteralPath (Join-Path $RepoRoot 'LICENSE') -Algorithm SHA256).Hash
        'README-PREVERSION.md' = (Get-FileHash -LiteralPath (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -Algorithm SHA256).Hash
        'THIRD-PARTY-LICENSES' = (Get-FileHash -LiteralPath $tmpLicenses -Algorithm SHA256).Hash
        'Nettoyer-Utsushi.ps1' = (Get-FileHash -LiteralPath (Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1') -Algorithm SHA256).Hash
    }
    $filesOk = $true
    if ($installed) {
        foreach ($name in $expectedHashes.Keys) {
            $p = Join-Path $InstallDir $name
            if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { $filesOk = $false; continue }
            if ((Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash -ne $expectedHashes[$name]) { $filesOk = $false }
        }
        $allowed = @($expectedHashes.Keys) + @('unins000.exe', 'unins000.dat', 'unins000.msg')
        $unexpected = @(Get-ChildItem -LiteralPath $InstallDir -Force | Where-Object { $allowed -notcontains $_.Name })
        if ($unexpected.Count -ne 0) { $filesOk = $false }
    } else { $filesOk = $false }
    Verifier 'L4-1 les huit fichiers installes sont identiques aux sources, sans fichier en trop' $filesOk
    Verifier 'L4-1 raccourci du menu Demarrer cree' (Test-Path -LiteralPath $ShortcutPath -PathType Leaf)
    $uninstallEntries = Find-OurUninstallKeys
    Verifier 'L4-1 une seule entree de desinstallation, sous HKCU' (($uninstallEntries.Count -eq 1) -and (Test-RegKey $UninstallKey))
    $hkmlKey = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('Software\Utsushi')
    if ($null -ne $hkmlKey) { $hkmlKey.Close() }
    Verifier 'L4-1 aucune ecriture dans HKLM ni Program Files' (($null -eq $hkmlKey) -and -not (Test-Path -LiteralPath (Join-Path $env:ProgramFiles 'Utsushi')) -and -not (Test-Path -LiteralPath (Join-Path ${env:ProgramFiles(x86)} 'Utsushi')))

    # ---- L4-8 : droit (RX) direct sans heritage sur les quatre exe seulement ----
    $exeNamesForAcl = @('utsushi.exe', 'utsushi-decode.exe', 'utsushi-analyze-child.exe', 'utsushi-audio.exe')
    $containerAclOk = $true
    $licenseControl = Join-Path $InstallDir 'LICENSE'
    foreach ($exe in $exeNamesForAcl) {
        if (-not (Test-ExeContainerAce (Join-Path $InstallDir $exe) $licenseControl)) { $containerAclOk = $false }
    }
    Verifier 'L4-8 droit (RX) direct sans heritage pour S-1-15-2-1 sur les quatre exe' $containerAclOk
    $noOtherAceOk = Test-NoExplicitAce $InstallDir
    foreach ($name in @('LICENSE', 'README-PREVERSION.md', 'THIRD-PARTY-LICENSES', 'Nettoyer-Utsushi.ps1', 'unins000.exe', 'unins000.dat', 'unins000.msg')) {
        $p = Join-Path $InstallDir $name
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            if (-not (Test-NoExplicitAce $p)) { $noOtherAceOk = $false }
        }
    }
    Verifier 'L4-8 aucun autre ACE explicite ajoute (dossier, licences, notices, desinstalleur)' $noOtherAceOk
    $inheritedOk = $true
    $inheritedRef = Get-InheritedAclSignature (Join-Path $InstallDir 'LICENSE')
    foreach ($exe in $exeNamesForAcl) {
        if ((Get-InheritedAclSignature (Join-Path $InstallDir $exe)) -ne $inheritedRef) { $inheritedOk = $false }
    }
    Verifier 'L4-8 droits existants des exe inchanges (heritage identique aux autres fichiers)' $inheritedOk
    $parentAclOk = $true
    if ($preParentExists) {
        $parentAclOk = (Test-Path -LiteralPath $InstallParent) -and ((Get-AclSddl $InstallParent) -eq $preParentAcl)
    } elseif (Test-Path -LiteralPath $InstallParent) {
        $parentAclOk = Test-NoExplicitAce $InstallParent
    }
    Verifier 'L4-8 dossier parent %LOCALAPPDATA%\Programs inchange apres installation' $parentAclOk

    # ---- Associations : ProgIDs, capacites, « Ouvrir avec », jamais le defaut ----
    $expectedCommand = '"' + (Join-Path $InstallDir 'utsushi.exe') + '" -- "%1"'
    $expectedIcon = (Join-Path $InstallDir 'utsushi.exe') + ',0'
    $commandsOk = $true
    $typesOk = $true
    $kindOk = $true
    $openWithOk = $true
    foreach ($ext in $Extensions) {
        $pidKey = "Software\Classes\$($ProgidOf[$ext])"
        $cmdKey = "$pidKey\shell\open\command"
        $iconKey = "$pidKey\DefaultIcon"
        if (-not (Test-RegKey $pidKey)) { $commandsOk = $false; continue }
        if ((Get-RegValue $pidKey '') -ne $TypeNameOf[$ext]) { $typesOk = $false }
        if ((Get-RegValue $iconKey '') -ne $expectedIcon) { $commandsOk = $false }
        if ((Get-RegValue $cmdKey '') -ne $expectedCommand) { $commandsOk = $false }
        if ((Get-RegValueKind $cmdKey '') -ne 'String') { $kindOk = $false }
        if ((Get-RegValueKind $cmdKey '') -eq 'ExpandString') { $kindOk = $false }
        $owKey = "Software\Classes\.$ext\OpenWithProgids"
        if (-not (Test-RegKey $owKey)) { $openWithOk = $false; continue }
        if ($null -eq (Get-RegValue $owKey $ProgidOf[$ext])) { $openWithOk = $false }
        $ourValues = @((Get-RegValueNames $owKey) | Where-Object { $_ -like 'Utsushi.Media.*' })
        if (($ourValues.Count -ne 1) -or ($ourValues[0] -ne $ProgidOf[$ext])) { $openWithOk = $false }
        if ($commandsOk -and ($expectedCommand -match 'cmd\.exe|\bstart\b')) { $commandsOk = $false }
    }
    Verifier 'L4-3/L4-6 commande d''association exacte avec -- et %1 entre guillemets' $commandsOk
    Verifier 'L4-6 commande stockee en REG_SZ (pas REG_EXPAND_SZ)' $kindOk
    Verifier 'L4-3 descriptions de type des ProgIDs' $typesOk
    Verifier 'L4-3 valeur additive dans OpenWithProgids pour chaque extension, sans autre valeur Utsushi' $openWithOk

    $capKey = 'Software\Utsushi\Capabilities'
    $capFile = "$capKey\FileAssociations"
    Verifier 'L4-3 capacites : ApplicationName et ApplicationDescription' (((Get-RegValue $capKey 'ApplicationName') -eq 'Utsushi') -and ([bool](Get-RegValue $capKey 'ApplicationDescription')))
    Verifier 'L4-3 RegisteredApplications pointe vers Software\Utsushi\Capabilities' ((Get-RegValue 'Software\RegisteredApplications' 'Utsushi') -eq 'Software\Utsushi\Capabilities')

    $formatsText = Get-Content -LiteralPath (Join-Path $RepoRoot 'crates\utsushi-app\src\formats.rs') -Raw
    $playable = @([regex]::Matches($formatsText, 'FormatEntry\s*\{\s*extension:\s*"([^"]+)"[^\n]*playable:\s*true') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    $capNames = @((Get-RegValueNames $capFile) | Sort-Object)
    $expectedCapNames = @($playable | ForEach-Object { ".$_" } | Sort-Object)
    Verifier 'L4-4 FileAssociations correspond exactement aux extensions playable de formats.rs' (($capNames -join ',') -eq ($expectedCapNames -join ','))
    $capOk = $true
    foreach ($ext in $playable) {
        if ((Get-RegValue $capFile ".$ext") -ne "Utsushi.Media.$ext") { $capOk = $false }
    }
    Verifier 'L4-4 chaque capacite pointe vers le ProgID de son extension' $capOk
    $progidKeys = @()
    $classes = $HKCU.OpenSubKey('Software\Classes')
    try {
        $progidKeys = @($classes.GetSubKeyNames() | Where-Object { $_ -like 'Utsushi.Media.*' } | Sort-Object)
    } finally { $classes.Close() }
    $expectedProgids = @($playable | ForEach-Object { "Utsushi.Media.$_" } | Sort-Object)
    Verifier 'L4-4 exactement un ProgID par extension lisible, aucune extension non lisible' (($progidKeys -join ',') -eq ($expectedProgids -join ','))
    $unsupportedOk = $true
    foreach ($bad in @('m4v', 'webm', 'ogv', 'ts', 'm2ts', 'm4a', 'mp3', 'flac', 'wav')) {
        if (Test-RegKey "Software\Classes\Utsushi.Media.$bad") { $unsupportedOk = $false }
        if ($null -ne (Get-RegValue $capFile ".$bad")) { $unsupportedOk = $false }
    }
    Verifier 'L4-4 aucune extension audio ou reconnue non lisible declaree' $unsupportedOk

    Verifier 'L4-3 UserChoice inchange apres installation' ((Get-UserChoiceSnapshot) -eq $preUserChoice)
    $defaultsOk = $true
    foreach ($ext in $Extensions) {
        if ((Get-MergedExtensionDefault $ext) -ne $preDefaults[$ext]) { $defaultsOk = $false }
        # Seul OpenWithProgids a pu gagner une valeur ; la valeur par defaut doit rester identique.
        if ((Get-RegValue "Software\Classes\.$ext" '') -ne $preExtDefault[$ext]) { $defaultsOk = $false }
    }
    Verifier 'L4-3 association par defaut inchangee apres installation' $defaultsOk

    # ---- L4-8 mise a jour d'une installation existante : ACE sur les nouveaux binaires ----
    $codeUpgrade = Start-Setup $setup
    $upgradeAclOk = $true
    $upgradeControl = Join-Path $InstallDir 'LICENSE'
    foreach ($exe in $exeNamesForAcl) {
        if (-not (Test-ExeContainerAce (Join-Path $InstallDir $exe) $upgradeControl)) { $upgradeAclOk = $false }
    }
    $parentAclUpgrade = $true
    if ($preParentExists) {
        $parentAclUpgrade = (Test-Path -LiteralPath $InstallParent) -and ((Get-AclSddl $InstallParent) -eq $preParentAcl)
    } elseif (Test-Path -LiteralPath $InstallParent) {
        $parentAclUpgrade = Test-NoExplicitAce $InstallParent
    }
    Verifier 'L4-8 mise a jour : ACE exacte sur les nouveaux binaires, aucun autre ACE, une seule entree' (($codeUpgrade -eq 0) -and $upgradeAclOk -and (Test-NoOtherExplicitAces $InstallDir) -and ((Find-OurUninstallKeys).Count -eq 1) -and (Test-RegKey $UninstallKey) -and $parentAclUpgrade)

    # ---- Desinstallation ----
    $ucode = Invoke-Uninstall
    $installed = Test-Path -LiteralPath $InstallDir
    Verifier 'L4-2 desinstallation silencieuse reussit (code 0)' ($ucode -eq 0)
    Verifier 'L4-2 dossier d''installation, raccourci et entree de desinstallation retires' ((-not (Test-Path -LiteralPath $InstallDir)) -and (-not (Test-Path -LiteralPath $ShortcutPath)) -and (-not (Test-RegKey $UninstallKey)) -and ((Find-OurUninstallKeys).Count -eq 0))
    $parentAclClean = $true
    if ($preParentExists) {
        $parentAclClean = (Test-Path -LiteralPath $InstallParent) -and ((Get-AclSddl $InstallParent) -eq $preParentAcl)
    } elseif (Test-Path -LiteralPath $InstallParent) {
        $parentAclClean = Test-NoExplicitAce $InstallParent
    }
    Verifier 'L4-8 droit absent apres desinstallation (dossier et exe supprimes, parent inchange)' ((-not (Test-Path -LiteralPath $InstallDir)) -and $parentAclClean)
    $keysGone = $true
    foreach ($ext in $Extensions) {
        if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") { $keysGone = $false }
        if ($null -ne (Get-RegValue "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext])) { $keysGone = $false }
    }
    if (Test-RegKey 'Software\Utsushi') { $keysGone = $false }
    if ($null -ne (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) { $keysGone = $false }
    Verifier 'L4-2 toutes les cles et valeurs propres a Utsushi sont retirees' $keysGone
    Verifier 'L4-7 valeur d''un autre lecteur conservee dans OpenWithProgids' ((Get-RegValue 'Software\Classes\.mp4\OpenWithProgids' $fakeOtherValue) -eq '')
    Verifier 'L4-7 cle voisine d''une autre application intacte' ((Get-RegValue $fakeOtherKey '') -eq 'ZZ-TEST')
    Verifier 'L4-7 aucune valeur Utsushi restante dans les cles OpenWithProgids' (-not (@(Get-RegValueNames 'Software\Classes\.mp4\OpenWithProgids') | Where-Object { $_ -like 'Utsushi.Media.*' } | Select-Object -First 1))
    $snapshotOk = $true
    $emptyStill = $true
    $absentStill = $true
    foreach ($ext in $Extensions) {
        $subKey = "Software\Classes\.$ext"
        $owKey = "$subKey\OpenWithProgids"
        if ($preInstallExists[$ext]) {
            if ((Snapshot-RegTree $subKey) -ne $preInstallSnapshot[$ext]) { $snapshotOk = $false }
        } else {
            if (-not (Test-RegKey $subKey) -or -not (Test-RegKey $owKey) -or -not (Test-RegKeyNoValues $subKey) -or -not (Test-RegKeyEmpty $owKey)) { $absentStill = $false }
            if ((@(Get-RegSubKeyNames $subKey) -join ',') -ne 'OpenWithProgids') { $absentStill = $false }
        }
    }
    Verifier 'L4-2/L4-7 instantane complet recursif de chaque cle .ext preexistante identique apres desinstallation' $snapshotOk
    foreach ($ext in $emptyPreExtensions) {
        if (-not (Test-RegKey "Software\Classes\.$ext") -or -not (Test-RegKey "Software\Classes\.$ext\OpenWithProgids") -or -not (Test-RegKeyNoValues "Software\Classes\.$ext") -or -not (Test-RegKeyEmpty "Software\Classes\.$ext\OpenWithProgids")) {
            $emptyStill = $false
        }
    }
    Verifier 'L4-2 cles .ext et OpenWithProgids preexistantes vides toujours presentes et vides apres desinstallation' (($emptyPreExtensions.Count -gt 0) -and $emptyStill)
    if ($absentBeforeExts.Count -gt 0) {
        Verifier 'L4-2 cles absentes avant installation : .ext et OpenWithProgids existent vides apres desinstallation, sans valeur Utsushi' ($absentStill -and $keysGone)
    }
    Verifier 'L4-3 UserChoice et association par defaut inchangees apres desinstallation' (((Get-UserChoiceSnapshot) -eq $preUserChoice) -and (@($Extensions | Where-Object { (Get-MergedExtensionDefault $_) -ne $preDefaults[$_] }).Count -eq 0))
    Verifier 'L4-2 donnees locales %LOCALAPPDATA%\Utsushi conservees et inchangees' ((Snapshot-DataDir) -eq $preData)

    # ---- Reinstallation : une seule entree, pas de doublon, puis desinstallation propre ----
    $code2 = Start-Setup $setup
    $installed2 = Test-Path -LiteralPath $InstallDir
    Verifier 'L4-2 reinstallation reussit sans doublon dans le registre' (($code2 -eq 0) -and $installed2 -and ((Find-OurUninstallKeys).Count -eq 1) -and (Test-RegKey 'Software\Classes\Utsushi.Media.mp4'))
    $ucode2 = Invoke-Uninstall
    $installed3 = Test-Path -LiteralPath $InstallDir
    $cleanSnapshot = $true
    $cleanEmptyStill = $true
    $cleanAbsentStill = $true
    $cleanOwnGone = $true
    foreach ($ext in $Extensions) {
        $subKey = "Software\Classes\.$ext"
        $owKey = "$subKey\OpenWithProgids"
        if ($preInstallExists[$ext]) {
            if ((Snapshot-RegTree $subKey) -ne $preInstallSnapshot[$ext]) { $cleanSnapshot = $false }
        } else {
            if (-not (Test-RegKey $subKey) -or -not (Test-RegKey $owKey) -or -not (Test-RegKeyNoValues $subKey) -or -not (Test-RegKeyEmpty $owKey)) { $cleanAbsentStill = $false }
            if ((@(Get-RegSubKeyNames $subKey) -join ',') -ne 'OpenWithProgids') { $cleanAbsentStill = $false }
        }
        if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") { $cleanOwnGone = $false }
        if ($null -ne (Get-RegValue $owKey $ProgidOf[$ext])) { $cleanOwnGone = $false }
    }
    foreach ($ext in $emptyPreExtensions) {
        if (-not (Test-RegKey "Software\Classes\.$ext") -or -not (Test-RegKey "Software\Classes\.$ext\OpenWithProgids") -or -not (Test-RegKeyNoValues "Software\Classes\.$ext") -or -not (Test-RegKeyEmpty "Software\Classes\.$ext\OpenWithProgids")) {
            $cleanEmptyStill = $false
        }
    }
    $cleanAgain = ($ucode2 -eq 0) -and (-not $installed3) -and (-not (Test-RegKey $UninstallKey)) -and (-not (Test-RegKey 'Software\Utsushi')) -and ($null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) -and $cleanSnapshot -and $cleanEmptyStill -and $cleanAbsentStill -and $cleanOwnGone
    Verifier 'L4-2 deuxieme desinstallation : retour a l''etat propre' $cleanAgain
    $parentAclClean2 = $true
    if ($preParentExists) {
        $parentAclClean2 = (Test-Path -LiteralPath $InstallParent) -and ((Get-AclSddl $InstallParent) -eq $preParentAcl)
    } elseif (Test-Path -LiteralPath $InstallParent) {
        $parentAclClean2 = Test-NoExplicitAce $InstallParent
    }
    Verifier 'L4-8 droit absent apres la deuxieme desinstallation (parent inchange)' ((-not (Test-Path -LiteralPath $InstallDir)) -and $parentAclClean2)
    Verifier 'L4-2 donnees locales toujours inchangees apres reinstallation et desinstallation' ((Snapshot-DataDir) -eq $preData)

    # ---- L4-8 retour arriere : icacls introuvable, puis echec simule apres le premier exe ----
    $issText = (Get-Content -LiteralPath (Join-Path $RepoRoot 'installer\utsushi.iss') -Raw -Encoding UTF8).Replace("`r`n", "`n")
    $missingVariantText = $issText.Replace("Icacls := ExpandConstant('{sys}\icacls.exe');", "Icacls := ExpandConstant('{sys}\ZZ-TEST-icacls-absent.exe');").Replace("SetEnvironmentVariable('UTSUSHI_SETUP_ICACLS', ExpandConstant('{sys}\icacls.exe'));", "SetEnvironmentVariable('UTSUSHI_SETUP_ICACLS', ExpandConstant('{sys}\ZZ-TEST-icacls-absent.exe'));")
    if ($missingVariantText -eq $issText) { throw 'Variante retour arriere : motif icacls introuvable absent' }
    $partialVariantText = $issText.Replace("    if not IsRegularFile(FilePath) then begin`n", "    if (I = 1) or (not IsRegularFile(FilePath)) then begin`n")
    if ($partialVariantText -eq $issText) { throw 'Variante retour arriere : motif echec partiel absent' }
    foreach ($variant in @(
        @{ Tag = 'icacls-absent'; Text = $missingVariantText },
        @{ Tag = 'echec-apres-premier'; Text = $partialVariantText }
    )) {
        $variantIss = Join-Path $tmpRoot ("rollback-" + $variant.Tag + ".iss")
        Set-Content -LiteralPath $variantIss -Value $variant.Text -Encoding UTF8
        $variantOut = Join-Path $tmpOut ("rollback-" + $variant.Tag)
        & (Join-Path $RepoRoot 'scripts\build-installer.ps1') -Version $Version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -OutDir $variantOut -IssPath $variantIss | Out-Null
        $variantSetup = Join-Path $variantOut "utsushi-$Version-windows-x64-setup.exe"
        $variantCode = Start-Setup $variantSetup
        $variantClean = ($variantCode -ne 0) -and (-not (Test-Path -LiteralPath $InstallDir)) -and (-not (Test-RegKey 'Software\Utsushi')) -and (-not (Test-RegKey 'Software\Classes\Utsushi.Media.mp4')) -and ($null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) -and (-not (Test-RegKey $UninstallKey)) -and (-not (Test-Path -LiteralPath $ShortcutPath)) -and ((Get-RegValue 'Software\Classes\.mp4\OpenWithProgids' $fakeOtherValue) -eq '')
        Verifier ("L4-8 echec partiel ({0}) : code non nul, fichiers/registres/raccourci nettoyes" -f $variant.Tag) $variantClean
    }
} finally {
    # Nettoyage d'urgence et restauration de l'etat reel d'avant l'essai.
    if ((Test-Path -LiteralPath $InstallDir) -and -not (Test-IsReparsePoint $InstallDir) -and (Test-Path -LiteralPath (Join-Path $InstallDir 'unins000.exe'))) {
        try {
            $cleanupUninstaller = Start-Process -FilePath (Join-Path $InstallDir 'unins000.exe') -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -PassThru
            if (-not $cleanupUninstaller.WaitForExit(60000)) {
                try { $cleanupUninstaller.Kill() } catch { }
                Write-Host 'ECHEC nettoyage final : delai depasse (60 s) pour le desinstalleur'
                $script:echecs++
            }
        } catch { }
    }
    foreach ($ext in $Extensions) {
        Remove-RegTree "Software\Classes\$($ProgidOf[$ext])"
        Remove-RegValueIfPresent "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext]
    }
    Remove-RegTree 'Software\Utsushi'
    Remove-RegValueIfPresent 'Software\RegisteredApplications' 'Utsushi'
    if ($fakeOtherValueCreated) {
        Remove-RegValueIfPresent 'Software\Classes\.mp4\OpenWithProgids' $fakeOtherValue
        $fakeOtherValueCreated = $false
    }
    Remove-RegTree $fakeOtherKey
    foreach ($ext in $Extensions) {
        if (-not $actualPreCaptured[$ext]) { continue }
        $subKey = "Software\Classes\.$ext"
        if ($actualPreExtExists[$ext]) {
            $diff = @(Compare-RegValueMaps $actualPreValueMaps[$ext] (Get-RegValueMap $subKey))
            if ($diff.Count -gt 0) {
                $backup = if ($actualPreBackup.ContainsKey($ext)) { $actualPreBackup[$ext] } else { $null }
                if (-not $backup -or -not (Test-Path -LiteralPath $backup -PathType Leaf)) {
                    Write-Host "ECHEC restauration de $subKey : fichier d'export introuvable ($backup)"
                    $script:echecs++
                } else {
                    $onlyOurs = $true
                    foreach ($path in $diff) {
                        $leaf = if ($path.Contains('\')) { $path.Substring($path.LastIndexOf('\') + 1) } else { $path }
                        if (-not (($leaf -like 'Utsushi.Media.*') -or ($leaf -eq $fakeOtherValue))) { $onlyOurs = $false }
                    }
                    if (-not $onlyOurs) {
                        Write-Host "ECHEC restauration de $subKey : ecart hors valeur Utsushi ou ZZ-TEST ; restauration manuelle depuis $backup"
                        $script:echecs++
                    } else {
                        & reg.exe import $backup | Out-Null
                        $importCode = $LASTEXITCODE
                        $remainingDiff = @(Compare-RegValueMaps $actualPreValueMaps[$ext] (Get-RegValueMap $subKey))
                        if ($importCode -ne 0 -or $remainingDiff.Count -gt 0) {
                            Write-Host "ECHEC restauration de $subKey depuis $backup (code $importCode)"
                            $script:echecs++
                        }
                    }
                }
            }
        } else {
            $remainingValues = Get-RegValueMap $subKey
            if ($remainingValues.Count -gt 0) {
                Write-Host "ECHEC restauration de $subKey : valeurs restantes sans export d'avant essai"
                $script:echecs++
            }
        }
    }
    if ($parentLink -and (Test-Path -LiteralPath $parentLink) -and (Test-IsReparsePoint $parentLink)) {
        & cmd.exe /c rmdir "$parentLink" | Out-Null
    }
    if ((Test-Path -LiteralPath $InstallDir) -and (Test-IsReparsePoint $InstallDir)) {
        & cmd.exe /c rmdir "$InstallDir" | Out-Null
    } elseif (Test-Path -LiteralPath $InstallDir) {
        # Precondition : le dossier n'existait pas avant l'essai.
        Remove-Item -LiteralPath $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ((-not $preShortcut) -and (Test-Path -LiteralPath $ShortcutPath)) {
        Remove-Item -LiteralPath $ShortcutPath -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
}

if ($echecs -gt 0) {
    Write-Host "$echecs echec(s)"
    exit 1
}
Write-Host 'tout passe'
exit 0
