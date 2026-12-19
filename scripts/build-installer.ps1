# Compilation de l'installeur Windows Inno Setup (lot 4, docs/LOT-4-INSTALLEUR.md).
# Installation par utilisateur sans droits administrateur ; sortie :
# - <OutDir>/utsushi-<Version>-windows-x64-setup.exe
# Echoue si un fichier source manque ou si ISCC.exe (Inno Setup 6 ou 7) est introuvable.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [string]$ReleaseDir = '',
    [string]$LicenseFile = '',
    [string]$LicensesFile = '',
    [string]$ReadmeFile = '',
    [string]$OutDir = '',
    [string]$IssPath = '',
    [string]$CleanupScript = '',
    [string]$IconFile = ''
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
if ($Version -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?\z') {
    throw "Installeur : version invalide : $Version (attendu X.Y.Z ou X.Y.Z-rc.N, minuscules)"
}

if ([string]::IsNullOrWhiteSpace($ReleaseDir)) {
    $ReleaseDir = Join-Path $RepoRoot 'target\release'
}
if ([string]::IsNullOrWhiteSpace($LicenseFile)) {
    $LicenseFile = Join-Path $RepoRoot 'LICENSE'
}
if ([string]::IsNullOrWhiteSpace($LicensesFile)) {
    $LicensesFile = Join-Path $RepoRoot 'THIRD-PARTY-LICENSES'
}
if ([string]::IsNullOrWhiteSpace($ReadmeFile)) {
    $ReadmeFile = Join-Path $RepoRoot 'docs\PREVERSION-WINDOWS.md'
}
if ([string]::IsNullOrWhiteSpace($CleanupScript)) {
    $CleanupScript = Join-Path $RepoRoot 'scripts\Nettoyer-Utsushi.ps1'
}
if ([string]::IsNullOrWhiteSpace($IconFile)) {
    $IconFile = Join-Path $RepoRoot 'assets\icone\utsushi.ico'
}
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot 'dist'
}
if ([string]::IsNullOrWhiteSpace($IssPath)) {
    $IssPath = Join-Path $RepoRoot 'installer\utsushi.iss'
}

$DeliverableExes = @(
    'utsushi.exe',
    'utsushi-decode.exe',
    'utsushi-analyze-child.exe',
    'utsushi-audio.exe'
)

foreach ($exe in $DeliverableExes) {
    $exePath = Join-Path $ReleaseDir $exe
    if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
        throw "Installeur : executable livrable manquant : $exePath"
    }
}
foreach ($req in @($LicenseFile, $LicensesFile, $ReadmeFile, $CleanupScript, $IconFile)) {
    if (-not (Test-Path -LiteralPath $req -PathType Leaf)) {
        throw "Installeur : fichier requis manquant : $req"
    }
}

function Find-ISCC {
    $cmd = Get-Command iscc.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $localAppData = [Environment]::GetEnvironmentVariable('LOCALAPPDATA')
    $programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $programFiles = [Environment]::GetEnvironmentVariable('ProgramFiles')
    foreach ($ver in @('6', '7')) {
        foreach ($candidate in @(
            $(if ($programFilesX86) { Join-Path $programFilesX86 "Inno Setup $ver\ISCC.exe" }),
            $(if ($programFiles) { Join-Path $programFiles "Inno Setup $ver\ISCC.exe" }),
            $(if ($localAppData) { Join-Path $localAppData "Programs\Inno Setup $ver\ISCC.exe" })
        )) {
            if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) { return $candidate }
        }
    }
    return $null
}

$iscc = Find-ISCC
if (-not $iscc) {
    throw 'Installeur : ISCC.exe introuvable (Inno Setup 6 ou 7). Installer par exemple Inno Setup 6 en portee utilisateur.'
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$OutputName = "utsushi-$Version-windows-x64-setup.exe"
$OutputPath = Join-Path $OutDir $OutputName
if (Test-Path -LiteralPath $OutputPath) {
    Remove-Item -LiteralPath $OutputPath -Force
}

$scriptPath = $IssPath
if (-not (Test-Path -LiteralPath $scriptPath -PathType Leaf)) {
    throw "Installeur : script introuvable : $scriptPath"
}
$envValues = @{
    'UTSUSHI_VERSION' = $Version
    'UTSUSHI_RELEASE_DIR' = $ReleaseDir
    'UTSUSHI_OUT_DIR' = $OutDir
    'UTSUSHI_LICENSE_FILE' = $LicenseFile
    'UTSUSHI_README_FILE' = $ReadmeFile
    'UTSUSHI_LICENSES_FILE' = $LicensesFile
    'UTSUSHI_CLEANUP_SCRIPT' = $CleanupScript
    'UTSUSHI_ICON_FILE' = $IconFile
}
$previous = @{}
foreach ($name in $envValues.Keys) {
    $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
try {
    foreach ($name in $envValues.Keys) {
        [Environment]::SetEnvironmentVariable($name, $envValues[$name], 'Process')
    }
    & $iscc $scriptPath
    if ($LASTEXITCODE -ne 0) {
        throw "Installeur : echec de ISCC (code $LASTEXITCODE)"
    }
} finally {
    foreach ($name in $previous.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
    }
}

if (-not (Test-Path -LiteralPath $OutputPath -PathType Leaf)) {
    throw "Installeur : sortie attendue introuvable : $OutputPath"
}
Write-Host "Installeur compile : $OutputPath"
