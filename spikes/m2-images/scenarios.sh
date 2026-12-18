#!/bin/sh
# Essais du spike M.2 sur un Mac Apple Silicon (decodeur materiel et GPU requis : pas en CI).
# Chaque essai exige le statut de sortie attendu ET le motif attendu dans la sortie ; le script echoue sinon.
# Videos generees dans media/ (non suivi).
set -u
cd "$(dirname "$0")"
cargo build --release --locked -q || exit 1
B=./target/release/utsushi-spike-m2
mkdir -p media
[ -f media/h264-720p30.m2v ] || $B gen media/h264-720p30.m2v --frames 120 || exit 1
[ -f media/h264-1080p60.m2v ] || $B gen media/h264-1080p60.m2v --size 1920x1080 --fps 60 --frames 240 || exit 1
[ -f media/h264-2160p30.m2v ] || $B gen media/h264-2160p30.m2v --size 3840x2160 --frames 90 || exit 1
M=media/h264-720p30.m2v
count=0
failures=0

# essai <libelle> <statut attendu> <motif attendu (ERE, sortie sur une ligne)> <commande...>
essai() {
    label=$1
    want=$2
    expect=$3
    shift 3
    count=$((count + 1))
    out=$(timeout 120 "$@" 2>&1)
    status=$?
    flat=$(printf '%s' "$out" | tr -s ' \n' ' ')
    if [ "$status" -eq "$want" ] && printf '%s' "$flat" | grep -qE "$expect"; then
        echo "OK     $label"
    else
        echo "ECHEC  $label (statut $status, attendu $want)"
        printf '%s\n' "$flat" | cut -c1-600
        failures=$((failures + 1))
    fi
}

# Fil compromis : refus attendu (motif exact), fils encore vivant et tue, puis reprise complete par le meme
# principal (statut 0 exige : main.rs le refuse sinon).
compromis() {
    label=$1
    reason=$2
    shift 2
    essai "$label" 0 "rejection: Some\( $reason, \), .*child_killed: true, .*apres refus, nouvelle session : 120 images conformes sur 120" \
        "$B" play "$M" "$@" --then-normal
}

echo "-- CM12 : decodage confine, affichage Metal"
essai "decodage dans le processus (reference, controle CPU)" 0 "check : 120 images conformes sur 120" "$B" check "$M"
essai "fils non confine, 120 images" 0 "frames: 120, shown: 120, conforming: 120, mismatched: \[\]" "$B" play "$M" --no-sandbox
essai "fils confine : 120 images, les 4 operations refusees (EPERM)" 0 \
    "conforming: 120, .*confinement: Some\( \[ Denied, Denied, Denied, Denied, \]" "$B" play "$M" --check-confinement
essai "controle negatif sans confinement : les 4 operations reussissent" 0 \
    "conforming: 120, .*confinement: Some\( \[ Allowed, Allowed, Allowed, Allowed, \]" "$B" play "$M" --no-sandbox --check-confinement
essai "1080p60 confine" 0 "frames: 240, shown: 240, conforming: 240, mismatched: \[\]" "$B" play media/h264-1080p60.m2v
essai "2160p30 confine" 0 "frames: 90, shown: 90, conforming: 90, mismatched: \[\]" "$B" play media/h264-2160p30.m2v

echo "-- CM13 : fils compromis refuse, arrete, principal reutilisable"
compromis "annonce mensongere : largeur" "TextureMismatch\( \"surface differente de l'annonce\", \)" --fault size
compromis "annonce mensongere : nombre de plans" "TextureMismatch\( \"surface differente de l'annonce\", \)" --fault planes
compromis "annonce mensongere : format (BGRA annonce NV12)" "TextureMismatch\( \"surface differente de l'annonce\", \)" --fault lie-format
compromis "format hors contrat annonce honnetement (BGRA)" "TextureMismatch\( \"format hors contrat \(NV12 420v seulement\)\", \)" --fault format
compromis "format a trois plans annonce honnetement (y420)" "TextureMismatch\( \"format hors contrat \(NV12 420v seulement\)\", \)" --fault planar
compromis "dimensions hors bornes (7680x4320)" "TextureMismatch\( \"dimensions differentes de celles de l'analyse\", \)" --fault huge
compromis "pas de ligne hors bornes (4096)" "TextureMismatch\( \"pas de ligne hors bornes\", \)" --fault stride
compromis "allocation demesuree (+64 Mio)" "TextureMismatch\( \"taille allouee hors bornes\", \)" --fault alloc
compromis "port qui n'est pas une IOSurface" "HandleRejected\( \"le port n'est pas une IOSurface\", \)" --fault not-surface
compromis "sequence hors ordre" "HandleRejected\( \"sequence hors ordre\", \)" --fault sequence
compromis "trop de surfaces en vol" "HandleRejected\( \"trop de surfaces en vol\", \)" --fault flood --hold
essai "plans qui se chevauchent : IOSurface refuse de creer la surface" 1 \
    "IOSurface a refuse la description" "$B" play "$M" --fault overlap-planes
essai "intrus au rendez-vous ignore" 0 "conforming: 120, .*foreign_messages: 1," "$B" play "$M" --intruder
essai "rendez-vous ferme des le bonjour du fils : intrus tardif refuse" 0 \
    "bootstrap_look_up : 0x44e.*conforming: 120, .*late_intruder_refused: Some\( true, \)" "$B" play "$M" --late-intruder

echo "-- CM14 : droits, liberation, chevauchement"
essai "surface introuvable par son identifiant depuis un autre processus" 0 "global_lookup_found: Some\( false, \)" \
    "$B" play "$M" --probe-lookup
compromis "surface reannoncee encore en vol" "HandleRejected\( \"surface encore en vol reannoncee\", \)" --fault reannounce
essai "pause et redimensionnements : pixels identiques, aucune liberation, fils bloque, puis liberee et reutilisee" 0 \
    "25 redessins a 3 tailles, .*pixels identiques : true ; aucune liberation pendant la pause : true ; annonces du fils en attente : 3 ; liberee apres la reprise : true \(image Some\([0-9]+\)\) ; reutilisee apres reception de sa liberation : true\", \), pause_stable: Some\( true, \)" \
    "$B" play "$M" --pause-at 60 --pool 4
essai "droits de l'import : ecriture du principal (ecart attendu)" 0 "write_allowed: Some\( true, \)" "$B" play "$M" --try-write
essai "redessin sans reecriture : identique a l'image affichee" 0 "mode reference : ecarts a l'image affichee 0\"" \
    "$B" play "$M" --fault rewrite --overlap-at 30 --overlap-mode reference
essai "temoin positif : reecriture complete vue sur tous les pixels" 0 "mode witness : ecarts au temoin complet 0\"" \
    "$B" play "$M" --fault rewrite --overlap-at 30 --overlap-mode witness
for i in 1 2 3; do
    essai "redessin pendant la reecriture ($i/3) : image composite exacte (ecart attendu)" 0 \
        "mode split : ecarts a l'image composite \(haut temoin, bas d'origine\) 0, ecarts a l'image d'origine 460800, ecarts au temoin complet apres la reecriture 0\"" \
        "$B" play "$M" --fault rewrite --overlap-at 30 --overlap-mode split
done

echo "-- $count essais, $failures echec(s)"
[ "$failures" -eq 0 ]
