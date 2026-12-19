#!/bin/sh
# Necessite de chaque regle du profil Seatbelt du fils (src/sandbox.rs), sur ce Mac : le profil complet doit
# decoder les 120 images, et le profil prive de chacune de ses regles d'autorisation doit echouer. Les refus de
# Seatbelt n'etant pas journalises pour ces processus, c'est la preuve par elimination que cite RAPPORT.md.
set -u
cd "$(dirname "$0")"
cargo build --release --locked -q || exit 1
B=./target/release/utsushi-spike-m2
M=media/h264-720p30.m2v
[ -f "$M" ] || $B gen "$M" --frames 120 || exit 1
full=$($B profile)
failures=0
OUT="${TMPDIR:-/tmp}/utsushi-m2-profil.out"
run() {
    timeout 60 "$B" play "$M" --profile "$1" > "$OUT" 2> "${TMPDIR:-/tmp}/utsushi-m2-profil.err"
}
if run "$full" && grep -q "conforming: 120," "$OUT"; then
    echo "OK     profil complet : 120 images conformes"
else
    echo "ECHEC  profil complet"
    failures=$((failures + 1))
fi
# Echec attendu pour chaque regle retiree : etape et motif precis ; tout autre echec (lancement, plantage, delai)
# fait echouer le script.
expected() {
    case "$1" in
        *file-read-data*) echo 'VTDecompressionSessionCreate : -12906' ;;
        *file-read-metadata*) echo 'fils muet (chien de garde)' ;;
        *mach-lookup*) echo 'VTDecompressionSessionCreate : -12911' ;;
        *IOSurfaceRootUserClient*) echo 'rappel du decodeur : -1' ;;
        *) echo 'regle inconnue' ;;
    esac
}
printf '%s\n' "$full" | grep '^(allow' | while IFS= read -r rule; do
    reduced=$(printf '%s\n' "$full" | grep -vxF "$rule")
    want=$(expected "$rule")
    if run "$reduced"; then
        echo "ECHEC  sans $rule : le decodage reussit encore (regle inutile)"
        echo x >> "${TMPDIR:-/tmp}/utsushi-m2-profil.fail"
    elif grep -qF "$want" "${TMPDIR:-/tmp}/utsushi-m2-profil.err"; then
        echo "OK     sans $rule : $want"
    else
        echo "ECHEC  sans $rule : echec inattendu ($(grep -oE 'erreur : .*' "${TMPDIR:-/tmp}/utsushi-m2-profil.err" | head -1))"
        echo x >> "${TMPDIR:-/tmp}/utsushi-m2-profil.fail"
    fi
done
if [ -f "${TMPDIR:-/tmp}/utsushi-m2-profil.fail" ]; then
    failures=$((failures + $(wc -l < "${TMPDIR:-/tmp}/utsushi-m2-profil.fail")))
    rm -f "${TMPDIR:-/tmp}/utsushi-m2-profil.fail"
fi
rm -f "${TMPDIR:-/tmp}/utsushi-m2-profil.err" "$OUT"
echo "-- $failures echec(s)"
[ "$failures" -eq 0 ]
