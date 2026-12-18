# Essai autonome de l'installeur Windows Inno Setup (lot 4, docs/LOT-4-INSTALLEUR.md).
# Usage : pwsh -NoProfile -File scripts/tests/installeur.essai.ps1 [-ReleaseDir <chemin>] [-Version <x.y.z>]
# Installe sous le compte courant seulement, dans le dossier par defaut %LOCALAPPDATA%\Programs\Utsushi,
# puis desinstalle et verifie qu'il ne reste ni fichier ni cle creee par l'essai (registre HKCU).
# Refuse de s'executer si une installation ou des cles Utsushi existent deja, ou si Utsushi tourne.
# Les donnees locales de l'utilisateur (%LOCALAPPDATA%\Utsushi) ne sont jamais modifiees ; leur contenu est compare.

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
    $p = Start-Process -FilePath $Setup -ArgumentList $argList -Wait -PassThru
    return $p.ExitCode
}
function Invoke-Uninstall {
    $un = Join-Path $InstallDir 'unins000.exe'
    if (-not (Test-Path -LiteralPath $un)) { return -1 }
    $p = Start-Process -FilePath $un -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -Wait -PassThru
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
if (Get-Process -Name 'utsushi', 'utsushi-decode', 'utsushi-analyze-child', 'utsushi-audio' -ErrorAction SilentlyContinue) {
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

foreach ($exe in @('utsushi.exe', 'utsushi-decode.exe', 'utsushi-analyze-child.exe', 'utsushi-audio.exe')) {
    if (-not (Test-Path -LiteralPath (Join-Path $ReleaseDir $exe) -PathType Leaf)) {
        throw "Executable livrable manquant : $(Join-Path $ReleaseDir $exe) (lancer cargo build --workspace --release --locked)."
    }
}

$preExtKeyExists = @{}
$preOpenWithExists = @{}
$preExtSnapshot = @{}
$preOpenWithSnapshot = @{}
$preExtDefault = @{}
foreach ($ext in $Extensions) {
    $preExtKeyExists[$ext] = Test-RegKey "Software\Classes\.$ext"
    $preOpenWithExists[$ext] = Test-RegKey "Software\Classes\.$ext\OpenWithProgids"
    $preExtSnapshot[$ext] = Snapshot-RegKey "Software\Classes\.$ext"
    $preOpenWithSnapshot[$ext] = Snapshot-RegKey "Software\Classes\.$ext\OpenWithProgids"
    $preExtDefault[$ext] = Get-RegValue "Software\Classes\.$ext" ''
}
$preUserChoice = Get-UserChoiceSnapshot
$preDefaults = @{}
foreach ($ext in $Extensions) { $preDefaults[$ext] = Get-MergedExtensionDefault $ext }
$preData = Snapshot-DataDir
$preShortcut = Test-Path -LiteralPath $ShortcutPath
$fakeOtherKey = 'Software\Classes\ZZ-TEST-Autre.Media'
$fakeOtherValue = 'ZZ-TEST-Autre.Media'
if (Test-RegKey $fakeOtherKey) { throw 'Cle de test ZZ-TEST-Autre.Media deja presente ; nettoyer avant.' }

$tmpRoot = Join-Path ([IO.Path]::GetTempPath()) ("ZZ-TEST-installeur-" + [Guid]::NewGuid().ToString('N'))
$tmpOut = Join-Path $tmpRoot 'out'
New-Item -ItemType Directory -Path $tmpOut -Force | Out-Null
$tmpLicenses = Join-Path $tmpRoot 'THIRD-PARTY-LICENSES'
Set-Content -LiteralPath $tmpLicenses -Value 'ZZ-TEST-THIRD-PARTY-LICENSES' -NoNewline
$installed = $false
$fakeOtherValueCreated = $false

try {
    # ---- Controles statiques du script Inno ----
    $iss = Get-Content -LiteralPath (Join-Path $RepoRoot 'installer\utsushi.iss') -Raw
    Verifier 'L4-1 script Inno : PrivilegesRequired=lowest' ($iss -match '(?m)^PrivilegesRequired=lowest\s*$')
    $roots = [regex]::Matches($iss, '(?m)^Root:\s*([A-Za-z0-9]+);') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
    Verifier 'L4-1 script Inno : registre HKCU uniquement (aucun HKLM)' (($roots -join ',') -eq 'HKCU')
    Verifier 'L4-1 script Inno : aucune modification d''ACL (PR a sans S-1-15-2-1)' (-not ($iss -match 'Permissions:') -and -not ($iss -match 'S-1-15-2-1') -and -not ($iss -match 'icacls'))
    Verifier 'L4-3 script Inno : aucun appel SetAppAsDefault ni ecriture UserChoice' (-not ($iss -match 'SetAppAsDefault') -and -not ($iss -match 'UserChoice\\') -and -not ($iss -match '\[Run\]') -and -not ($iss -match 'Download'))

    # ---- Compilation de l'installeur ----
    & (Join-Path $RepoRoot 'scripts\build-installer.ps1') -Version $Version -ReleaseDir $ReleaseDir -LicensesFile $tmpLicenses -OutDir $tmpOut | Out-Host
    $setup = Join-Path $tmpOut "utsushi-$Version-windows-x64-setup.exe"
    Verifier 'L4-1 installeur compile' (Test-Path -LiteralPath $setup -PathType Leaf)

    # ---- Installation (par utilisateur, sans droits administrateur) ----
    $code = Start-Setup $setup
    $installed = Test-Path -LiteralPath $InstallDir
    Verifier 'L4-1 installation silencieuse reussit (code 0, dossier utilisateur cree)' (($code -eq 0) -and $installed)

    # Fichiers installes : les sept fichiers attendus, identiques aux sources, plus le desinstalleur Inno.
    $expectedHashes = [ordered]@{
        'utsushi.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi.exe') -Algorithm SHA256).Hash
        'utsushi-decode.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi-decode.exe') -Algorithm SHA256).Hash
        'utsushi-analyze-child.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi-analyze-child.exe') -Algorithm SHA256).Hash
        'utsushi-audio.exe' = (Get-FileHash -LiteralPath (Join-Path $ReleaseDir 'utsushi-audio.exe') -Algorithm SHA256).Hash
        'LICENSE' = (Get-FileHash -LiteralPath (Join-Path $RepoRoot 'LICENSE') -Algorithm SHA256).Hash
        'README-PREVERSION.md' = (Get-FileHash -LiteralPath (Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md') -Algorithm SHA256).Hash
        'THIRD-PARTY-LICENSES' = (Get-FileHash -LiteralPath $tmpLicenses -Algorithm SHA256).Hash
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
    Verifier 'L4-1 les sept fichiers installes sont identiques aux sources, sans fichier en trop' $filesOk
    Verifier 'L4-1 raccourci du menu Demarrer cree' (Test-Path -LiteralPath $ShortcutPath -PathType Leaf)
    $uninstallEntries = Find-OurUninstallKeys
    Verifier 'L4-1 une seule entree de desinstallation, sous HKCU' (($uninstallEntries.Count -eq 1) -and (Test-RegKey $UninstallKey))
    $hkmlKey = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('Software\Utsushi')
    if ($null -ne $hkmlKey) { $hkmlKey.Close() }
    Verifier 'L4-1 aucune ecriture dans HKLM ni Program Files' (($null -eq $hkmlKey) -and -not (Test-Path -LiteralPath (Join-Path $env:ProgramFiles 'Utsushi')) -and -not (Test-Path -LiteralPath (Join-Path ${env:ProgramFiles(x86)} 'Utsushi')))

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

    # ---- L4-7 : modifications voisines d'un autre lecteur, a conserver a la desinstallation ----
    if ($installed) {
        $reg = $HKCU.CreateSubKey("Software\Classes\.mp4\OpenWithProgids")
        try {
            $reg.SetValue($fakeOtherValue, '', [Microsoft.Win32.RegistryValueKind]::String)
            $fakeOtherValueCreated = $true
        } finally { $reg.Close() }
        $reg2 = $HKCU.CreateSubKey($fakeOtherKey)
        try { $reg2.SetValue('', 'ZZ-TEST') } finally { $reg2.Close() }
    }

    # ---- Desinstallation ----
    $ucode = Invoke-Uninstall
    $installed = Test-Path -LiteralPath $InstallDir
    Verifier 'L4-2 desinstallation silencieuse reussit (code 0)' ($ucode -eq 0)
    Verifier 'L4-2 dossier d''installation, raccourci et entree de desinstallation retires' ((-not (Test-Path -LiteralPath $InstallDir)) -and (-not (Test-Path -LiteralPath $ShortcutPath)) -and (-not (Test-RegKey $UninstallKey)) -and ((Find-OurUninstallKeys).Count -eq 0))
    $keysGone = $true
    foreach ($ext in $Extensions) {
        if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") { $keysGone = $false }
        if ($null -ne (Get-RegValue "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext])) { $keysGone = $false }
    }
    if (Test-RegKey 'Software\Utsushi') { $keysGone = $false }
    if ($null -ne (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) { $keysGone = $false }
    Verifier 'L4-2 toutes les cles et valeurs creees par l''installeur sont retirees' $keysGone
    Verifier 'L4-7 valeur d''un autre lecteur conservee dans OpenWithProgids' ((Get-RegValue 'Software\Classes\.mp4\OpenWithProgids' $fakeOtherValue) -eq '')
    Verifier 'L4-7 cle voisine d''une autre application intacte' ((Get-RegValue $fakeOtherKey '') -eq 'ZZ-TEST')
    Verifier 'L4-7 aucune valeur Utsushi restante dans les cles OpenWithProgids' (-not (@(Get-RegValueNames 'Software\Classes\.mp4\OpenWithProgids') | Where-Object { $_ -like 'Utsushi.Media.*' } | Select-Object -First 1))
    $preexistingPreserved = $true
    foreach ($ext in $Extensions) {
        if ($preExtKeyExists[$ext]) {
            if ($preOpenWithExists[$ext]) {
                $now = Snapshot-RegKey "Software\Classes\.$ext\OpenWithProgids"
                $beforeLines = @($preOpenWithSnapshot[$ext] -split "`n")
                $nowLines = @($now -split "`n")
                foreach ($line in $beforeLines) {
                    if (($line -notmatch '^SUBKEYS\|') -and ($nowLines -notcontains $line)) { $preexistingPreserved = $false }
                }
            }
            if ((Get-RegValue "Software\Classes\.$ext" '') -ne $preExtDefault[$ext]) { $preexistingPreserved = $false }
        }
    }
    Verifier 'L4-7 valeurs et sous-cles d''extension preexistants conserves' $preexistingPreserved
    Verifier 'L4-3 UserChoice et association par defaut inchangees apres desinstallation' (((Get-UserChoiceSnapshot) -eq $preUserChoice) -and (@($Extensions | Where-Object { (Get-MergedExtensionDefault $_) -ne $preDefaults[$_] }).Count -eq 0))
    Verifier 'L4-2 donnees locales %LOCALAPPDATA%\Utsushi conservees et inchangees' ((Snapshot-DataDir) -eq $preData)

    # Nettoyer la valeur et la cle de test d'un autre lecteur avant le cycle de reinstallation.
    Remove-RegValueIfPresent 'Software\Classes\.mp4\OpenWithProgids' $fakeOtherValue
    $fakeOtherValueCreated = $false
    Remove-RegTree $fakeOtherKey
    if ((-not $preOpenWithExists['mp4']) -and (Test-RegKey 'Software\Classes\.mp4\OpenWithProgids') -and (Test-RegKeyEmpty 'Software\Classes\.mp4\OpenWithProgids')) {
        Remove-RegTree 'Software\Classes\.mp4\OpenWithProgids'
    }
    if ((-not $preExtKeyExists['mp4']) -and (Test-RegKey 'Software\Classes\.mp4') -and (Test-RegKeyEmpty 'Software\Classes\.mp4')) {
        Remove-RegTree 'Software\Classes\.mp4'
    }

    # ---- Reinstallation : une seule entree, pas de doublon, puis desinstallation propre ----
    $code2 = Start-Setup $setup
    $installed2 = Test-Path -LiteralPath $InstallDir
    Verifier 'L4-2 reinstallation reussit sans doublon dans le registre' (($code2 -eq 0) -and $installed2 -and ((Find-OurUninstallKeys).Count -eq 1) -and (Test-RegKey 'Software\Classes\Utsushi.Media.mp4'))
    $ucode2 = Invoke-Uninstall
    $installed3 = Test-Path -LiteralPath $InstallDir
    $cleanKeys = $true
    foreach ($ext in $Extensions) {
        if ($preExtKeyExists[$ext]) {
            if ((Snapshot-RegKey "Software\Classes\.$ext") -ne $preExtSnapshot[$ext]) { $cleanKeys = $false }
            if ((Test-RegKey "Software\Classes\.$ext\OpenWithProgids") -ne $preOpenWithExists[$ext]) { $cleanKeys = $false }
        } elseif (Test-RegKey "Software\Classes\.$ext") {
            $cleanKeys = $false
        }
    }
    $cleanAgain = ($ucode2 -eq 0) -and (-not $installed3) -and (-not (Test-RegKey $UninstallKey)) -and (-not (Test-RegKey 'Software\Classes\Utsushi.Media.mp4')) -and (-not (Test-RegKey 'Software\Utsushi')) -and ($null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) -and $cleanKeys
    Verifier 'L4-2 deuxieme desinstallation : retour a l''etat propre' $cleanAgain
    Verifier 'L4-2 donnees locales toujours inchangees apres reinstallation et desinstallation' ((Snapshot-DataDir) -eq $preData)
} finally {
    # Nettoyage d'urgence : seulement les elements que l'essai a crees (preconditions verifiees au debut).
    if (Test-Path -LiteralPath (Join-Path $InstallDir 'unins000.exe')) {
        try { Start-Process -FilePath (Join-Path $InstallDir 'unins000.exe') -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -Wait | Out-Null } catch { }
    }
    foreach ($ext in $Extensions) {
        Remove-RegTree "Software\Classes\$($ProgidOf[$ext])"
        Remove-RegValueIfPresent "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext]
    }
    Remove-RegTree 'Software\Utsushi'
    Remove-RegValueIfPresent 'Software\RegisteredApplications' 'Utsushi'
    if ($fakeOtherValueCreated) { Remove-RegValueIfPresent 'Software\Classes\.mp4\OpenWithProgids' $fakeOtherValue }
    Remove-RegTree $fakeOtherKey
    foreach ($ext in $Extensions) {
        if ((-not $preOpenWithExists[$ext]) -and (Test-RegKey "Software\Classes\.$ext\OpenWithProgids") -and (Test-RegKeyEmpty "Software\Classes\.$ext\OpenWithProgids")) {
            Remove-RegTree "Software\Classes\.$ext\OpenWithProgids"
        }
        if ((-not $preExtKeyExists[$ext]) -and (Test-RegKey "Software\Classes\.$ext") -and (Test-RegKeyEmpty "Software\Classes\.$ext")) {
            Remove-RegTree "Software\Classes\.$ext"
        }
    }
    if (Test-Path -LiteralPath $InstallDir) {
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
