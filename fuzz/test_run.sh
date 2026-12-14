#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
RUN_SH="${1:-$SCRIPT_DIR/run.sh}"

assert_rejects() {
    label="$1"
    shift
    rc=0
    sh "$RUN_SH" "$@" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -ne 2 ]; then
        echo "ECHEC [$label] : code $rc attendu 2" >&2
        exit 1
    fi
}

assert_rejects "aucun argument"
assert_rejects "duree vide" ""
assert_rejects "duree zero" "0"
assert_rejects "duree double zero" "00"
assert_rejects "duree zero en tete" "05"
assert_rejects "duree negative" "-5"
assert_rejects "duree non numerique" "abc"
assert_rejects "duree avec espace" "10 20"
assert_rejects "duree au-dessus du plafond" "86401"
assert_rejects "duree gigantesque" "99999999999999999999999"
assert_rejects "cible inconnue" "10" "inconnue"
assert_rejects "deux cibles en un argument" "10" "probe ipc"
assert_rejects "cible vide" "10" ""
assert_rejects "cible valide puis inconnue" "10" "probe" "inconnue"
assert_rejects "cible option" "10" "--help"

echo "OK : 15 cas de refus verifies (code 2)."
