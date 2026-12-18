#!/bin/sh
# Essais du spike M.2 sur un Mac Apple Silicon (decodeur materiel et GPU requis : pas en CI).
# Chaque essai affiche OK ou ECHEC ; le script echoue si un essai echoue. Videos generees dans media/ (non suivi).
set -u
cd "$(dirname "$0")"
cargo build --release --locked -q || exit 1
B=./target/release/utsushi-spike-m2
mkdir -p media
[ -f media/h264-720p30.m2v ] || $B gen media/h264-720p30.m2v --frames 120 || exit 1
[ -f media/h264-1080p60.m2v ] || $B gen media/h264-1080p60.m2v --size 1920x1080 --fps 60 --frames 240 || exit 1
[ -f media/h264-2160p30.m2v ] || $B gen media/h264-2160p30.m2v --size 3840x2160 --frames 90 || exit 1
M=media/h264-720p30.m2v
failures=0

# essai <libelle> <motif attendu dans la sortie> <arguments de play...>
essai() {
    label=$1
    expect=$2
    shift 2
    out=$(timeout 120 "$B" play "$@" 2>&1 | tr -s ' \n' ' ')
    if printf '%s' "$out" | grep -qE "$expect"; then
        echo "OK     $label"
    else
        echo "ECHEC  $label"
        printf '%s\n' "$out" | cut -c1-400
        failures=$((failures + 1))
    fi
}

echo "-- reference sans confinement, puis confine (CM12)"
$B check $M >/dev/null && echo "OK     decodage dans le processus, controle CPU" || { echo "ECHEC  check"; failures=$((failures + 1)); }
essai "fils non confine, 120 images" "conforming: 120, mismatched: \[\]" $M --no-sandbox
essai "fils confine, 120 images, 4 operations interdites refusees" "conforming: 120, mismatched: \[\].*confinement_denied: Some\( 15," $M --check-confinement
essai "1080p60 confine" "conforming: 240, mismatched: \[\]" media/h264-1080p60.m2v
essai "2160p30 confine" "conforming: 90, mismatched: \[\]" media/h264-2160p30.m2v
essai "controle negatif : non confine, rien n'est refuse" "confinement_denied: Some\( 0," $M --no-sandbox --check-confinement

echo "-- fils compromis (CM13) : refus, fils arrete, principal utilisable"
for f in size planes; do
    essai "annonce mensongere ($f)" "TextureMismatch\( \"surface differente de l'annonce\".*child_status: Some\( 9.*120 images conformes sur 120" $M --fault $f --then-normal
done
essai "format hors contrat" "TextureMismatch\( \"format hors contrat" $M --fault format --then-normal
essai "dimensions hors bornes" "TextureMismatch\( \"dimensions differentes" $M --fault huge --then-normal
essai "pas de ligne hors bornes" "TextureMismatch\( \"pas de ligne hors bornes" $M --fault stride --then-normal
essai "port qui n'est pas une IOSurface" "HandleRejected\( \"le port n'est pas une IOSurface" $M --fault not-surface --then-normal
essai "trop de surfaces en vol" "HandleRejected\( \"trop de surfaces en vol" $M --fault flood --hold --then-normal
essai "intrus au rendez-vous ignore" "conforming: 120, .*foreign_messages: 1," $M --intruder

echo "-- droits et liberation (CM14)"
essai "surface introuvable par son identifiant depuis un autre processus" "global_lookup_found: Some\( false" $M --probe-lookup
essai "surface reannoncee encore en vol" "HandleRejected\( \"surface encore en vol reannoncee" $M --fault reannounce --then-normal
essai "pause et redimensionnements : image identique, jamais liberee" "pause_stable: Some\( true" $M --pause-at 60
essai "droits de l'import : ecriture du principal (ecart attendu)" "write_allowed: Some\( true" $M --try-write
essai "lecture bloquee, sans reecriture : sortie = reference" "mode reference : sortie Frame\(30\)" $M --fault rewrite --overlap-at 30 --overlap-mode reference
essai "temoin positif : reecriture complete detectee" "mode witness : sortie Witness .*achevee avant la lecture" $M --fault rewrite --overlap-at 30 --overlap-mode witness
essai "reecriture pendant la lecture : image melangee (ecart attendu)" "mode concurrent : sortie Mixed\([0-9]+\) .*incluse dans l'ecriture" $M --fault rewrite --overlap-at 30 --overlap-mode concurrent

echo "-- $failures echec(s)"
[ "$failures" -eq 0 ]
