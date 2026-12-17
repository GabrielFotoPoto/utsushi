#!/bin/sh
# Portage macOS (critere CM2) : aucune crate propre a Windows ne doit entrer dans le graphe de dependances
# construit pour Apple Silicon. La crate `windows` se compile vide hors Windows : seule une construction
# ne la detecterait donc pas. Echoue par defaut : toute sortie autre que "nothing to print" est un echec.
set -eu
cd "$(dirname "$0")/.."

status=0
for crate in windows windows-core; do
    out=$(cargo tree --workspace --locked --target aarch64-apple-darwin -e normal,build -i "$crate" 2>&1) || true
    case $out in
        *'nothing to print'*) echo "ok : $crate absente du graphe macOS" ;;
        *) echo "Echec : $crate entre dans le graphe macOS :" >&2; echo "$out" >&2; status=1 ;;
    esac
done
exit $status
