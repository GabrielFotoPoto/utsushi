#!/bin/sh
# Necessite de chaque regle des profils (RAPPORT.md, section « Profils ») : pour chaque role, le profil complet
# donne le resultat attendu, puis chaque regle `allow` retiree a son tour doit le degrader (fils qui tombe, ou
# service media du role refuse). Une regle sans effet observable fait echouer le script, comme une panne du banc
# (essai qui ne s'execute pas). Enfin, des variantes plus etroites des regles de lecture ne doivent pas suffire.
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

holds() { # $1 role, $2 fichier de profil : 0 si tout le resultat attendu est present ; 2 si le banc est en panne
    out=$("$B" essai profil "$1" "$2" 2>/dev/null) || return 2
    printf '%s\n' "$out" | grep -q '^STATUT ' || return 2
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
        holds "$role" "$W/sans.sb"
        case $? in
            0) echo "ECHEC $role : regle sans effet : $short"; echo x >> "$W/inutiles" ;;
            2) echo "ECHEC $role : banc en panne sans : $short"; echo x >> "$W/inutiles" ;;
            *) echo "ok   $role : necessaire : $short" ;;
        esac
    done
done
# Variantes plus etroites des regles de lecture : aucune ne doit suffire (sinon la regle retenue est trop large).
narrower() { # $1 role, $2 regle retenue (motif grep), $3 regle plus etroite qui la remplace, $4 libelle
    "$B" profile "$1" | grep -v "$2" > "$W/etroit.sb"
    printf '%s\n' "$3" >> "$W/etroit.sb"
    holds "$1" "$W/etroit.sb"
    case $? in
        0) echo "ECHEC $1 : variante plus etroite suffisante : $4"; echo x >> "$W/inutiles" ;;
        2) echo "ECHEC $1 : banc en panne : $4"; echo x >> "$W/inutiles" ;;
        *) echo "ok   $1 : variante plus etroite insuffisante : $4" ;;
    esac
}
V='/System/Library/Video/Plug-Ins'
narrower decode "$V" '(allow file-read-data (subpath "/System/Library/Video/Plug-Ins/AppleVideoDecoder.bundle"))' "greffon AppleVideoDecoder seul"
narrower decode "$V" '(allow file-read-data (subpath "/System/Library/Frameworks") (subpath "/System/Library/PrivateFrameworks"))' "Frameworks et PrivateFrameworks au lieu de Video"
narrower audio 'Components' '(allow file-read-data file-read-metadata (subpath "/System/Library/Components"))' "Components seul"
narrower audio 'Components' '(allow file-read-data file-read-metadata (subpath "/System/Library/Components") (subpath "/System/Library/Frameworks/AudioToolbox.framework"))' "Components et AudioToolbox.framework seul"

[ -s "$W/inutiles" ] && status=1
exit $status
