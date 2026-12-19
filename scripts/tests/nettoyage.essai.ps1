# Essai autonome du script de nettoyage complet (lot 4, docs/LOT-4-INSTALLEUR.md).
# Usage : pwsh -NoProfile -File scripts/tests/nettoyage.essai.ps1
# Le script reel n'est jamais lance sur les donnees du poste : LOCALAPPDATA est redirige
# vers un dossier ZZ-TEST-* temporaire. Le registre HKCU est sauvegarde puis restaure.
# Refuse de s'executer si des cles Utsushi existent deja ou si un processus Utsushi tourne.
# En local, scripts/verify.ps1 ne lance cet essai que si UTSUSHI_ESSAI_INSTALLEUR=1 ; la CI le lance toujours.

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$CleanupScript = Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1'
if (-not (Test-Path -LiteralPath $CleanupScript -PathType Leaf)) {
    throw "Script de nettoyage introuvable : $CleanupScript"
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
$OwnedDataNames = @(
    'preferences.toml', 'resume.dat', 'resume.key', 'recent.dat', 'exclusions.dat',
    'utsushi.log', 'utsushi.log.1',
    'preferences.toml.tmp', 'resume.dat.tmp', 'resume.key.tmp', 'recent.dat.tmp', 'exclusions.dat.tmp'
)
$ProcessNames = @('utsushi', 'utsushi-decode', 'utsushi-analyze-child', 'utsushi-audio')
$HKCU = [Microsoft.Win32.Registry]::CurrentUser
$Guid = [guid]::NewGuid().ToString('N')
$TmpRoot = Join-Path $env:TEMP ("ZZ-TEST-nettoyage-" + $Guid)
$FakeOtherProgid = "ZZ-TEST-Autre.$Guid.Media"
$FakeOtherKey = "Software\Classes\$FakeOtherProgid"
$FakeLocal = Join-Path $TmpRoot 'LocalNominal'
$FakeWhatIf = Join-Path $TmpRoot 'LocalWhatIf'
$FakeCleanDir = Join-Path $TmpRoot 'LocalDossierVide'
$FakeEmpty = Join-Path $TmpRoot 'LocalVierge'
$FakeNoInstall = Join-Path $TmpRoot 'LocalSansInstallation'
$FakeLocked = Join-Path $TmpRoot 'LocalVerrou'
$FakeDataLink = Join-Path $TmpRoot 'LocalLienDonnees'
$FakeProfileLink = Join-Path $TmpRoot 'LocalLienProfil'
$FakeRunning = Join-Path $TmpRoot 'LocalProcessus'
$LinkTarget = Join-Path $TmpRoot 'CibleLien'
$DummyProcDir = Join-Path $TmpRoot 'ProcessusFactice'
$RecycleTokens = New-Object System.Collections.Generic.List[string]
$PreRecyclePaths = @{}
$DataLinkCreated = $false
$ProfileLinkCreated = $false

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
        if (-not (@($k.GetValueNames()) -contains $Name)) { return $null }
        return $k.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally { $k.Close() }
}
function Test-RegValueExists([string]$SubKey, [string]$Name) {
    $k = $HKCU.OpenSubKey($SubKey)
    if ($null -eq $k) { return $false }
    try { return (@($k.GetValueNames()) -contains $Name) } finally { $k.Close() }
}
function Snapshot-RegKeyTree([string]$SubKey) {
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
        foreach ($sub in @($k.GetSubKeyNames() | Sort-Object)) {
            $lines.Add("SUB|$sub|$(Snapshot-RegKeyTree "$SubKey\$sub")")
        }
        return ($lines -join "`n")
    } finally { $k.Close() }
}
function Snapshot-UserChoice {
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($ext in $Extensions) {
        foreach ($path in @(
            "Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.$ext\UserChoice",
            "Software\Microsoft\Windows\Shell\Associations\FileAssociations\.$ext\UserChoice"
        )) {
            $lines.Add("$path|$(Snapshot-RegKeyTree $path)")
        }
    }
    return ($lines -join "`n")
}
function Test-IsReparsePoint([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return $false }
    return (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
}
function Remove-Junction([string]$Path) {
    if ((Test-Path -LiteralPath $Path) -and (Test-IsReparsePoint $Path)) {
        & cmd.exe /c rmdir "$Path" | Out-Null
    }
}
function Invoke-CleanupScript {
    param(
        [string]$LocalAppData,
        [string[]]$Arguments = @(),
        [string]$InputText = '',
        [switch]$WithoutLocalAppData
    )
    $oldLocal = $env:LOCALAPPDATA
    $oldOutputEncoding = $OutputEncoding
    $ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $argsList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $CleanupScript) + $Arguments
    $exitCode = 1
    $output = ''
    try {
        if ($WithoutLocalAppData) {
            Remove-Item Env:LOCALAPPDATA -ErrorAction SilentlyContinue
        } else {
            $env:LOCALAPPDATA = $LocalAppData
        }
        $OutputEncoding = New-Object System.Text.ASCIIEncoding
        if ([string]::IsNullOrEmpty($InputText)) {
            $output = (& $ps @argsList 2>&1 | Out-String)
        } else {
            $output = ($InputText | & $ps @argsList 2>&1 | Out-String)
        }
        $exitCode = $LASTEXITCODE
    } finally {
        $OutputEncoding = $oldOutputEncoding
        if ($null -eq $oldLocal) { Remove-Item Env:LOCALAPPDATA -ErrorAction SilentlyContinue } else { $env:LOCALAPPDATA = $oldLocal }
    }
    return [pscustomobject]@{
        ExitCode = $exitCode
        Output = $output
    }
}
function New-OwnedFiles([string]$DataDir, [string]$Token, [bool]$WithForeign) {
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
    foreach ($name in $OwnedDataNames) {
        Set-Content -LiteralPath (Join-Path $DataDir $name) -Value ("$Token|$name") -NoNewline -Encoding ASCII
    }
    if ($WithForeign) {
        Set-Content -LiteralPath (Join-Path $DataDir "ZZ-TEST-etranger-$Guid.txt") -Value 'ZZ-TEST-etranger' -NoNewline -Encoding ASCII
        New-Item -ItemType Directory -Path (Join-Path $DataDir "ZZ-TEST-sous-dossier-$Guid") -Force | Out-Null
        Set-Content -LiteralPath (Join-Path $DataDir "ZZ-TEST-sous-dossier-$Guid\interne.txt") -Value 'ZZ-TEST-interne' -NoNewline -Encoding ASCII
    }
}
function Get-RecycleBinItems {
    try {
        $shell = New-Object -ComObject Shell.Application
        $rb = $shell.Namespace(10)
        if ($null -eq $rb) { return $null }
        $items = @()
        foreach ($it in @($rb.Items())) {
            $path = $null
            try { $path = $it.Path } catch { }
            $content = ''
            if ($path -and (Test-Path -LiteralPath $path -PathType Leaf)) {
                try { $content = [System.IO.File]::ReadAllText($path) } catch { }
            }
            $items += [pscustomobject]@{ Name = $it.Name; Path = $path; Content = $content }
        }
        return ,$items
    } catch {
        return $null
    }
}
function Find-TestRecycleItems([string]$Token) {
    $all = Get-RecycleBinItems
    if ($null -eq $all) { return @() }
    return @($all | Where-Object { $_.Name -in $OwnedDataNames -and $_.Content -like ("*" + $Token + "*") })
}
function Remove-TestRecycleItems {
    foreach ($token in $RecycleTokens) {
        foreach ($it in @(Find-TestRecycleItems $token)) {
            if ($it.Path) {
                Remove-Item -LiteralPath $it.Path -Force -ErrorAction SilentlyContinue
                $iPath = $it.Path -replace '\$R', '$I'
                if (Test-Path -LiteralPath $iPath) { Remove-Item -LiteralPath $iPath -Force -ErrorAction SilentlyContinue }
            }
        }
    }
    $now = Get-RecycleBinItems
    if ($null -ne $now) {
        foreach ($it in $now) {
            if ($it.Path -and -not $PreRecyclePaths.ContainsKey($it.Path)) {
                if ($it.Name -in $OwnedDataNames -or $it.Name -eq 'Utsushi') {
                    Remove-Item -LiteralPath $it.Path -Force -ErrorAction SilentlyContinue
                    $iPath = $it.Path -replace '\$R', '$I'
                    if (Test-Path -LiteralPath $iPath) { Remove-Item -LiteralPath $iPath -Force -ErrorAction SilentlyContinue }
                }
            }
        }
    }
}
function Write-Utf16Bom([string]$Path, [string]$Text) {
    $enc = New-Object System.Text.UnicodeEncoding($false, $true)
    [System.IO.File]::WriteAllText($Path, $Text, $enc)
}

if (-not (Test-Path -LiteralPath $TmpRoot)) { New-Item -ItemType Directory -Path $TmpRoot -Force | Out-Null }
$preRecycle = Get-RecycleBinItems
if ($null -ne $preRecycle) {
    foreach ($it in $preRecycle) { if ($it.Path) { $PreRecyclePaths[$it.Path] = $true } }
}

$runningBefore = @(Get-Process -Name $ProcessNames -ErrorAction SilentlyContinue)
if ($runningBefore.Count -gt 0) { throw 'Refuse : un processus Utsushi tourne deja.' }
$preconditionOk = $true
foreach ($ext in $Extensions) {
    if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") { $preconditionOk = $false }
    if ($null -ne (Get-RegValue "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext])) { $preconditionOk = $false }
}
if (Test-RegKey 'Software\Utsushi') { $preconditionOk = $false }
if ($null -ne (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) { $preconditionOk = $false }
if (-not $preconditionOk) { throw 'Refuse : des cles ou valeurs Utsushi existent deja ; essai non execute.' }

$preUserChoice = Snapshot-UserChoice
$PreExtExists = @{}
$PreExtSnapshot = @{}
$PreExtBackup = @{}
$PreOpenWithExists = @{}
foreach ($ext in $Extensions) {
    $sub = "Software\Classes\.$ext"
    $PreExtExists[$ext] = Test-RegKey $sub
    $PreExtSnapshot[$ext] = Snapshot-RegKeyTree $sub
    $PreOpenWithExists[$ext] = Test-RegKey "$sub\OpenWithProgids"
    if ($PreExtExists[$ext]) {
        $backup = Join-Path $TmpRoot "avant-$ext.reg"
        & reg.exe export "HKCU\$sub" $backup /y | Out-Null
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $backup -PathType Leaf)) {
            throw "Sauvegarde reg export impossible pour $sub"
        }
        $PreExtBackup[$ext] = $backup
    }
}
$RestoreDeleteReg = Join-Path $TmpRoot 'restauration-suppression.reg'
$restoreLines = New-Object System.Collections.Generic.List[string]
$restoreLines.Add('Windows Registry Editor Version 5.00')
$restoreLines.Add('')
foreach ($ext in $Extensions) {
    $sub = "Software\Classes\.$ext"
    if (-not $PreExtExists[$ext]) {
        $restoreLines.Add("[-HKEY_CURRENT_USER\$sub]")
        $restoreLines.Add('')
    } elseif (-not $PreOpenWithExists[$ext]) {
        $restoreLines.Add("[-HKEY_CURRENT_USER\$sub\OpenWithProgids]")
        $restoreLines.Add('')
    } else {
        $restoreLines.Add("[HKEY_CURRENT_USER\$sub\OpenWithProgids]")
        $restoreLines.Add('"Utsushi.Media.' + $ext + '"=-')
        if ($ext -eq 'mp4') { $restoreLines.Add('"' + $FakeOtherProgid + '"=-') }
        $restoreLines.Add('')
    }
}
foreach ($ext in $Extensions) {
    $restoreLines.Add("[-HKEY_CURRENT_USER\Software\Classes\$($ProgidOf[$ext])]")
}
$restoreLines.Add("[-HKEY_CURRENT_USER\$FakeOtherKey]")
$restoreLines.Add('[-HKEY_CURRENT_USER\Software\Utsushi]')
$restoreLines.Add('[HKEY_CURRENT_USER\Software\RegisteredApplications]')
$restoreLines.Add('"Utsushi"=-')
Write-Utf16Bom $RestoreDeleteReg (($restoreLines -join "`r`n") + "`r`n")

try {
    $scriptText = Get-Content -LiteralPath $CleanupScript -Raw
    Verifier 'L4-14 script de nettoyage present et ASCII' ($scriptText -notmatch '[^\x00-\x7F]')
    Verifier 'L4-14 relecture des cibles avant confirmation et -WhatIf sans suppression' (($scriptText -match 'Read-Host') -and ($scriptText -match 'WhatIfPreference'))
    Verifier 'L4-14 Corbeille via Microsoft.VisualBasic.FileIO.FileSystem' ($scriptText -match 'Microsoft\.VisualBasic\.FileIO\.FileSystem' -and $scriptText -match 'SendToRecycleBin')
    Verifier 'L4-14 profils par DeleteAppContainerProfile sans admin' ($scriptText -match 'DeleteAppContainerProfile' -and $scriptText -notmatch 'RunAsAdministrator|HKLM|LocalMachine')
    Verifier 'L4-10/L4-14 aucun appel reseau dans le script' ($scriptText -notmatch 'Invoke-WebRequest|Invoke-RestMethod|Net\.WebClient|WebRequest|HttpClient|Start-BitsTransfer')
    $issText = Get-Content -LiteralPath (Join-Path $RepoRoot 'installer\utsushi.iss') -Raw
    Verifier 'L4-14 installeur : script livre et case decochee par defaut a la desinstallation' (($issText -match 'Nettoyer-Utsushi\.ps1') -and ($issText -match 'CheckBox\.Checked := False') -and ($issText -match 'DeleteFile\(CleanupTempScript\)'))
    $pkgText = Get-Content -LiteralPath (Join-Path $RepoRoot 'scripts\package-windows.ps1') -Raw
    $buildText = Get-Content -LiteralPath (Join-Path $RepoRoot 'scripts\build-installer.ps1') -Raw
    Verifier 'L4-14 script livre avec l''installeur et le zip portable' (($pkgText -match 'Nettoyer-Utsushi\.ps1') -and ($buildText -match 'Nettoyer-Utsushi\.ps1'))
    $cargoText = Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Raw
    if ($cargoText -match '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
        $version = $Matches[1]
    } else {
        throw 'Version introuvable dans Cargo.toml pour l''essai du zip'
    }
    $pkgOut = Join-Path $TmpRoot 'paquet'
    $tmpLicenses = Join-Path $TmpRoot 'THIRD-PARTY-LICENSES'
    Set-Content -LiteralPath $tmpLicenses -Value 'ZZ-TEST-THIRD-PARTY-LICENSES' -NoNewline
    & (Join-Path $RepoRoot 'scripts\package-windows.ps1') -Version $version -LicensesFile $tmpLicenses -OutDir $pkgOut | Out-Null
    $zipPath = Join-Path $pkgOut "utsushi-$version-windows-x64.zip"
    $zipEntryOk = $false
    if (Test-Path -LiteralPath $zipPath -PathType Leaf) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
        try {
            $entry = @($archive.Entries | Where-Object { $_.FullName -eq 'Nettoyer-Utsushi.ps1' })
            if ($entry.Count -eq 1) {
                $reader = New-Object System.IO.StreamReader($entry[0].Open())
                try { $zipText = $reader.ReadToEnd() } finally { $reader.Close() }
                $sourceText = Get-Content -LiteralPath $CleanupScript -Raw
                $zipEntryOk = ($zipText -eq $sourceText)
            }
        } finally {
            $archive.Dispose()
        }
    }
    Verifier 'L4-14 le zip portable contient Nettoyer-Utsushi.ps1 identique a la source' $zipEntryOk

    foreach ($ext in $Extensions) {
        $progid = $ProgidOf[$ext]
        $pk = $HKCU.CreateSubKey("Software\Classes\$progid")
        $pk.SetValue('', "Video $($ext.ToUpperInvariant())")
        $pk.Close()
        $cmd = $HKCU.CreateSubKey("Software\Classes\$progid\shell\open\command")
        $cmd.SetValue('', '"C:\ZZ-TEST\utsushi.exe" -- "%1"')
        $cmd.Close()
        $ow = $HKCU.CreateSubKey("Software\Classes\.$ext\OpenWithProgids")
        $ow.SetValue($progid, '')
        if ($ext -eq 'mp4') { $ow.SetValue($FakeOtherProgid, '') }
        $ow.Close()
    }
    $cap = $HKCU.CreateSubKey('Software\Utsushi\Capabilities')
    $cap.SetValue('ApplicationName', 'Utsushi')
    $cap.SetValue('ApplicationDescription', 'ZZ-TEST')
    $cap.Close()
    $capFile = $HKCU.CreateSubKey('Software\Utsushi\Capabilities\FileAssociations')
    foreach ($ext in $Extensions) { $capFile.SetValue(".$ext", $ProgidOf[$ext]) }
    $capFile.Close()
    $regApp = $HKCU.CreateSubKey('Software\RegisteredApplications')
    $regApp.SetValue('Utsushi', 'Software\Utsushi\Capabilities')
    $regApp.Close()
    $neighbor = $HKCU.CreateSubKey($FakeOtherKey)
    $neighbor.SetValue('', 'ZZ-TEST')
    $neighbor.Close()

    $NominalData = Join-Path $FakeLocal 'Utsushi'
    $TokenNominal = "ZZ-TEST-" + $Guid + "-nominal"
    New-OwnedFiles $NominalData $TokenNominal $true
    [void]$RecycleTokens.Add($TokenNominal)

    $whatIfData = Join-Path $FakeWhatIf 'Utsushi'
    New-OwnedFiles $whatIfData ("ZZ-TEST-" + $Guid + "-whatif") $false
    foreach ($profile in @('utsushi.analyze', 'utsushi.decode', 'utsushi.audio')) {
        New-Item -ItemType Directory -Path (Join-Path $FakeWhatIf "Packages\$profile") -Force | Out-Null
        Set-Content -LiteralPath (Join-Path $FakeWhatIf "Packages\$profile\ZZ-TEST-marqueur.txt") -Value 'ZZ-TEST' -NoNewline
    }

    $whatIf = Invoke-CleanupScript -LocalAppData $FakeWhatIf -Arguments @('-WhatIf') -InputText ''
    $whatIfOutput = $whatIf.Output
    $listOk = ($whatIf.ExitCode -eq 0) -and ($whatIfOutput -match 'Simulation \(-WhatIf\)')
    foreach ($name in $OwnedDataNames) { if ($whatIfOutput -notmatch [regex]::Escape($name)) { $listOk = $false } }
    foreach ($ext in $Extensions) {
        if ($whatIfOutput -notmatch [regex]::Escape($ProgidOf[$ext])) { $listOk = $false }
        if ($whatIfOutput -notmatch [regex]::Escape("$($ProgidOf[$ext]) (valeur)")) { $listOk = $false }
    }
    if ($whatIfOutput -notmatch 'RegisteredApplications') { $listOk = $false }
    if ($whatIfOutput -notmatch 'Capabilities') { $listOk = $false }
    if ($whatIfOutput -notmatch 'utsushi\.analyze' -or $whatIfOutput -notmatch 'utsushi\.decode' -or $whatIfOutput -notmatch 'utsushi\.audio') { $listOk = $false }
    Verifier 'L4-14/L4-18 -WhatIf : liste complete des cibles, profils compris' $listOk
    $whatIfUnchanged = $true
    foreach ($name in $OwnedDataNames) { if (-not (Test-Path -LiteralPath (Join-Path $whatIfData $name))) { $whatIfUnchanged = $false } }
    $profileDirsStill = $true
    foreach ($profile in @('utsushi.analyze', 'utsushi.decode', 'utsushi.audio')) {
        if (-not (Test-Path -LiteralPath (Join-Path $FakeWhatIf "Packages\$profile\ZZ-TEST-marqueur.txt"))) { $profileDirsStill = $false }
    }
    $regStill = $true
    foreach ($ext in $Extensions) {
        if (-not (Test-RegKey "Software\Classes\$($ProgidOf[$ext])")) { $regStill = $false }
        if ($null -eq (Get-RegValue "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext])) { $regStill = $false }
    }
    if (-not (Test-RegKey 'Software\Utsushi') -or $null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) { $regStill = $false }
    Verifier 'L4-19 -WhatIf ne retire ni fichier ni profil ni cle' ($whatIf.ExitCode -eq 0 -and $whatIfUnchanged -and $profileDirsStill -and $regStill)

    $refusN = Invoke-CleanupScript -LocalAppData $FakeLocal -InputText "n`r`n"
    $stateOk = ($refusN.ExitCode -ne 0) -and ($refusN.Output -match 'annule')
    foreach ($name in $OwnedDataNames) { if (-not (Test-Path -LiteralPath (Join-Path $NominalData $name))) { $stateOk = $false } }
    if (-not (Test-RegKey 'Software\Classes\Utsushi.Media.mp4') -or $null -eq (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) { $stateOk = $false }
    Verifier 'L4-15 reponse n : aucun fichier ni cle retire, code non nul' $stateOk
    $refusVide = Invoke-CleanupScript -LocalAppData $FakeLocal -InputText "`r`n"
    Verifier 'L4-15 reponse vide : refus, code non nul, etat inchange' (($refusVide.ExitCode -ne 0) -and (Test-Path -LiteralPath (Join-Path $NominalData 'preferences.toml')) -and (Test-RegKey 'Software\Classes\Utsushi.Media.mp4'))

    $nominal = Invoke-CleanupScript -LocalAppData $FakeLocal -InputText "o`r`n"
    if ($nominal.ExitCode -ne 0) { Write-Host '--- sortie nettoyage nominal ---'; Write-Host $nominal.Output }
    Verifier 'L4-14 reponse o : code 0 et message de fin' (($nominal.ExitCode -eq 0) -and ($nominal.Output -match 'Nettoyage termine'))
    $filesRemoved = $true
    foreach ($name in $OwnedDataNames) {
        if (Test-Path -LiteralPath (Join-Path $NominalData $name)) { $filesRemoved = $false }
    }
    $foreignKept = (Test-Path -LiteralPath (Join-Path $NominalData "ZZ-TEST-etranger-$Guid.txt")) -and (Test-Path -LiteralPath (Join-Path $NominalData "ZZ-TEST-sous-dossier-$Guid\interne.txt"))
    Verifier 'L4-14/L4-18 fichiers possedes retires, fichiers etrangers conserves' ($filesRemoved -and $foreignKept -and (Test-Path -LiteralPath $NominalData))
    $regCleaned = $true
    foreach ($ext in $Extensions) {
        if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") { $regCleaned = $false }
        if ($null -ne (Get-RegValue "Software\Classes\.$ext\OpenWithProgids" $ProgidOf[$ext])) { $regCleaned = $false }
    }
    if (Test-RegKey 'Software\Utsushi') { $regCleaned = $false }
    if ($null -ne (Get-RegValue 'Software\RegisteredApplications' 'Utsushi')) { $regCleaned = $false }
    Verifier 'L4-14/L4-19 cles ProgIDs, OpenWith, RegisteredApplications, Capabilities et Software\Utsushi retires' $regCleaned
    Verifier 'L4-19 valeur de l''autre lecteur dans OpenWithProgids conservee' ((Get-RegValue 'Software\Classes\.mp4\OpenWithProgids' $FakeOtherProgid) -eq '')
    Verifier 'L4-19 cle voisine d''une autre application conservee' ((Get-RegValue $FakeOtherKey '') -eq 'ZZ-TEST')
    Verifier 'L4-19 UserChoice inchange' ((Snapshot-UserChoice) -eq $preUserChoice)

    $rbItems = Find-TestRecycleItems $TokenNominal
    if ($null -eq (Get-RecycleBinItems)) {
        Verifier 'L4-19 Corbeille indisponible : verification de la Corbeille ignoree' $true
    } else {
        $foundNames = @($rbItems | ForEach-Object { $_.Name } | Sort-Object -Unique)
        $expectedNames = @($OwnedDataNames | Sort-Object -Unique)
        Verifier 'L4-19 les 12 fichiers de donnees se retrouvent dans la Corbeille' ((@($expectedNames | Where-Object { $foundNames -notcontains $_ }).Count -eq 0))
    }

    $cleanDir = Join-Path $FakeCleanDir 'Utsushi'
    $TokenDossier = "ZZ-TEST-" + $Guid + "-dossier"
    New-OwnedFiles $cleanDir $TokenDossier $false
    [void]$RecycleTokens.Add($TokenDossier)
    $cleanDirRes = Invoke-CleanupScript -LocalAppData $FakeCleanDir -InputText "o`r`n"
    if ($cleanDirRes.ExitCode -ne 0) { Write-Host '--- sortie nettoyage dossier vide ---'; Write-Host $cleanDirRes.Output }
    Verifier 'L4-14 dossier de donnees vide retire apres retrait des fichiers' (($cleanDirRes.ExitCode -eq 0) -and -not (Test-Path -LiteralPath $cleanDir))

    New-Item -ItemType Directory -Path $FakeEmpty -Force | Out-Null
    $emptyRes = Invoke-CleanupScript -LocalAppData $FakeEmpty -InputText ''
    if ($emptyRes.ExitCode -ne 0) { Write-Host '--- sortie profil vierge ---'; Write-Host $emptyRes.Output }
    Verifier 'L4-16 profil vierge : message rien a nettoyer, code 0' (($emptyRes.ExitCode -eq 0) -and ($emptyRes.Output -match 'Rien a nettoyer') -and ($emptyRes.Output -match 'absent'))

    New-Item -ItemType Directory -Path $FakeNoInstall -Force | Out-Null
    $left = $HKCU.CreateSubKey('Software\Classes\Utsushi.Media.mov')
    $left.SetValue('', 'Video MOV')
    $left.Close()
    $noInstallRes = Invoke-CleanupScript -LocalAppData $FakeNoInstall -InputText "o`r`n"
    Verifier 'L4-16 dossier absent : signale, nettoie la cle restante, code 0' (($noInstallRes.ExitCode -eq 0) -and ($noInstallRes.Output -match 'absent') -and -not (Test-RegKey 'Software\Classes\Utsushi.Media.mov') -and ((Snapshot-UserChoice) -eq $preUserChoice))

    $lockedData = Join-Path $FakeLocked 'Utsushi'
    New-Item -ItemType Directory -Path $lockedData -Force | Out-Null
    $lockedFile = Join-Path $lockedData 'preferences.toml'
    Set-Content -LiteralPath $lockedFile -Value ("ZZ-TEST-" + $Guid + "-verrou") -NoNewline
    $fs = [System.IO.File]::Open($lockedFile, 'Open', 'Read', 'None')
    try {
        $lockedRes = Invoke-CleanupScript -LocalAppData $FakeLocked -InputText "o`r`n"
        Verifier 'L4-17 fichier verrouille : code non nul, chemin signale, cible laissee' (($lockedRes.ExitCode -ne 0) -and ($lockedRes.Output -match 'ECHEC') -and ($lockedRes.Output -match 'preferences\.toml') -and (Test-Path -LiteralPath $lockedFile))
    } finally {
        $fs.Close()
    }

    New-Item -ItemType Directory -Path $LinkTarget -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $LinkTarget 'ZZ-TEST-cible.txt') -Value 'ZZ-TEST-cible' -NoNewline
    $targetBefore = (Get-FileHash -LiteralPath (Join-Path $LinkTarget 'ZZ-TEST-cible.txt') -Algorithm SHA256).Hash
    New-Item -ItemType Directory -Path $FakeDataLink -Force | Out-Null
    & cmd.exe /c mklink /J "$FakeDataLink\Utsushi" "$LinkTarget" | Out-Null
    $DataLinkCreated = (Test-Path -LiteralPath "$FakeDataLink\Utsushi") -and (Test-IsReparsePoint "$FakeDataLink\Utsushi")
    $fixtureKey = $HKCU.CreateSubKey('Software\Classes\Utsushi.Media.avi')
    $fixtureKey.SetValue('', 'Video AVI')
    $fixtureKey.Close()
    $linkRes = Invoke-CleanupScript -LocalAppData $FakeDataLink -InputText "o`r`n"
    $linkOk = ($DataLinkCreated -and ($linkRes.ExitCode -ne 0) -and ($linkRes.Output -match 'point d.analyse|jonction|lien') -and (Test-Path -LiteralPath (Join-Path $LinkTarget 'ZZ-TEST-cible.txt')) -and ((Get-FileHash -LiteralPath (Join-Path $LinkTarget 'ZZ-TEST-cible.txt') -Algorithm SHA256).Hash -eq $targetBefore) -and (Test-RegKey 'Software\Classes\Utsushi.Media.avi'))
    Verifier 'L4-18 jonction de donnees refusee avant suppression, cible et registre intacts' $linkOk
    Remove-Junction "$FakeDataLink\Utsushi"

    New-Item -ItemType Directory -Path (Join-Path $FakeProfileLink 'Packages') -Force | Out-Null
    $profileData = Join-Path $FakeProfileLink 'Utsushi'
    New-OwnedFiles $profileData ("ZZ-TEST-" + $Guid + "-profil") $false
    & cmd.exe /c mklink /J "$FakeProfileLink\Packages\utsushi.analyze" "$LinkTarget" | Out-Null
    $ProfileLinkCreated = (Test-Path -LiteralPath "$FakeProfileLink\Packages\utsushi.analyze") -and (Test-IsReparsePoint "$FakeProfileLink\Packages\utsushi.analyze")
    $profileLinkRes = Invoke-CleanupScript -LocalAppData $FakeProfileLink -InputText "o`r`n"
    $profileLinkOk = ($ProfileLinkCreated -and ($profileLinkRes.ExitCode -ne 0) -and ($profileLinkRes.Output -match 'point d.analyse|jonction|lien') -and (Test-Path -LiteralPath (Join-Path $LinkTarget 'ZZ-TEST-cible.txt')) -and (Test-Path -LiteralPath (Join-Path $profileData 'preferences.toml')))
    Verifier 'L4-18 jonction de profil refusee avant suppression, donnees et cible intactes' $profileLinkOk
    Remove-Junction "$FakeProfileLink\Packages\utsushi.analyze"

    New-OwnedFiles (Join-Path $FakeRunning 'Utsushi') ("ZZ-TEST-" + $Guid + "-processus") $false
    New-Item -ItemType Directory -Path $DummyProcDir -Force | Out-Null
    $DummyProc = Join-Path $DummyProcDir 'utsushi-audio.exe'
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\timeout.exe') -Destination $DummyProc
    $proc = Start-Process -FilePath $DummyProc -ArgumentList @('/T', '30', '/NOBREAK') -WindowStyle Hidden -PassThru
    Start-Sleep -Milliseconds 500
    try {
        $procRes = Invoke-CleanupScript -LocalAppData $FakeRunning -InputText "o`r`n"
        Verifier 'L4-17 processus Utsushi ouvert : refus avant suppression, aucun processus tue' (($procRes.ExitCode -ne 0) -and ($procRes.Output -match 'encore ouvert') -and (Test-Path -LiteralPath (Join-Path $FakeRunning 'Utsushi\preferences.toml')) -and -not $proc.HasExited)
    } finally {
        foreach ($p in @(Get-Process -Name 'utsushi-audio' -ErrorAction SilentlyContinue)) {
            try { Stop-Process -Id $p.Id -Force } catch { }
        }
    }

    $noEnv = Invoke-CleanupScript -LocalAppData '' -InputText '' -WithoutLocalAppData
    $relEnv = Invoke-CleanupScript -LocalAppData '.' -InputText ''
    Verifier 'L4-18 LOCALAPPDATA absent ou relatif : refus, code non nul' (($noEnv.ExitCode -ne 0) -and ($noEnv.Output -match 'Refus') -and ($relEnv.ExitCode -ne 0) -and ($relEnv.Output -match 'Refus'))
} finally {
    try { & reg.exe import $RestoreDeleteReg | Out-Null } catch { }
    $restoreOk = $true
    foreach ($ext in $Extensions) {
        $sub = "Software\Classes\.$ext"
        if ($PreExtExists[$ext]) {
            if ((Snapshot-RegKeyTree $sub) -ne $PreExtSnapshot[$ext]) {
                if ($PreExtBackup.ContainsKey($ext) -and (Test-Path -LiteralPath $PreExtBackup[$ext])) {
                    & reg.exe import $PreExtBackup[$ext] | Out-Null
                }
                if ((Snapshot-RegKeyTree $sub) -ne $PreExtSnapshot[$ext]) { $restoreOk = $false }
            }
        } elseif (Test-RegKey $sub) { $restoreOk = $false }
    }
    if ((Test-RegValueExists 'Software\RegisteredApplications' 'Utsushi') -or (Test-RegKey 'Software\Utsushi') -or (Test-RegKey $FakeOtherKey)) { $restoreOk = $false }
    foreach ($ext in $Extensions) {
        if (Test-RegKey "Software\Classes\$($ProgidOf[$ext])") { $restoreOk = $false }
    }
    if (-not $restoreOk) {
        Write-Host "ECHEC restauration du registre : voir $RestoreDeleteReg"
        $script:echecs++
    } else {
        Write-Host 'ok   restauration du registre (instantane)'
    }
    try { Remove-TestRecycleItems } catch { }
    if ($DataLinkCreated) { Remove-Junction "$FakeDataLink\Utsushi" }
    if ($ProfileLinkCreated) { Remove-Junction "$FakeProfileLink\Packages\utsushi.analyze" }
    foreach ($p in @(Get-Process -Name 'utsushi-audio' -ErrorAction SilentlyContinue)) {
        try { Stop-Process -Id $p.Id -Force } catch { }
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
