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
step 'cargo clippy' cargo clippy --workspace --all-targets --locked -- -D warnings
step 'cargo test' cargo test --workspace --locked
step 'cargo build (release)' cargo build --workspace --release --locked
if command -v cargo-deny >/dev/null 2>&1; then
    step 'cargo deny' cargo deny --manifest-path Cargo.toml --all-features check
else
    echo 'Avertissement : cargo-deny absent, controle des dependances ignore (cargo install cargo-deny --locked).' >&2
fi
echo 'verify.sh : tout est vert.'
