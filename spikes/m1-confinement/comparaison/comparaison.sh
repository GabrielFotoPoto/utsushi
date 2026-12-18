#!/bin/sh
# Comparaison des voies de confinement sur ce Mac (RAPPORT.md, section « Alternatives ») : App Sandbox par
# executable et service XPC, signes ad hoc. Observations, pas des essais a reussir. Effet de bord : macOS cree
# les conteneurs ~/Library/Containers/fr.utsushi.spike-m1.appsandbox et fr.utsushi.spike-m1.xpctest.
set -u
cd "$(dirname "$0")"
W=$(mktemp -d "${TMPDIR:-/tmp}/utsushi-m1-comparaison.XXXXXX")
trap 'rm -rf "$W"' EXIT
echo "== App Sandbox (entitlement com.apple.security.app-sandbox, signature ad hoc)"
clang -O1 -o "$W/lance" appsandbox/lance.c || exit 1
for p in probe nest; do
    clang -O1 -o "$W/$p" "appsandbox/$p.c" -Wl,-sectcreate,__TEXT,__info_plist,appsandbox/Info.plist || exit 1
    codesign -s - -f -i fr.utsushi.spike-m1.appsandbox --entitlements appsandbox/ent.plist "$W/$p" 2>/dev/null || exit 1
done
echo "test" > "$W/media.bin"
# Fichier hors du dossier temporaire : dans ce dossier de comparaison (le depot), retire a la fin.
echo "test" > "$PWD/hors-temporaire.bin"
/bin/sleep 30 &
victim=$!
# Port 9 : aucun serveur ; un refus du confinement donne EPERM (1), une connexion permise ECONNREFUSED (61).
for i in 1 2 3; do
    HOME_REEL="$HOME" "$W/lance" "$W/probe" "$W/media.bin" 9 "$victim" "$PWD/hors-temporaire.bin" > "$W/as.out"
    [ "$i" -eq 1 ] && cat "$W/as.out" || head -1 "$W/as.out"
done
rm -f "$PWD/hors-temporaire.bin"
kill "$victim"
"$W/nest"
echo "== Service XPC (dans une application, App Sandbox par entitlement)"
A="$W/Test.app"
V="$A/Contents/XPCServices/fr.utsushi.spike-m1.xpctest.xpc"
mkdir -p "$A/Contents/MacOS" "$V/Contents/MacOS"
cp xpc/client-Info.plist "$A/Contents/Info.plist"
cp xpc/service-Info.plist "$V/Contents/Info.plist"
clang -O1 -o "$V/Contents/MacOS/service" xpc/service.c || exit 1
clang -O1 -o "$A/Contents/MacOS/client" xpc/client.c || exit 1
codesign -s - -f --entitlements appsandbox/ent.plist "$V" 2>/dev/null || exit 1
codesign -s - -f "$A" 2>/dev/null || exit 1
"$A/Contents/MacOS/client" > "$W/client.out" &
client=$!
i=0
while [ ! -s "$W/client.out" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i + 1)); done
cat "$W/client.out"
service=$(awk '/^SERVICE/ {print $2}' "$W/client.out")
[ -n "$service" ] || { kill -9 "$client"; echo "service XPC non joint"; exit 1; }
kill -9 "$client"
start=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
while kill -0 "$service" 2>/dev/null; do
    now=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
    [ "$(echo "$now - $start > 5" | bc)" -eq 1 ] && { echo "service vivant 5 s apres SIGKILL du client"; kill -9 "$service"; exit 0; }
    sleep 0.005
done
now=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
echo "service XPC termine $(echo "($now - $start) * 1000" | bc | cut -d. -f1) ms apres SIGKILL du client (service obstine : SIGTERM ignore)"
