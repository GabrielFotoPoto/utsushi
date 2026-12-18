#!/bin/sh
# Portage macOS (critere CM2) : les crates propres a Windows listees ci-dessous ne doivent entrer dans aucune
# dependance (normale, de construction ou de test) des crates de l'espace de travail construites pour Apple
# Silicon. La crate `windows` se compile vide hors Windows : une construction seule ne la detecterait pas.
# Echoue par defaut : un echec de `cargo tree` est un echec du controle.
set -eu
cd "$(dirname "$0")/.."

INTERDITES='windows windows-core'

graphe=$(cargo tree --workspace --locked --target aarch64-apple-darwin -e normal,build,dev \
    --prefix none --format '{p}') || { echo 'Echec : cargo tree a echoue, controle impossible.' >&2; exit 1; }

status=0
for crate in $INTERDITES; do
    rc=0
    printf '%s\n' "$graphe" | grep -q "^$crate v" || rc=$?
    case $rc in
        0) echo "Echec : $crate entre dans le graphe macOS (cargo tree --target aarch64-apple-darwin -i $crate)." >&2
           status=1 ;;
        1) echo "ok : $crate absente du graphe macOS" ;;
        *) echo "Echec : recherche de $crate impossible (grep, code $rc)." >&2
           status=1 ;;
    esac
done
exit $status
