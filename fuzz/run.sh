#!/bin/sh
set -eu

ALL_TARGETS="probe ipc preferences recent"
OUT_DIR="${FUZZ_OUT_DIR:-/out}"

usage() {
    echo "Usage : run.sh [SECONDES] [CIBLE...]" >&2
    echo "  SECONDES : entier >= 1 par cible (defaut : 60)" >&2
    echo "  CIBLE    : parmi $ALL_TARGETS (defaut : toutes)" >&2
}

SECONDS_PER_TARGET="${1:-60}"
if [ "$#" -ge 1 ]; then
    shift
fi

case "$SECONDS_PER_TARGET" in
    ''|*[!0-9]*|0)
        echo "Erreur : duree invalide '$SECONDS_PER_TARGET' (entier >= 1 attendu)." >&2
        usage
        exit 2
        ;;
esac

if [ "$#" -eq 0 ]; then
    TARGETS="$ALL_TARGETS"
else
    TARGETS="$*"
    for target in $TARGETS; do
        case "$target" in
            probe|ipc|preferences|recent) ;;
            *)
                echo "Erreur : cible inconnue '$target' (attendu : $ALL_TARGETS)." >&2
                usage
                exit 2
                ;;
        esac
    done
fi

for target in $TARGETS; do
    corpus_dir="$OUT_DIR/corpus/$target"
    artifacts_dir="$OUT_DIR/artifacts/$target"
    mkdir -p "$corpus_dir" "$artifacts_dir"
    echo "==> Fuzzing guide : $target (${SECONDS_PER_TARGET}s)"
    cargo fuzz run --fuzz-dir /work/fuzz "$target" "$corpus_dir" -- \
        -max_total_time="$SECONDS_PER_TARGET" \
        -timeout=10 \
        -artifact_prefix="$artifacts_dir/"
done
