#!/bin/sh
# Mesures citees par RAPPORT.md, sur ce Mac : duree d'une session complete (lancement du fils confine, decodage
# materiel non cadence, transmission, import, rendu, attente du GPU, sans relecture), 5 fois par video ; et
# processus du service de decodage d'Apple present pendant une session.
set -u
cd "$(dirname "$0")"
cargo build --release --locked -q || exit 1
B=./target/release/utsushi-spike-m2
sw_vers | tr '\n' ' '
echo
sysctl -n machdep.cpu.brand_string
for f in media/h264-1080p60.m2v media/h264-2160p30.m2v; do
    [ -f "$f" ] || { echo "manque $f : lancer scenarios.sh d'abord"; exit 1; }
    frames=$($B play "$f" --no-verify 2>/dev/null | grep -oE 'shown: [0-9]+' | grep -oE '[0-9]+')
    printf '%s (%s images) :' "$f" "$frames"
    for _ in 1 2 3 4 5; do
        start=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
        $B play "$f" --no-verify > /dev/null 2>&1 || { echo " echec"; exit 1; }
        end=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
        printf ' %s s' "$(echo "$end - $start" | bc)"
    done
    echo
done
echo "Service de decodage pendant une session (1800 images 1080p, pour qu'elle dure) :"
L=media/h264-1080p-long.m2v
[ -f "$L" ] || $B gen "$L" --size 1920x1080 --fps 60 --frames 1800 || exit 1
$B play "$L" --no-verify > /dev/null 2>&1 &
session=$!
sleep 0.5
kill -0 "$session" 2>/dev/null || { echo "la session n'est plus active au releve"; exit 1; }
ps -axo pid,ppid,comm | awk 'NR == 1 || /VTDecoderXPCService/'
wait "$session" || { echo "la session a echoue"; exit 1; }
echo "session terminee sans erreur"
