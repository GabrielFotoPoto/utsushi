#!/bin/sh
# Archive a diffuser de Utsushi.app (portage macOS, sous-lot M.12), apres scripts/paquet-macos.sh. Produit dans target/macos :
# - utsushi-<version>-macos-arm64.zip : l'application, la licence, la notice et les licences des dependances ;
# - SHA256SUMS-macos : l'empreinte de l'archive.
# Usage : sh scripts/archive-macos.sh <THIRD-PARTY-LICENSES>
set -eu
licences=${1:?"usage : sh scripts/archive-macos.sh <THIRD-PARTY-LICENSES>"}
licences=$(cd "$(dirname "$licences")" && pwd -P)/$(basename "$licences")
cd "$(dirname "$0")/.."

sortie=target/macos
app=$sortie/Utsushi.app
[ "$(wc -c < "$licences")" -ge 1024 ] || { echo "Echec : $licences trop court" >&2; exit 1; }
codesign --verify --deep --strict "$app"
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
printf '%s\n' "$version" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?' || { echo "Echec : version $version" >&2; exit 1; }

nom=utsushi-$version-macos-arm64
travail=$(mktemp -d)
trap 'rm -rf "$travail"' EXIT
mkdir "$travail/$nom"
ditto "$app" "$travail/$nom/Utsushi.app"
cp LICENSE "$travail/$nom/LICENSE"
cp docs/PREVERSION-MACOS.md "$travail/$nom/LISEZMOI.md"
cp "$licences" "$travail/$nom/THIRD-PARTY-LICENSES"
xattr -cr "$travail/$nom"
rm -f "$sortie/$nom.zip"
ditto -c -k --norsrc --keepParent "$travail/$nom" "$sortie/$nom.zip"

# Ce qui sera telecharge, relu : meme contenu et signature intacte.
mkdir "$travail/relu"
ditto -x -k "$sortie/$nom.zip" "$travail/relu"
[ "$(ls -A "$travail/relu")" = "$nom" ] || { echo "Echec : contenu inattendu dans l'archive" >&2; exit 1; }
diff -r "$travail/$nom" "$travail/relu/$nom"
codesign --verify --deep --strict "$travail/relu/$nom/Utsushi.app"
(cd "$sortie" && shasum -a 256 "$nom.zip" > SHA256SUMS-macos)
echo "$sortie/$nom.zip : pret"
