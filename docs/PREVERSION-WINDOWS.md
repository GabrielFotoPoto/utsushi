# Notice Windows (x64)

Cette release fournit Utsushi pour **Windows 11 (64 bits)** sous deux formes : l'installateur `utsushi-<version>-windows-x64-setup.exe` (installation par utilisateur, sans droits administrateur) et l'archive portable `utsushi-<version>-windows-x64.zip`, ou `<version>` vaut par exemple `0.5.0`.
**Windows 10 est non teste.**

**A savoir**

- **Version `0.5.0`** : version finale (reprend le code de la `0.5.0-rc.3`). Les nouveautes du son de cette version visent Windows seulement (la partie macOS suivra ; le paquet macOS suit le meme numero de version). Depuis la `0.4.0` : decalage audio/video reglable a la volee, piste audio dans un fichier separe, Voix claires (5.1/7.1), Mode nuit, limiteur vraie crete en 5.1/7.1 (pics les plus forts environ 1 dB plus bas que dans la `0.4.0`, meme reglages coupes), debut des videos d'un dossier reglable des 1 s et saisissable au clavier, correctif de securite sur une forme de chemin reseau (`\\.\UNC\...`) pour les sous-titres externes, ouverture nettement plus rapide des films MKV volumineux, affichage quasi immediat des sous-titres sur les films MKV tres longs, relance de la piste cochee apres panne du son et arret propre de la lecture en cours lors d'une ouverture refusee ; le detail est dans le journal des changements. Paquet macOS decrit dans `docs/PREVERSION-MACOS.md` ; aucun paquet Linux.
- **Preferences, debuts de dossier et retour en arriere vers `0.4.0`** : `preferences.toml` reste en version 4. Tant qu'aucun des nouveaux reglages du son (Voix claires, renfort des voix, Mode nuit, force du mode nuit, pas du decalage audio) n'est enregistre hors valeur par defaut, la `0.4.0` relit le fichier sans erreur. Des qu'un de ces reglages est ecrit, la `0.4.0` refuse tout le fichier (cle inconnue) : elle ne relit aucun reglage, mode prive compris, le laisse intact sans l'ecraser, demarre avec ses valeurs par defaut (mode prive desactive) et n'ecrit rien tant que vous ne demandez pas de le remplacer. De meme, si vous reglez un debut de dossier sous 5 s, une version anterieure rejette `intro.dat` en entier et perd tous les debuts de dossier. Gardez une copie de `preferences.toml` et `intro.dat` avant mise a jour si vous comptez revenir en `0.4.0`.
- **Non verifie** : ecoute reelle (dont 5.1/7.1, Voix claires, Mode nuit et sortie Bluetooth), partage reseau SMB reel (lecteur monte et lien ou jonction locale vers un partage), prise de focus clavier au premier plan en session interactive Windows, retour en `0.4.0` sur un binaire reel (verifie par lecture du code), scripts installeur / nettoyage / release Windows, essais manuels ignores, Windows 10, macOS 15.

## 1. Contenu du paquet

Le zip portable contient exactement huit fichiers qui doivent rester dans le meme dossier :

- `utsushi.exe` (lecteur principal)
- `utsushi-decode.exe` (module de decodage video confine)
- `utsushi-analyze-child.exe` (module d'analyse confine)
- `utsushi-audio.exe` (module de decodage audio confine)
- `LICENSE` (licence GPL-3.0-or-later)
- `README-PREVERSION.md` (cette notice ; nom de fichier historique conserve pour la serie 0.1.x, comme `docs/PREVERSION-WINDOWS.md` dans le depot)
- `THIRD-PARTY-LICENSES` (licences des dependances tierces)
- `Nettoyer-Utsushi.ps1` (nettoyage complet optionnel des donnees locales, profils et cles restantes)

L'installateur installe les memes huit fichiers dans `%LOCALAPPDATA%\Programs\Utsushi` (ou un autre dossier utilisateur choisi), avec un raccourci du menu Demarrer et une entree de desinstallation ; il ajoute aussi ses propres fichiers de desinstallation (`unins000.*`).

## 2. Verifier l'integrite avant le premier lancement

Le fichier `SHA256SUMS` est publie a cote du zip et de l'installateur sur la page GitHub Releases. Il contient les empreintes du zip, de l'installateur et des quatre executables, une par ligne au format `<sha256>  <nom>`. Avant d'ouvrir l'archive, l'installateur ou `utsushi.exe`, calculez l'empreinte SHA-256 du fichier telecharge :

Avec PowerShell :

```powershell
Get-FileHash .\utsushi-<version>-windows-x64-setup.exe -Algorithm SHA256
Get-FileHash .\utsushi-<version>-windows-x64.zip -Algorithm SHA256
```

Ou avec `certutil` :

```cmd
certutil -hashfile utsushi-<version>-windows-x64-setup.exe SHA256
certutil -hashfile utsushi-<version>-windows-x64.zip SHA256
```

Comparez la valeur obtenue avec la ligne correspondante dans `SHA256SUMS`. Vous pouvez aussi verifier l'attestation de provenance GitHub avec `gh attestation verify`.

> **Si l'empreinte ne correspond pas : ne lancez pas le fichier.** Supprimez le fichier telecharge et signalez l'anomalie en prive selon `SECURITY.md` sur le depot `GabrielFotoPoto/utsushi`.

## 3. Avertissement Windows SmartScreen (binaire non signe)

Pour cette version, les executables et l'installateur **ne sont pas signes** (decision explicite du projet, aucun certificat paye ; la demande SignPath Foundation si eligible n'a pas encore abouti). Au premier lancement de l'installateur ou du lecteur, Windows SmartScreen affiche donc un ecran bleu :

- Titre : **« Windows a protege votre ordinateur »**
- Cliquez sur **« Informations complementaires »**
- Cliquez ensuite sur **« Executer quand meme »**

Ne faites cette action qu'apres avoir verifie l'empreinte SHA-256 (section 2) sur un fichier telecharge depuis la page officielle des releases du depot. Ce controle vaut pour l'installateur comme pour le zip portable.

## 4. Confinement Windows et bouton « Autoriser ce dossier »

Par securite, les modules d'analyse, de decodage video et de decodage audio tournent dans des profils Windows AppContainer isoles (aucun repli non confine).

- Avec l'installateur, le droit de lecture et d'execution direct pour `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) est pose sur les quatre executables pendant l'installation ; Utsushi demarre directement sans question supplementaire.
- Si vous extrayez le zip dans `Program Files`, Windows accorde d'office les droits necessaires : Utsushi demarre directement sans question.
- Si vous extrayez le zip dans `Telechargements`, `Bureau` ou `Documents`, Windows n'accorde pas par defaut le droit de lecture et d'execution a `ALL APPLICATION PACKAGES` (`S-1-15-2-1`). Au premier fichier ouvert, Utsushi affiche **« Utsushi ne peut pas demarrer depuis ce dossier »** et propose le bouton **« Autoriser ce dossier »**.
- Sur votre clic explicite, Utsushi ajoute uniquement un droit de lecture et d'execution sans heritage pour `S-1-15-2-1` sur ses quatre executables (sans modifier les droits du dossier parent, des sous-dossiers ni d'aucun autre fichier), puis relance la lecture confinee.
- Si vous refusez, rien n'est modifie : vous pouvez deplacer le dossier dans `Program Files` ou autoriser manuellement les quatre executables avec `icacls` :

```powershell
foreach ($exe in @('utsushi.exe','utsushi-decode.exe','utsushi-analyze-child.exe','utsushi-audio.exe')) {
    icacls ".\$exe" /grant "*S-1-15-2-1:(RX)"
}
```

Note : la reparation automatique refuse par securite les liens symboliques, jonctions, chemins rediriges, lecteurs reseau, racines de disque et dossiers systeme.

## 5. Codecs, formats pris en charge et formats refuses

- **Codecs fournis par le systeme** : les codecs H.264, HEVC (8 bits et Main 10 4:2:0 SDR BT.709 en P010) et AAC-LC (mono, stereo et 5.1) sont fournis par le systeme Windows (HEVC : extension du Microsoft Store a installer soi-meme) ; Utsushi n'en embarque aucun.
- **Decodage audio en Rust** : `symphonia` 0.6.1 (licence MPL-2.0) decode PCM, FLAC, Vorbis et MP3 (mono, stereo, 5.1 et 7.1) ; `oxideav-ac3` 0.0.13 et `oxideav-core` 0.1.44 (licence MIT, forks miroirs epingles) decodent AC-3 et E-AC-3 (Dolby Digital et Digital Plus, stereo, 5.1 et 7.1 ; coeur 5.1 pour Atmos) dans MKV et MP4. Les flux 5.1 et 7.1 sont ramenes en stereo par downmix ITU-R BS.775.
- **Formats pris en charge** : video H.264 8 bits (MP4, AVI, MOV, MKV), HEVC 8 bits ou Main 10 4:2:0 SDR (MOV, MKV, si l'extension HEVC Microsoft est installee) et MPEG-4 Part 2 Xvid/DivX 8 bits (AVI, y compris OpenDML multi-segments, via `Mpeg4s Decoder MFT` fourni par Windows) ; audio PCM, FLAC, Vorbis, MP3, AC-3, E-AC-3 (en conteneur MKV/MP4) et AAC-LC (mono, stereo, 5.1).
- **Formats refuses avec message** (jamais de silence) : audio Opus, ALAC, AAC 7.1, AAC en PCE, HE-AAC multicanal, AC-3 brut hors conteneur et dispositions a 3, 4, 5 ou 7 canaux ; video MP4 HEVC, H.264 10 bits, HEVC 12 bits / 4:2:2 / 4:4:4, HDR10/BT.2020 et tout autre codec (AV1, VP9, MPEG-2, VC-1, etc.).

L'utilisation de certains formats peut relever de brevets dans certains pays ; ce logiciel n'est pas un avis juridique. Utsushi n'affirme aucune certification ni partenariat.

## 6. Licences et sources correspondantes

- Utsushi est distribue sous licence **GNU General Public License v3.0 ou ulterieure (`GPL-3.0-or-later`)**, voir `LICENSE`.
- Slint 1.19.1 est propose sous « GPL-3.0-only OU licences Slint » : **le binaire distribue est sous `GPL-3.0-only` pour Slint**.
- Le fichier `THIRD-PARTY-LICENSES` liste chaque dependance, sa version et sa licence ; les sources de Symphonia (MPL-2.0) sont disponibles avec la release.
- Les sources exactes correspondant a cette version (code, `Cargo.lock`, `.cargo/config.toml`, workflows et scripts de construction) sont disponibles au meme endroit sur la page de la release.

## 7. Limites connues et vie privee

- **Vitesse de lecture** : de 0,5x a 2x le son suit la vitesse sans changer de hauteur, avec environ 0,3 s de silence a chaque changement ; en dehors il est coupe et l'ecran le dit.
- **Sous-titres** : texte simple seulement ; les sous-titres en image (PGS, VobSub) ne sont pas affiches.
- **Perte du GPU en lecture (TDR)** : apres une reinitialisation du pilote graphique, la lecture reprend au meme endroit, au plus 2 fois par minute ; au-dela, elle s'arrete avec un message lisible et rouvrir le fichier recree le rendu sans fermer le lecteur. Verifie par une perte simulee, pas avec un vrai pilote reinitialise.
- **Systeme** : Windows 11 64 bits officiellement ; Windows 10 non teste ; prerequis sur un poste neuf sans Visual Studio (runtime Visual C++) non encore verifie sur machine vierge.
- **Vie privee** : aucune connexion reseau n'est ouverte par Utsushi, aucune telemetrie, aucun chemin de fichier ni donnee personnelle dans les journaux.
- **Desinstallation** : avec l'installateur, utilisez Parametres > Applications ou le raccourci de desinstallation du menu Demarrer : les fichiers, raccourci, entree de desinstallation et cles propres a Utsushi sont retires ; les donnees locales restent conservees par defaut et une case decochee par defaut propose de lancer `Nettoyer-Utsushi.ps1`. Avec le zip portable, supprimez simplement le dossier extrait. Les preferences locales eventuelles se trouvent dans `%LOCALAPPDATA%\Utsushi` (effacables depuis les Preferences du lecteur, par `Nettoyer-Utsushi.ps1` ou en supprimant ce dossier).
- **Mises a jour** : un nouvel installateur ou un nouveau zip s'installe manuellement ; Utsushi ne fait aucune mise a jour automatique et n'ouvre aucune connexion reseau.

## 8. Installer avec l'installateur ou le zip portable

Les deux formats contiennent les memes quatre executables et `Nettoyer-Utsushi.ps1`.

- **Installateur** : lancez `utsushi-<version>-windows-x64-setup.exe` apres avoir verifie son empreinte SHA-256. Il ne demande aucun droit administrateur et installe par utilisateur dans `%LOCALAPPDATA%\Programs\Utsushi` (dossier modifiable dans l'assistant). Il cree un raccourci dans le menu Demarrer, une entree de desinstallation et declare Utsushi comme lecteur possible dans « Ouvrir avec » pour `.mp4`, `.mov`, `.mkv` et `.avi` uniquement ; il ne change jamais le lecteur par defaut a votre place. A la fin de la desinstallation, une case decochee par defaut propose de lancer `Nettoyer-Utsushi.ps1`.
- **Zip portable** : extrayez les huit fichiers dans un dossier dedie et lancez `utsushi.exe`. Le zip n'ecrit aucune cle d'association ; a la suppression, effacez le dossier et, si besoin, lancez `Nettoyer-Utsushi.ps1`.
- **SmartScreen et empreintes** : l'installateur et les executables ne sont pas signes ; SmartScreen avertit au premier lancement. Verifiez toujours l'empreinte SHA-256 du fichier telecharge avec `SHA256SUMS` (section 2) avant de l'ouvrir ou de le lancer ; si elle differe, ne lancez pas le fichier et signalez-le selon `SECURITY.md`.

## 9. Nettoyage complet des donnees

Le script `Nettoyer-Utsushi.ps1` est fourni dans le zip et installe a cote d'`utsushi.exe`. A la fin de la desinstallation, une case **decochee par defaut** propose de le lancer. Il lit le dossier local par le dossier connu Windows (pas par la variable `LOCALAPPDATA`), affiche d'abord toutes les cibles existantes, puis demande de taper `o` pour confirmer ; toute autre reponse annule sans rien modifier. Il revalide les cibles et les liens avant de retirer quoi que ce soit. Le script n'etant pas signe, la commande ci-dessous passe `-ExecutionPolicy Bypass` pour ce seul processus. Pour voir la liste sans rien supprimer :

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Nettoyer-Utsushi.ps1 -WhatIf
```

Retirez `-WhatIf` pour lancer le nettoyage apres confirmation. Les fichiers de donnees et le dossier `%LOCALAPPDATA%\Utsushi` vide partent a la Corbeille quand elle est disponible sur le volume ; si elle ne l'est pas, le script affiche que la suppression sera **definitive** et demande de taper `SUPPRIMER` (toute autre reponse annule sans rien retirer). Les trois profils AppContainer sont retires par `DeleteAppContainerProfile` ; les cles HKCU propres a Utsushi sont retirees sans jamais supprimer les cles partagees `.ext` ni `UserChoice`. Un fichier etranger dans le dossier de donnees est signale et conserve. Le script refuse si Utsushi est ouvert, si un chemin est un lien ou sort de `%LOCALAPPDATA%`, et ne demande aucun droit administrateur, n'accede pas au reseau et n'ecrit aucun journal.
