# Notice macOS (Apple Silicon)

Utsushi `0.7.0-rc.2` pour les Mac Apple Silicon, pré-version non signée par Apple (la dernière version finale reste `0.6.0`). Les nouveautés du son (dont « Même volume pour tous les fichiers » et les balises ReplayGain / R128, comme l'égaliseur 5 bandes, Voix claires, Mode nuit, le décalage audio/vidéo et la piste audio externe) et la fenêtre « À propos » visent Windows seulement (la partie macOS suivra) ; le paquet macOS suit le même numéro de version et bénéficie du correctif d'ouverture des fichiers MP3 à grande pochette (#407, limite connue : avec une pochette d'environ 40 Mio, le volume peut ne pas être ajusté). Version minimale annoncée : macOS 15, **jamais essayée** ; essayé seulement sur macOS 27 (pas de vrai Mac sur cette pré-version).

**À savoir**

- **Préférences et retour en arrière vers `0.6.0`** : `preferences.toml` reste en version 4. Les clés `audio_normalize` et `audio_normalize_target` ne sont écrites que si elles diffèrent du défaut (`true` et `-18`). Tant que ces réglages ne sont pas modifiés hors défaut, la `0.6.0` relit le fichier normalement ; après modification de ces réglages, une version plus ancienne refuse le fichier de préférences (clé inconnue), repart des réglages par défaut (mode privé désactivé) et conserve le fichier intact sans l'écraser. Gardez une copie de `preferences.toml` avant mise à jour si vous comptez revenir en `0.6.0`.
- **Non vérifié** : non essayé à l'oreille (écoute réelle), vrai Mac (compilation et exécution sur macOS pour cette pré-version vérifiées par la CI macOS uniquement), MP3 à grande pochette en essai réel sur Mac, changement de piste très rapide, bref gel d'image, bip éventuel après la dernière image, sortie Bluetooth, macOS 15.

## 1. Contenu

- `Utsushi.app` : le lecteur et ses quatre modules separes (analyse, decodage video, son, surveillance)
- `LICENSE`, `THIRD-PARTY-LICENSES` et cette notice

## 2. Verifier avant le premier lancement

Une empreinte seule ne prouve rien si le fichier et l'empreinte sont remplaces ensemble. Verifiez la provenance, avec l'outil `gh` de GitHub :

```sh
gh attestation verify utsushi-<version>-macos-arm64.zip --repo GabrielFotoPoto/utsushi
shasum -a 256 -c SHA256SUMS-macos
```

**En cas d'echec, n'ouvrez pas l'application** et signalez-le selon `SECURITY.md` sur le depot `GabrielFotoPoto/utsushi`.

## 3. Premier lancement

L'application n'est **pas signee par un compte Apple** et n'est pas notarisee : macOS bloque sa premiere ouverture. Apres la verification ci-dessus :

1. Glissez `Utsushi.app` dans le dossier Applications, puis ouvrez-la : macOS refuse.
2. Ouvrez Reglages Systeme, Confidentialite et securite, puis « Ouvrir quand meme » en bas de la page.

Ne desactivez pas Gatekeeper pour tout le Mac.

## 4. Formats

- Video, decodee par macOS : H.264 dans des MP4, MOV, MKV et AVI ; HEVC dans des MOV et MKV (un MP4 en HEVC est refuse avec un message).
- Son : AAC (decode par macOS), AC-3, E-AC-3, MP3, FLAC, Vorbis et PCM. Une piste non prise en charge donne un avis, la video continue.
- Dans un AVI, les sons MP3 et AAC (brut avec sa configuration, ou ADTS) sont lus ; sinon la vidéo se joue sans son, avec un avis.
- **Pas encore de sous-titres** sur macOS.
- **Vitesse de lecture** : de 0,5x a 2x le son suit la vitesse sans changer de hauteur, avec environ 0,3 s de silence a chaque changement ; en dehors il est coupe et l'ecran le dit.
- L'utilisation de certains formats peut relever de brevets dans certains pays ; ce logiciel n'est pas un avis juridique.

## 5. Vie privee et donnees

- Aucune connexion reseau, aucune telemetrie, aucune mise a jour automatique.
- Reglages, reprise de lecture et recents : `~/Library/Application Support/Utsushi`. « Effacer l'historique » est dans les preferences.
- Desinstaller : mettez a la corbeille `Utsushi.app`, puis ce dossier si vous ne voulez rien garder.

## 6. Licences et sources

Utsushi est sous GPL-3.0-or-later ; Slint y est utilise sous GPL-3.0-only. Les sources de cette version (code, `Cargo.lock`, scripts de construction) sont sur la page de la release. Les licences des dependances sont dans `THIRD-PARTY-LICENSES`.
