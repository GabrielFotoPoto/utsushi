#!/bin/sh
# Essais du spike M.1 sur un Mac Apple Silicon (VideoToolbox materiel et AudioToolbox requis : pas en CI).
# Chaque essai exige le statut 0 du binaire (il echoue au premier critere non tenu) et le nombre de constats
# « ok » attendu ; le script echoue sinon. Voir RAPPORT.md pour ce que chaque essai prouve.
set -u
cd "$(dirname "$0")"
cargo build --release --locked -q || exit 1
B=./target/release/utsushi-spike-m1
failures=0

# essai <nom> <constats ok attendus>
essai() {
    out=$(timeout 180 "$B" essai "$1" 2>&1)
    status=$?
    oks=$(printf '%s\n' "$out" | grep -c '^  ok ')
    if [ "$status" -eq 0 ] && [ "$oks" -eq "$2" ]; then
        echo "OK     $1 ($oks constats)"
    else
        echo "ECHEC  $1 (statut $status, $oks constats sur $2)"
        printf '%s\n' "$out" | grep -v hv_vmm | tail -15
        failures=$((failures + 1))
    fi
    printf '%s\n' "$out" | grep -E 'lancement jusqu|-> |pire depassement' | sed 's/^/       /'
}

essai droits 47    # CM3, CM4, CM5 sur les trois roles, plus temoin non confine
essai cm26 4       # fils non confine : constate par le systeme, tue, aucun descripteur transmis
essai cm6 3        # profil refuse : lanceur arrete avant execve, code du fils jamais execute
essai cm7 2        # principal tue : fils obstine et faucheur termines
essai cm8 7        # limite memoire noyau : sous la limite termine, au-dela tue
essai cm8-depassement 0  # allocations concurrentes : depassement avant l'arret (mesure, sans seuil)
essai cm9 4        # un fils ne peut ni signaler ni inspecter un autre fils
essai media 7      # VideoToolbox, IOSurface, AudioToolbox, memoire partagee, chacun a son role seulement
essai lancement 0  # cout du lancement jusqu'a la preuve de confinement (mesure)

echo "== necessite des regles"
./profil.sh || failures=$((failures + 1))

if [ "$failures" -eq 0 ]; then
    echo "Tous les essais sont tenus."
else
    echo "$failures essai(s) en echec."
    exit 1
fi
