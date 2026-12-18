#!/bin/sh
# Necessite de chaque regle des profils (RAPPORT.md, section « Profils ») : pour chaque role, le profil complet
# donne le resultat attendu, puis chaque regle `allow` retiree a son tour doit le degrader (fils qui ne demarre
# pas, ou service media du role refuse). Une regle sans effet observable fait echouer le script.
set -u
cd "$(dirname "$0")"
B=$PWD/target/release/utsushi-spike-m1
[ -x "$B" ] || cargo build -q --release || exit 1
W=$(mktemp -d "${TMPDIR:-/tmp}/utsushi-m1-profil.XXXXXX")
trap 'rm -rf "$W"' EXIT
status=0

# Resultat attendu du role, sur une ligne : ce qui doit etre vrai avec le profil complet.
expected() {
    case $1 in
        analyze) echo "MEDIA memoire-partagee OK" ;;
        decode) echo "MEDIA vt-session-materielle OK|MEDIA iosurface OK" ;;
        audio) echo "MEDIA aac-decodage OK|STATUT sortie 0" ;;
    esac
}

holds() { # $1 role, $2 fichier de profil : 0 si tout le resultat attendu est present
    out=$("$B" essai profil "$1" "$2" 2>/dev/null)
    old_ifs=$IFS
    IFS='|'
    for want in $(expected "$1"); do
        IFS=$old_ifs
        printf '%s\n' "$out" | grep -qxF "$want" || return 1
    done
    IFS=$old_ifs
    return 0
}

for role in analyze decode audio; do
    "$B" profile "$role" > "$W/full.sb"
    if holds "$role" "$W/full.sb"; then
        echo "ok   $role : profil complet, resultat attendu"
    else
        echo "ECHEC $role : profil complet sans le resultat attendu"
        status=1
        continue
    fi
    grep '^(allow' "$W/full.sb" | while IFS= read -r rule; do
        grep -vxF "$rule" "$W/full.sb" > "$W/sans.sb"
        short=$(printf '%s' "$rule" | sed "s#$HOME#~#g" | cut -c1-110)
        if holds "$role" "$W/sans.sb"; then
            echo "ECHEC $role : regle sans effet : $short"
            echo x >> "$W/inutiles"
        else
            echo "ok   $role : necessaire : $short"
        fi
    done
done
[ -s "$W/inutiles" ] && status=1
exit $status
