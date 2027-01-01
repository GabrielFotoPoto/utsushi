#!/bin/sh
set -eu

MAX_SECONDS=86400
OUT_DIR="${FUZZ_OUT_DIR:-/out}"
SEED_ROOT="${FUZZ_SEED_DIR:-/work/fuzz/seeds}"

usage() {
    echo "Usage : run.sh SECONDES [CIBLE...]" >&2
    echo "  SECONDES : entier entre 1 et $MAX_SECONDS par cible (obligatoire)" >&2
    echo "  CIBLE    : un ou plusieurs arguments parmi probe, demux_mov, demux_mkv, demux_avi, decode_mp3, decode_ac3, ipc, ipc_loudness, replaygain_tags, preferences, recent, hvcc, srt, pgs, vobsub, ass_scene (defaut : toutes)" >&2
}

if [ "$#" -lt 1 ]; then
    echo "Erreur : duree manquante (entier entre 1 et $MAX_SECONDS attendu)." >&2
    usage
    exit 2
fi

SECONDS_PER_TARGET="$1"
shift

case "$SECONDS_PER_TARGET" in
    ''|*[!0-9]*|0*)
        echo "Erreur : duree invalide '$SECONDS_PER_TARGET' (entier entre 1 et $MAX_SECONDS attendu)." >&2
        usage
        exit 2
        ;;
esac

if [ "${#SECONDS_PER_TARGET}" -gt 5 ] || [ "$SECONDS_PER_TARGET" -gt "$MAX_SECONDS" ]; then
    echo "Erreur : duree trop grande '$SECONDS_PER_TARGET' (plafond : $MAX_SECONDS s)." >&2
    usage
    exit 2
fi

if [ "$#" -eq 0 ]; then
    set -- probe demux_mov demux_mkv demux_avi decode_mp3 decode_ac3 ipc ipc_loudness replaygain_tags preferences recent hvcc srt pgs vobsub ass_scene
else
    for target in "$@"; do
        case "$target" in
            probe|demux_mov|demux_mkv|demux_avi|decode_mp3|decode_ac3|ipc|ipc_loudness|replaygain_tags|preferences|recent|hvcc|srt|pgs|vobsub|ass_scene) ;;
            *)
                echo "Erreur : cible inconnue '$target' (attendu : probe, demux_mov, demux_mkv, demux_avi, decode_mp3, decode_ac3, ipc, ipc_loudness, replaygain_tags, preferences, recent, hvcc, srt, pgs, vobsub, ass_scene)." >&2
                usage
                exit 2
                ;;
        esac
    done
fi

for target in "$@"; do
    corpus_dir="$OUT_DIR/corpus/$target"
    artifacts_dir="$OUT_DIR/artifacts/$target"
    mkdir -p "$corpus_dir" "$artifacts_dir"
    if [ -d "$SEED_ROOT/$target" ]; then
        for seed in "$SEED_ROOT/$target"/*; do
            [ -f "$seed" ] && cp "$seed" "$corpus_dir/"
        done
    fi
    echo "==> Fuzzing guide : $target (${SECONDS_PER_TARGET}s)"
    cargo fuzz run --fuzz-dir /work/fuzz "$target" "$corpus_dir" -- \
        -max_total_time="$SECONDS_PER_TARGET" \
        -timeout=10 \
        -artifact_prefix="$artifacts_dir/"
done
