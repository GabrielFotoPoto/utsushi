# Assemblage et verification du paquet zip portable Windows (lot pre-version Windows, P4 et P7).
# Produit :
# - <OutDir>/utsushi-<Version>-windows-x64.zip
# - <OutDir>/SHA256SUMS (empreintes SHA-256 du zip, de l'installateur et des quatre executables)
# L'installateur est exige sauf avec -PortableOnly (zip portable seul, essai).
#
# Echoue si un fichier attendu manque, si un fichier en trop ou un .pdb est present,
# si un binaire non livrable existe dans le dossier release ou si une chaine interdite
# (chemin de machine de build) apparait dans un executable.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [string]$ReleaseDir = '',
    [string]$LicensesFile = '',
    [string]$ReadmeFile = '',
    [string]$CleanupScript = '',
    [string]$InstallerFile = '',
    [switch]$PortableOnly,
    [string]$OutDir = '',
    [string[]]$ForbiddenSubstrings = @()
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
if ($Version -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?\z') {
    throw "L4-20 : version invalide : $Version (attendu X.Y.Z ou X.Y.Z-rc.N, minuscules)"
}

function Get-NormalizedDirectoryPath([string]$Path) {
    $full = [System.IO.Path]::GetFullPath($Path)
    $trimmed = $full.TrimEnd([char[]]@('\', '/'))
    if ($trimmed -match '^[A-Za-z]:$') { return $trimmed + '\' }
    return $trimmed
}

function Assert-NoReparseDirectoryChain([string]$DirectoryPath, [string]$Label) {
    if ([string]::IsNullOrWhiteSpace($DirectoryPath)) { return }
    $current = $DirectoryPath
    while ($true) {
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -LiteralPath $current -Force
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "L4-20 : $Label passe par un point d'analyse ou un lien : $current"
            }
            if (-not $item.PSIsContainer) {
                throw "L4-20 : $Label n'est pas un dossier : $current"
            }
        }
        $parent = [System.IO.Path]::GetDirectoryName($current)
        if ([string]::IsNullOrWhiteSpace($parent) -or $parent -eq $current) { break }
        $current = Get-NormalizedDirectoryPath $parent
    }
}

if ([string]::IsNullOrWhiteSpace($ReleaseDir)) {
    $ReleaseDir = Join-Path $RepoRoot 'target\release'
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
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot 'dist'
}

$DeliverableExes = @(
    'utsushi.exe',
    'utsushi-decode.exe',
    'utsushi-analyze-child.exe',
    'utsushi-audio.exe'
)

# Memes binaires dev/test interdits en release que .github/workflows/ci.yml (utsushi-fuzz.exe est
# membre du workspace mais n'est jamais inclus dans le zip : controle strict par $ExpectedFiles).
$ForbiddenBins = @(
    'utsushi-analyze.exe',
    'mov-demux-test-child.exe'
)

foreach ($bin in $ForbiddenBins) {
    $candidate = Join-Path $ReleaseDir $bin
    if (Test-Path -LiteralPath $candidate) {
        throw "P4 : binaire non livrable present dans $ReleaseDir : $bin"
    }
}

foreach ($exe in $DeliverableExes) {
    $exePath = Join-Path $ReleaseDir $exe
    if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
        throw "P4 : executable livrable manquant : $exePath"
    }
}

$LicensePath = Join-Path $RepoRoot 'LICENSE'
foreach ($req in @($LicensePath, $ReadmeFile, $LicensesFile, $CleanupScript)) {
    if (-not (Test-Path -LiteralPath $req -PathType Leaf)) {
        throw "P4 : fichier requis manquant : $req"
    }
}

$InstallerName = "utsushi-$Version-windows-x64-setup.exe"
$InstallerPath = ''
$resolvedOutDir = Get-NormalizedDirectoryPath $OutDir
Assert-NoReparseDirectoryChain $resolvedOutDir 'le dossier de sortie'
if ($PortableOnly -and -not [string]::IsNullOrWhiteSpace($InstallerFile)) {
    throw 'L4-20 : -PortableOnly est incompatible avec -InstallerFile.'
}
if (-not $PortableOnly) {
    if ([string]::IsNullOrWhiteSpace($InstallerFile)) {
        throw 'L4-20 : -InstallerFile est obligatoire (ou passer -PortableOnly pour le zip portable seul).'
    }
    $InstallerPath = $InstallerFile
    if (-not (Test-Path -LiteralPath $InstallerPath -PathType Leaf)) {
        throw "L4-20 : installateur introuvable : $InstallerPath"
    }
    $installerItem = Get-Item -LiteralPath $InstallerPath -Force
    if (($installerItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "L4-20 : installateur est un point d'analyse ou un lien : $InstallerPath"
    }
    if ([System.IO.Path]::GetFileName($InstallerPath) -cne $InstallerName) {
        throw "L4-20 : nom d'installateur inattendu : $([System.IO.Path]::GetFileName($InstallerPath)) (attendu $InstallerName)"
    }
    if ($installerItem.Name -cne $InstallerName) {
        throw "L4-20 : casse du nom d'installateur inattendue : $($installerItem.Name) (attendu $InstallerName)"
    }
    if ($installerItem.Length -le 0) {
        throw "L4-20 : installateur vide : $InstallerPath"
    }
    $resolvedInstaller = [System.IO.Path]::GetFullPath($InstallerPath)
    $installerParent = [System.IO.Path]::GetDirectoryName($resolvedInstaller)
    Assert-NoReparseDirectoryChain $installerParent 'le parent de l''installateur'
    if ($installerParent -cne $resolvedOutDir) {
        throw "L4-20 : installateur hors du dossier de sortie : $InstallerPath (attendu dans $resolvedOutDir)"
    }
}

# P4 : verifier qu'aucun chemin de la machine de build ne fuite dans les quatre executables.
if ($ForbiddenSubstrings.Count -gt 0) {
    foreach ($exe in $DeliverableExes) {
        $exePath = Join-Path $ReleaseDir $exe
        $bytes = [System.IO.File]::ReadAllBytes($exePath)
        $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
        foreach ($needle in $ForbiddenSubstrings) {
            if ([string]::IsNullOrWhiteSpace($needle)) { continue }
            if ($ascii.IndexOf($needle, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw "P4 : chaine de machine de build detectee dans $exe"
            }
        }
    }
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$ZipName = "utsushi-$Version-windows-x64.zip"
$ZipPath = Join-Path $OutDir $ZipName
$SumsPath = Join-Path $OutDir 'SHA256SUMS'

$StagingDir = Join-Path ([System.IO.Path]::GetTempPath()) ("utsushi-pkg-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $StagingDir -Force | Out-Null

try {
    foreach ($exe in $DeliverableExes) {
        Copy-Item -LiteralPath (Join-Path $ReleaseDir $exe) -Destination (Join-Path $StagingDir $exe)
    }
    Copy-Item -LiteralPath $LicensePath -Destination (Join-Path $StagingDir 'LICENSE')
    Copy-Item -LiteralPath $ReadmeFile -Destination (Join-Path $StagingDir 'README-PREVERSION.md')
    Copy-Item -LiteralPath $LicensesFile -Destination (Join-Path $StagingDir 'THIRD-PARTY-LICENSES')
    Copy-Item -LiteralPath $CleanupScript -Destination (Join-Path $StagingDir 'Nettoyer-Utsushi.ps1')

    $ExpectedFiles = @(
        'LICENSE',
        'Nettoyer-Utsushi.ps1',
        'README-PREVERSION.md',
        'THIRD-PARTY-LICENSES',
        'utsushi-analyze-child.exe',
        'utsushi-audio.exe',
        'utsushi-decode.exe',
        'utsushi.exe'
    ) | Sort-Object

    $ActualStaging = @(Get-ChildItem -LiteralPath $StagingDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
    if (($ActualStaging -join '|') -ne ($ExpectedFiles -join '|')) {
        throw "P4 : contenu du dossier d'assemblage inattendu : $($ActualStaging -join ', ')"
    }

    if (Test-Path -LiteralPath $ZipPath) {
        Remove-Item -LiteralPath $ZipPath -Force
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::CreateFromDirectory(
        $StagingDir,
        $ZipPath,
        [System.IO.Compression.CompressionLevel]::Optimal,
        $false
    )

    # P4 : relire le zip produit et verifier la liste exacte des entrees (zero .pdb, zero fichier en trop).
    $zip = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        $ZipEntries = @($zip.Entries | Select-Object -ExpandProperty FullName | Sort-Object)
    } finally {
        $zip.Dispose()
    }
    if (($ZipEntries -join '|') -ne ($ExpectedFiles -join '|')) {
        throw "P4 : entrees du zip inattendues : $($ZipEntries -join ', ')"
    }

    # P7 : generer SHA256SUMS (zip + installateur eventuel + quatre executables) et verifier chaque empreinte.
    $SumLines = New-Object System.Collections.Generic.List[string]
    $ZipHash = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $SumLines.Add("$ZipHash  $ZipName")
    if ($InstallerPath -ne '') {
        $InstallerHash = (Get-FileHash -LiteralPath $InstallerPath -Algorithm SHA256).Hash.ToLowerInvariant()
        $SumLines.Add("$InstallerHash  $InstallerName")
    }
    foreach ($exe in $DeliverableExes) {
        $exeHash = (Get-FileHash -LiteralPath (Join-Path $StagingDir $exe) -Algorithm SHA256).Hash.ToLowerInvariant()
        $SumLines.Add("$exeHash  $exe")
    }

    $Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($SumsPath, (($SumLines -join "`n") + "`n"), $Utf8NoBom)

    # Relecture et controle des empreintes ecrites dans SHA256SUMS (P7).
    $ReadLines = [System.IO.File]::ReadAllLines($SumsPath)
    $ExpectedSumLines = $DeliverableExes.Count + 1 + $(if ($InstallerPath -ne '') { 1 } else { 0 })
    if ($ReadLines.Count -ne $ExpectedSumLines) {
        throw "P7 : nombre de lignes inattendu dans SHA256SUMS ($($ReadLines.Count))"
    }
    foreach ($line in $ReadLines) {
        if ($line -notmatch '^([0-9a-f]{64})  (.+)$') {
            throw "P7 : format de ligne invalide dans SHA256SUMS : $line"
        }
        $expectedHash = $Matches[1]
        $fileName = $Matches[2]
        $targetFile = if ($fileName -eq $ZipName) { $ZipPath } elseif ($InstallerPath -ne '' -and $fileName -eq $InstallerName) { $InstallerPath } else { Join-Path $StagingDir $fileName }
        $recomputed = (Get-FileHash -LiteralPath $targetFile -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($recomputed -ne $expectedHash) {
            throw "P7 : empreinte incoherente pour $fileName"
        }
    }

    Write-Host "Paquet verifie : $ZipPath"
    Write-Host "Empreintes verifiees : $SumsPath"
} finally {
    if (Test-Path -LiteralPath $StagingDir) {
        Remove-Item -LiteralPath $StagingDir -Recurse -Force
    }
}
