# Notice macOS (Apple Silicon)

Utsushi `0.6.0-rc.1` pour les Mac Apple Silicon, pre-version non signee par Apple. Les nouveautes du son (egaliseur 5 bandes, comme Voix claires, Mode nuit, decalage audio/video et piste audio externe) et la fenetre « A propos » visent Windows seulement (la partie macOS suivra) ; le paquet macOS suit le meme numero de version et beneficie de la navigation par chapitres et de la capture d'image. Version minimale annoncee : macOS 15, **jamais essayee** ; essaye seulement sur macOS 27.

**A savoir**

- **Preferences et retour en arriere vers `0.5.0`** : `preferences.toml` reste en version 4. La `0.5.0` le relit tant qu'aucun des nouveaux reglages (reperes de chapitres desactives, dossier de capture choisi, ou egaliseur hors « Plat ») n'y est ecrit, et le refuse entierement (elle ne relit aucun reglage, mode prive compris, le laisse intact, demarre avec valeurs par defaut, mode prive desactive) si un fichier contenant ces cles est repris sous `0.5.0`. Gardez une copie de `preferences.toml` avant mise a jour si vous comptez revenir en `0.5.0`.
- **Non verifie** : ecoute reelle, compilation et execution locales sur macOS pour cette pre-version (verifiees par la CI macOS), changement de piste tres rapide, bref gel d'image, bip eventuel apres la derniere image, sortie Bluetooth, macOS 15.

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
- Dans un AVI, seul le son MP3 est lu ; sinon la video se joue sans son, avec un avis.
- **Pas encore de sous-titres** sur macOS.
- **Vitesse de lecture** : de 0,5x a 2x le son suit la vitesse sans changer de hauteur, avec environ 0,3 s de silence a chaque changement ; en dehors il est coupe et l'ecran le dit.
- L'utilisation de certains formats peut relever de brevets dans certains pays ; ce logiciel n'est pas un avis juridique.

## 5. Vie privee et donnees

- Aucune connexion reseau, aucune telemetrie, aucune mise a jour automatique.
- Reglages, reprise de lecture et recents : `~/Library/Application Support/Utsushi`. « Effacer l'historique » est dans les preferences.
- Desinstaller : mettez a la corbeille `Utsushi.app`, puis ce dossier si vous ne voulez rien garder.

## 6. Licences et sources

Utsushi est sous GPL-3.0-or-later ; Slint y est utilise sous GPL-3.0-only. Les sources de cette version (code, `Cargo.lock`, scripts de construction) sont sur la page de la release. Les licences des dependances sont dans `THIRD-PARTY-LICENSES`.
