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
    printf '%s\n' "$out" | grep -E 'lancement jusqu|-> |depassement median|resultats bruts' | sed 's/^/       /'
}

essai droits 70    # CM3, CM4, CM5 et stockage CM9 sur les trois roles, plus temoin non confine
essai cm26 9       # non confine, mauvais profil, profil elargi, fils mort avant le constat : rien transmis
essai cm6 3        # profil refuse : fils arrete avant READY, aucune relance sans confinement
essai cm7 4        # principal tue pendant une attente du faucheur : deux fils obstines et faucheur termines
essai cm8 8        # limite memoire noyau : pic lu par le noyau, temoin sans limite
essai cm8-depassement 0  # allocations concurrentes : depassement du pic noyau (mesure, resultats bruts)
essai cm9 7        # un fils ne peut ni signaler, ni inspecter, ni lire le stockage d'un autre ; temoins
essai reexec 1     # un fils ne peut pas se re-executer pour perdre sa limite memoire
essai media 13     # chaque service media a son role seulement, memoire partagee pour tous
essai lancement 0  # cout du lancement jusqu'a la preuve de confinement (mesure)

echo "== necessite des regles"
./profil.sh || failures=$((failures + 1))

if [ "$failures" -eq 0 ]; then
    echo "Tous les essais sont tenus."
else
    echo "$failures essai(s) en echec."
    exit 1
fi
