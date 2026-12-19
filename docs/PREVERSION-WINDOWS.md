# Notice Windows (x64)

Cette archive est la **version 0.1.0** d'Utsushi pour **Windows 11 (64 bits)**.
**Windows 10 est non teste.**

## 1. Contenu du paquet

Le zip contient exactement huit fichiers qui doivent rester dans le meme dossier :

- `utsushi.exe` (lecteur principal)
- `utsushi-decode.exe` (module de decodage video confine)
- `utsushi-analyze-child.exe` (module d'analyse confine)
- `utsushi-audio.exe` (module de decodage audio confine)
- `LICENSE` (licence GPL-3.0-or-later)
- `README-PREVERSION.md` (cette notice ; nom de fichier historique conserve pour la serie 0.1.x, comme `docs/PREVERSION-WINDOWS.md` dans le depot)
- `THIRD-PARTY-LICENSES` (licences des dependances tierces)
- `Nettoyer-Utsushi.ps1` (nettoyage complet optionnel des donnees locales, profils et cles restantes)

## 2. Verifier l'integrite avant le premier lancement

Le fichier `SHA256SUMS` est publie a cote du zip sur la page GitHub Releases. Avant d'ouvrir l'archive ou `utsushi.exe`, calculez l'empreinte SHA-256 :

Avec PowerShell :

```powershell
Get-FileHash .\utsushi-0.1.0-windows-x64.zip -Algorithm SHA256
```

Ou avec `certutil` :

```cmd
certutil -hashfile utsushi-0.1.0-windows-x64.zip SHA256
```

Comparez la valeur obtenue avec la ligne correspondante dans `SHA256SUMS`. Vous pouvez aussi verifier l'attestation de provenance GitHub avec `gh attestation verify`.

> **Si l'empreinte ne correspond pas : ne lancez pas le fichier.** Supprimez l'archive et signalez l'anomalie en prive selon `SECURITY.md` sur le depot `GabrielFotoPoto/utsushi`.

## 3. Avertissement Windows SmartScreen (binaire non signe)

Pour cette version, les executables **ne sont pas signes** (decision explicite du projet). Au premier lancement, Windows SmartScreen affiche donc un ecran bleu :

- Titre : **« Windows a protege votre ordinateur »**
- Cliquez sur **« Informations complementaires »**
- Cliquez ensuite sur **« Executer quand meme »**

Ne faites cette action qu'apres avoir verifie l'empreinte SHA-256 (section 2) sur un fichier telecharge depuis la page officielle des releases du depot.

## 4. Confinement Windows et bouton « Autoriser ce dossier »

Par securite, les modules d'analyse, de decodage video et de decodage audio tournent dans des profils Windows AppContainer isoles (aucun repli non confine).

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

- **Codecs fournis par le systeme** : les codecs H.264, HEVC et AAC sont fournis par le systeme Windows (HEVC : extension du Microsoft Store a installer soi-meme) ; Utsushi n'en embarque aucun.
- **Decodage audio en Rust** : `symphonia` 0.6.1 (licence MPL-2.0) decode PCM, FLAC, Vorbis et MP3. Le decodage AAC (fourni par Windows) est limite a deux canaux (stereo).
- **Formats pris en charge** : video H.264 (MP4, AVI, MOV, MKV) et HEVC (MOV, MKV, si l'extension HEVC Microsoft est installee) ; audio PCM, FLAC, Vorbis, MP3 et AAC stereo.
- **Formats refuses avec message** (jamais de silence) : audio AC-3, E-AC-3, Opus, ALAC et AAC multicanal ; tout autre codec video (AV1, VP9, MPEG-2, VC-1, etc.).

L'utilisation de certains formats peut relever de brevets dans certains pays ; ce logiciel n'est pas un avis juridique. Utsushi n'affirme aucune certification ni partenariat.

## 6. Licences et sources correspondantes

- Utsushi est distribue sous licence **GNU General Public License v3.0 ou ulterieure (`GPL-3.0-or-later`)**, voir `LICENSE`.
- Slint 1.19.1 est propose sous « GPL-3.0-only OU licences Slint » : **le binaire distribue est sous `GPL-3.0-only` pour Slint**.
- Le fichier `THIRD-PARTY-LICENSES` liste chaque dependance, sa version et sa licence ; les sources de Symphonia (MPL-2.0) sont disponibles avec la release.
- Les sources exactes correspondant a cette version (code, `Cargo.lock`, `.cargo/config.toml`, workflows et scripts de construction) sont disponibles au meme endroit sur la page de la release.

## 7. Limites connues et vie privee

- **Perte du GPU en lecture (TDR)** : une reinitialisation du pilote graphique pendant la lecture n'est pas recuperee automatiquement ; la lecture s'arrete avec un message lisible et rouvrir le fichier recree le rendu sans fermer le lecteur.
- **Systeme** : Windows 11 64 bits officiellement ; Windows 10 non teste ; prerequis sur un poste neuf sans Visual Studio (runtime Visual C++) non encore verifie sur machine vierge.
- **Vie privee** : aucune connexion reseau n'est ouverte par Utsushi, aucune telemetrie, aucun chemin de fichier ni donnee personnelle dans les journaux.
- **Desinstallation** : supprimez simplement le dossier extrait. Les preferences locales eventuelles se trouvent dans `%LOCALAPPDATA%\Utsushi` (effacables depuis les Preferences du lecteur, par `Nettoyer-Utsushi.ps1` ou en supprimant ce dossier).

## 8. Nettoyage complet des donnees

Le script `Nettoyer-Utsushi.ps1` est fourni dans le zip et installe a cote d'`utsushi.exe`. A la fin de la desinstallation, une case **decochee par defaut** propose de le lancer. Il lit le dossier local par le dossier connu Windows (pas par la variable `LOCALAPPDATA`), affiche d'abord toutes les cibles existantes, puis demande de taper `o` pour confirmer ; toute autre reponse annule sans rien modifier. Il revalide les cibles et les liens avant de retirer quoi que ce soit. Le script n'etant pas signe, la commande ci-dessous passe `-ExecutionPolicy Bypass` pour ce seul processus. Pour voir la liste sans rien supprimer :

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Nettoyer-Utsushi.ps1 -WhatIf
```

Retirez `-WhatIf` pour lancer le nettoyage apres confirmation. Les fichiers de donnees et le dossier `%LOCALAPPDATA%\Utsushi` vide partent a la Corbeille quand elle est disponible sur le volume ; si elle ne l'est pas, le script affiche que la suppression sera **definitive** et demande de taper `SUPPRIMER` (toute autre reponse annule sans rien retirer). Les trois profils AppContainer sont retires par `DeleteAppContainerProfile` ; les cles HKCU propres a Utsushi sont retirees sans jamais supprimer les cles partagees `.ext` ni `UserChoice`. Un fichier etranger dans le dossier de donnees est signale et conserve. Le script refuse si Utsushi est ouvert, si un chemin est un lien ou sort de `%LOCALAPPDATA%`, et ne demande aucun droit administrateur, n'accede pas au reseau et n'ecrit aucun journal.
