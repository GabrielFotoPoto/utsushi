#!/bin/sh
# Verification locale sur macOS (portage, sous-lot M.0) : memes controles que le job macos de la CI
# (.github/workflows/ci.yml), plus le format. Sous Windows, scripts/verify.ps1 reste la reference.
# S'arrete au premier echec.
set -eu
cd "$(dirname "$0")/.."

step() {
    name=$1
    shift
    echo "==> $name"
    "$@" || { echo "Echec : $name" >&2; exit 1; }
}

step 'cargo fmt' cargo fmt --all --check
step 'dependances Windows hors du graphe macOS' sh scripts/check-macos-deps.sh
step 'cargo clippy' cargo clippy --workspace --all-targets --locked -- -D warnings
step 'cargo test' cargo test --workspace --locked
step 'decodeur materiel (absent des machines de la CI)' cargo test -p utsushi-media --test decodage_macos --locked -- --ignored
step 'rendu Metal (GPU exige)' cargo test -p utsushi-render --test gpu_macos --locked -- --ignored
step 'moteur de lecture (decodeur et GPU exiges)' cargo test -p utsushi-app --test moteur_macos --locked -- --ignored
step 'fenetre au clavier (decodeur et GPU exiges)' cargo test -p utsushi-app --test fenetre_macos --locked -- --ignored
step 'cargo build (release)' cargo build --workspace --release --locked
step 'paquet Utsushi.app (CM23)' sh scripts/paquet-macos.sh
step 'recette du paquet (CM24, CM25 ; ouvre une fenetre)' cargo test -p utsushi-app --test paquet_macos --locked -- --ignored
refuse_test_faults() {
    if out=$(cargo check --release --all-features -p utsushi-process --locked 2>&1); then return 1; fi
    printf '%s\n' "$out" | grep -q 'test-faults'
}
step 'refus de test-faults en release (CD8)' refuse_test_faults
if command -v cargo-deny >/dev/null 2>&1; then
    step 'cargo deny' cargo deny --manifest-path Cargo.toml --all-features check
    echo 'verify.sh : tout est vert.'
else
    echo 'Avertissement : cargo-deny absent, licences et failles connues NON controlees (cargo install cargo-deny --locked).' >&2
    echo 'verify.sh : vert, sauf cargo deny non execute (le job deny de la CI fait foi).'
fi
