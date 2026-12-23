#!/bin/sh
# Construit Utsushi.app en version livree, avec son icone, et le signe en ad hoc avec le Hardened Runtime (portage macOS,
# sous-lot M.8c). Suffit pour ce Mac ; une version telechargee demandera Developer ID et notarisation (M.12).
# Usage : sh scripts/paquet-macos.sh [dossier de sortie, target/macos par defaut]
set -eu
cd "$(dirname "$0")/.."

sortie=${1:-target/macos}
app=$sortie/Utsushi.app
# Hors de Contents/MacOS : macOS y prendrait un fils pour l'application entiere et voudrait lire tout le paquet, ce que
# leur confinement refuse.
fils='utsushi-reaper utsushi-analyze-child utsushi-decode utsushi-audio'

# Sans cela, les programmes garderaient les chemins de cette machine, donc le nom de son utilisateur.
racine=$(pwd -P)
cargo_home=$(cd "${CARGO_HOME:-$HOME/.cargo}" && pwd -P)
# Forme codee : un espace dans un chemin couperait RUSTFLAGS en deux.
unset RUSTFLAGS
CARGO_ENCODED_RUSTFLAGS=$(printf '%s\037%s' "--remap-path-prefix=$racine=/utsushi" "--remap-path-prefix=$cargo_home=/cargo")
export CARGO_ENCODED_RUSTFLAGS
# Un dossier a part : ces options referaient toute la construction ordinaire.
export CARGO_TARGET_DIR=$racine/target/paquet
cargo build --release --locked -p utsushi-app -p utsushi-process -p utsushi-analyze -p utsushi-media -p utsushi-audio

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
cp "$CARGO_TARGET_DIR/release/utsushi" "$app/Contents/MacOS/utsushi"
for nom in $fils; do
    cp "$CARGO_TARGET_DIR/release/$nom" "$app/Contents/Helpers/$nom"
done

# Le numero de version de macOS n'admet que des chiffres : « 0.3.0-rc.1 » devient « 0.3.0 ».
version=$(cargo pkgid --locked -p utsushi-app)
version=${version##*[#@]}
cp assets/macos/Info.plist "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${version%%-*}" "$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"

travail=$(mktemp -d)
trap 'rm -rf "$travail"' EXIT
mkdir "$travail/utsushi.iconset"
for points in 16 32 128 256 512; do
    double=$((points * 2))
    sips -s format png -z $points $points assets/macos/icone.svg \
        --out "$travail/utsushi.iconset/icon_${points}x${points}.png" >/dev/null
    sips -s format png -z $double $double assets/macos/icone.svg \
        --out "$travail/utsushi.iconset/icon_${points}x${points}@2x.png" >/dev/null
done
iconutil -c icns -o "$app/Contents/Resources/utsushi.icns" "$travail/utsushi.iconset"

# Les fils d'abord : la signature du paquet couvre la leur.
for nom in $fils; do
    codesign --force --sign - --options runtime --identifier "fr.utsushi.$nom" "$app/Contents/Helpers/$nom"
done
codesign --force --sign - --options runtime "$app"

# CM23 : signature valide, Hardened Runtime partout, aucun droit accorde.
codesign --verify --deep --strict "$app"
for binaire in "$app/Contents/MacOS/"* "$app/Contents/Helpers/"*; do
    details=$(codesign -d --verbose=2 "$binaire" 2>&1)
    printf '%s\n' "$details" | grep -q 'flags=.*runtime' || { echo "Echec : $binaire sans Hardened Runtime" >&2; exit 1; }
    droits=$(codesign -d --entitlements - --xml "$binaire" 2>/dev/null)
    [ -z "$droits" ] || { echo "Echec : droits inattendus sur $binaire" >&2; exit 1; }
    if LC_ALL=C grep -aqF -e "$HOME/" -e "$racine/" -e "$cargo_home/" "$binaire"; then
        echo "Echec : chemin de cette machine dans $binaire" >&2
        exit 1
    fi
done
echo "$app : pret, version $version"
