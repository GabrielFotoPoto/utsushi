# Verification locale de l'espace de travail : memes controles que la CI (.github/workflows/ci.yml).
# S'arrete au premier echec. Les tests GPU (marques ignores : le runner n'a pas de GPU) tournent ici, sur le GPU de la machine, y compris la recette du lot 1 (sous-lot 1.10 : lecture de 10 s, sockets des trois processus, consommation C30).
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

function Invoke-Step([string]$Name, [scriptblock]$Command) {
    Write-Host "==> $Name"
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "Echec : $Name (code $LASTEXITCODE)" }
}

Invoke-Step 'fragments CHANGELOG' { & (Join-Path $PSScriptRoot 'tests\assembler-changelog.essai.ps1') }
Invoke-Step 'cargo fmt'    { cargo fmt --all --check }
Invoke-Step 'cargo clippy' { cargo clippy --workspace --all-targets --locked -- -D warnings }
Invoke-Step 'cargo clippy (utsushi-app test-hooks)' { cargo clippy -p utsushi-app --all-targets --features test-hooks --locked -- -D warnings }
Invoke-Step 'cargo test'   { cargo test --workspace --locked }
Invoke-Step 'cargo test (utsushi-app test-hooks)' { cargo test -p utsushi-app --features test-hooks --test son_s3 --test moteur_son --locked }
Invoke-Step 'tests GPU'    { cargo test -p utsushi-render --locked -- --ignored }
# Tests qui exigent un GPU (decodage, sous-lot 1.4) : marques `#[ignore]` parce que le runner de la CI n'en a pas.
Invoke-Step 'tests GPU (locaux)' { cargo test -p utsushi-media --locked -- --ignored }
# Moteur de lecture (sous-lot 1.7) : vrais fils et vrai GPU ; les fils sont des binaires d'autres crates, construits avant.
Invoke-Step 'construction des fils' { cargo build --workspace --locked }
Invoke-Step 'reparation confinement (vrai fils AppContainer)' { cargo test -p utsushi-process --locked --test acl_repair p1_v2_vrai_binaire_analyze_child -- --ignored }
Invoke-Step 'tests du moteur (GPU, fils)' { cargo test -p utsushi-app --locked --test moteur -- --ignored --test-threads=2 }
Invoke-Step 'tests du moteur avec son (GPU, fils)' { cargo test -p utsushi-app --features test-hooks --locked --test moteur_son -- --ignored --test-threads=1 }
Invoke-Step 'perte du GPU (GPU, fils)' { cargo test -p utsushi-app --features test-hooks --locked --test perte_gpu -- --ignored --test-threads=1 }
Invoke-Step 'recette F.6b.4 AVI MPEG-4 Part 2 (GPU, fils)' { cargo test -p utsushi-app --locked --test recette_f6b4_avi_mpeg4 -- --ignored --test-threads=1 }
# Donnees locales de bout en bout (sous-lot 1.9) : le vrai utsushi.exe avec %LOCALAPPDATA% redirige, puis le dialogue d'ouverture et le dossier Recent de Windows (C26 : sort en le disant si le suivi des documents recents est coupe).
Invoke-Step 'donnees de bout en bout (GPU, fils)' { cargo test -p utsushi-app --locked --test donnees -- --ignored --test-threads=1 }
Invoke-Step 'fenetre de bout en bout (GPU, fils, fenetres reelles)' { cargo test -p utsushi-app --locked --test fenetre -- --ignored --test-threads=1 }
Invoke-Step 'dialogue et Documents recents' { cargo test -p utsushi-app --locked --test dialogue_recent -- --ignored --nocapture }
# Superposition des retours a l'ecran (sous-lot 2.8) : vraies fenetres, une quinzaine de secondes a l'ecran ; le premier test n'utilise aucun GPU, le second lance le vrai utsushi.exe (touche postee sur sa fenetre seule).
Invoke-Step 'superposition (vraies fenetres)' { cargo test -p utsushi-app --locked --test superposition -- --ignored --nocapture }
Invoke-Step 'superposition de bout en bout (GPU, fils)' { cargo test -p utsushi-app --locked --test osd -- --ignored --nocapture }
# Tailles de fenetre (lot Z2) : vrai utsushi.exe, Alt+1 a Alt+5, zone video mesuree ; videos sans son.
Invoke-Step 'tailles de fenetre de bout en bout (GPU, fils)' { cargo test -p utsushi-app --locked --test taille_fenetre_e2e -- --ignored --test-threads=1 }
Invoke-Step 'menu contextuel (vraies fenetres, spike de la voie A)' { cargo test -p utsushi-app --locked --test menu_contextuel -- --ignored --nocapture }
Invoke-Step 'menu contextuel de bout en bout (vrai utsushi.exe)' { cargo test -p utsushi-app --locked --test menu_contextuel_e2e -- --ignored --nocapture }
Invoke-Step 'titre du fichier (vraies fenetres, UI Automation)' { cargo test -p utsushi-app --locked --test titre_fichier_e2e -- --ignored --test-threads=1 }
Invoke-Step 'sous-titres externes : fils confine reel (CT2, CT11, CT13, CT17, A3)' { cargo test -p utsushi-app --locked --test sous_titres -- --ignored --nocapture }
Invoke-Step 'sous-titres : lecture abandonnee, fils arrete en moins d une seconde' { cargo test -p utsushi-app --locked --test annulation_sous_titres -- --ignored --nocapture }
Invoke-Step 'sous-titres a l ecran (vraies fenetres, superposition)' { cargo test -p utsushi-app --locked --test sous_titres_ecran -- --ignored --nocapture }
# Instance unique (sous-lot 2.2) : deux vrais processus, fenetres reelles pendant une dizaine de secondes.
Invoke-Step 'instance unique de bout en bout (GPU, fils)' { cargo test -p utsushi-app --locked --test instance_unique_e2e -- --ignored --test-threads=1 }
# Recette du lot 1 (sous-lot 1.10) : C1, C18 (aucun socket dans les trois processus) et C30 (consommation, seuils de docs/LOT-1.md). En release : C30 est une mesure, le profil de debug la fausse. Un test a la fois (ils se mesurent entre eux) ; vrai lecteur, vraies fenetres (une minute au repos, vingt secondes de lecture), UTSUSHI_TEST_PIPE_TAG pose par les tests. --nocapture : les mesures s'affichent.
Invoke-Step 'construction des fils en release (la recette les lance)' { cargo build --workspace --release --locked }
Invoke-Step 'recette du lot 1 (release : C1, C18, C30)' { cargo test --release -p utsushi-app --locked --test recette -- --ignored --test-threads=1 --nocapture }
Invoke-Step 'cargo build'  { cargo build --workspace --release --locked }
if ($env:UTSUSHI_ESSAI_INSTALLEUR -eq '1') {
    Invoke-Step 'installeur Windows (Inno Setup)' { & (Join-Path $PSScriptRoot 'tests\installeur.essai.ps1') }
    Invoke-Step 'nettoyage complet Windows (script)' { & (Join-Path $PSScriptRoot 'tests\nettoyage.essai.ps1') }
    Invoke-Step 'release Windows (installeur + zip + SHA256SUMS)' { & (Join-Path $PSScriptRoot 'tests\release.essai.ps1') }
} else {
    Write-Host "installeur Windows (Inno Setup) : ignore en local (poser UTSUSHI_ESSAI_INSTALLEUR=1 pour l'executer)."
    Write-Host "nettoyage complet Windows (script) : ignore en local (poser UTSUSHI_ESSAI_INSTALLEUR=1 pour l'executer)."
    Write-Host "release Windows (installeur + zip + SHA256SUMS) : ignore en local (poser UTSUSHI_ESSAI_INSTALLEUR=1 pour l'executer)."
}
Invoke-Step 'refus test-faults et test-hooks en release (CD8)' {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        foreach ($pair in @(
            @('utsushi-process', 'test-faults'),
            @('utsushi-media', 'test-hooks'),
            @('utsushi-app', 'test-hooks')
        )) {
            $pkg = $pair[0]
            $feat = $pair[1]
            $out = & cargo check --release --all-features -p $pkg --locked 2>&1 | Out-String
            $code = $LASTEXITCODE
            if ($code -eq 0) {
                throw "CD8 : cargo check --release --all-features -p $pkg aurait du echouer"
            }
            if ($out -notmatch $feat) {
                Write-Host $out
                throw "CD8 : echec inattendu pour $pkg (message compile_error! '$feat' absent)"
            }
        }
    } finally {
        $ErrorActionPreference = $prev
    }
    $global:LASTEXITCODE = 0
}
if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
    Invoke-Step 'cargo deny' { cargo deny --manifest-path Cargo.toml --all-features check }
} else {
    Write-Warning 'cargo-deny absent : controle des dependances ignore (cargo install cargo-deny --locked).'
}
Write-Host 'verify.ps1 : tout est vert.'
