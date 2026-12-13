# Verification locale de l'espace de travail : memes controles que la CI (.github/workflows/ci.yml).
# S'arrete au premier echec. Les tests GPU (marques ignores : le runner n'a pas de GPU) tournent ici, sur le GPU de la machine ; le test des sockets s'ajoutera avec le sous-lot concerne.
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

function Invoke-Step([string]$Name, [scriptblock]$Command) {
    Write-Host "==> $Name"
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "Echec : $Name (code $LASTEXITCODE)" }
}

Invoke-Step 'cargo fmt'    { cargo fmt --all --check }
Invoke-Step 'cargo clippy' { cargo clippy --workspace --all-targets --locked -- -D warnings }
Invoke-Step 'cargo test'   { cargo test --workspace --locked }
Invoke-Step 'tests GPU'    { cargo test -p utsushi-render --locked -- --ignored }
# Tests qui exigent un GPU (decodage, sous-lot 1.4) : marques `#[ignore]` parce que le runner de la CI n'en a pas.
Invoke-Step 'tests GPU (locaux)' { cargo test -p utsushi-media --locked -- --ignored }
# Moteur de lecture (sous-lot 1.7) : vrais fils et vrai GPU ; les fils sont des binaires d'autres crates, construits avant.
Invoke-Step 'construction des fils' { cargo build --workspace --locked }
Invoke-Step 'tests du moteur (GPU, fils)' { cargo test -p utsushi-app --locked --test moteur -- --ignored --test-threads=2 }
# Donnees locales de bout en bout (sous-lot 1.9) : le vrai utsushi.exe avec %LOCALAPPDATA% redirige, puis le dialogue d'ouverture et le dossier Recent de Windows (C26 : sort en le disant si le suivi des documents recents est coupe).
Invoke-Step 'donnees de bout en bout (GPU, fils)' { cargo test -p utsushi-app --locked --test donnees -- --ignored --test-threads=1 }
Invoke-Step 'fenetre de bout en bout (GPU, fils, fenetres reelles)' { cargo test -p utsushi-app --locked --test fenetre -- --ignored --test-threads=1 }
Invoke-Step 'dialogue et Documents recents' { cargo test -p utsushi-app --locked --test dialogue_recent -- --ignored --nocapture }
# Superposition des retours a l'ecran (sous-lot 2.8) : vraies fenetres, une quinzaine de secondes a l'ecran ; le premier test n'utilise aucun GPU, le second lance le vrai utsushi.exe (touche postee sur sa fenetre seule).
Invoke-Step 'superposition (vraies fenetres)' { cargo test -p utsushi-app --locked --test superposition -- --ignored --nocapture }
Invoke-Step 'superposition de bout en bout (GPU, fils)' { cargo test -p utsushi-app --locked --test osd -- --ignored --nocapture }
Invoke-Step 'cargo build'  { cargo build --workspace --release --locked }
if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
    Invoke-Step 'cargo deny' { cargo deny --manifest-path Cargo.toml --all-features check }
} else {
    Write-Warning 'cargo-deny absent : controle des dependances ignore (cargo install cargo-deny --locked).'
}
Write-Host 'verify.ps1 : tout est vert.'
