# Lot 4 : installeur Windows et associations de fichiers (cadrage, issue #80)

Statut : proposition de cadrage, documentation seule, aucun code. Origine : `docs/COMPARAISON-MPC-HC.md` (inspiration fonctionnelle seulement, aucun code repris, GPL) et issue #80. Méthode : `docs/METHODE.md`. Toute affirmation sur Windows renvoie aux sources de la dernière section.

Décisions de l'utilisateur du 2026-12-18 intégrées : D1 à D7 tranchées (recommandations retenues) et D5 amendée avec un script de nettoyage complet proposé après désinstallation.

## 1. Intention et dépendances

### Intention

Fournir un installeur Windows par utilisateur, sans droits administrateur, qui installe les quatre exécutables côte à côte et déclare Utsushi comme lecteur possible dans « Ouvrir avec » et les capacités Windows (RegisteredApplications, ProgIDs) pour les seules extensions lisibles. Le double clic sur un fichier associé ouvre Utsushi, en réutilisant l'instance unique existante. L'installation ne modifie jamais l'association par défaut : seul l'utilisateur choisit dans Windows. La désinstallation retire toutes les clés et valeurs de registre créées par l'installeur. Le zip portable reste publié.

### Instance unique (lot 2, dépendance de #80) : faite

- L'issue #64 est **fermée** (2026-12-14). Le comportement est livré et documenté : `docs/INSTANCE-UNIQUE.md:1-3` ; `CHANGELOG.md:84` ; `docs/LOT-2.md:205` (C50 à C56, D13).
- Le second lancement `utsushi.exe fichier` passe par `Channel::for_current_user()` et transmet la `Command` de C42 (`crates/utsushi-app/src/main.rs:24-47`) ; l'instance reçoit par `App::open_from_instance`, qui suit le même chemin `open_path` / `checked_path` que le clavier (`crates/utsushi-app/src/app.rs:791-801`, `:820-829`).
- Seule la **vérification d'un lancement par association de fichier** reste explicitement non vérifiée (`docs/INSTANCE-UNIQUE.md:88`) : elle devient un critère du lot (section 4), pas une réimplémentation.
- Limite déjà connue et hors lot : un processus du même compte et de même niveau peut émettre une commande valide ; c'est le même pouvoir que lancer `utsushi.exe fichier` (`docs/INSTANCE-UNIQUE.md:15`, `:72`).

### Signature du code : état et options

État actuel :

- `v0.1.0` est publiée **non signée** ; décision de l'utilisateur du 2026-12-16 : pas de signature pour cette version (`docs/LOT-PREVERSION-WINDOWS.md:3`). L'avertissement SmartScreen est documenté dans `docs/PREVERSION-WINDOWS.md:38-46`.
- La menace 10 du modèle (`docs/MODELE-MENACE.md:55`) prévoit la signature avant la version publique (SignPath pour l'open source ou équivalent, issue #20, toujours ouverte). `docs/CADRAGE.md:263` propose SignPath à évaluer.
- SmartScreen évalue la réputation de l'éditeur (fichier signé, certificat connu) et du hachage du fichier. Non signé : avertissement « Windows a protégé votre PC » et réputation à reconstruire à chaque version ; signé : le nom de l'éditeur s'affiche mais un nouvel éditeur peut encore avertir le temps que la réputation s'accumule ; un certificat EV ne contourne plus SmartScreen ; Smart App Control (Windows 11) peut bloquer un fichier non signé [S3].
- Un installeur non signé subit donc le même avertissement que le zip ; signer l'installeur et les quatre exe ne supprime pas tout avertissement au départ mais évite de repartir de zéro à chaque version [S3].

Options classées (aucune décision prise ici) :

| Option | Coût | Points vérifiés | Points à vérifier / limites |
|---|---|---|---|
| **SignPath Foundation** (open source) | 0 EUR + mise en place CI et politique de signature | Gratuit pour un projet OSS actif, déjà publié et documenté ; licence OSI sans double licence commerciale (GPL-3.0-or-later compatible) ; le certificat est émis au nom de SignPath Foundation, qui est donc l'éditeur affiché ; politiques, rôles, MFA et approbation manuelle par release exigés [S14] | Éligibilité d'un installeur publié pour la première fois non vérifiée ; friction et dépendance à un service tiers ; accord utilisateur requis |
| **Azure Artifact Signing** (ex-Trusted Signing) | 9,99 USD/mois + validation d'identité [S3] | Service recommandé par Microsoft pour la distribution hors Store ; intégration CI sans jeton matériel [S3][S4] | Développeur individuel limité aux États-Unis et au Canada ; hors de là, certificat OV d'une AC à 300-500 USD/an [S4] ; avertissement SmartScreen initial malgré tout [S3] |
| **Certificat OV ou EV auprès d'une AC** | 300-500 USD/an [S4] | Fonctionne en CI avec jeton/HSM selon l'AC ; EV n'apporte plus de contournement SmartScreen [S3] | Coût, gestion de clé privée et de jeton, rétention/renouvellement ; EV déconseillé pour le seul SmartScreen [S3] |
| **Rester non signé** | 0 EUR | Aucune dépendance ni secret | Avertissement SmartScreen sur l'installeur et les exe ; Smart App Control peut bloquer ; réputation refaite à chaque version [S3] ; **MSIX impossible** [S9] |

Recommandation : ne pas acheter de certificat EV pour SmartScreen ; demander l'avis de l'utilisateur sur SignPath Foundation (coût nul, si le projet est éligible) avant de publier l'installeur. Si la décision reste « non signé », l'installeur et la notice reprennent l'avertissement SmartScreen et la vérification SHA-256.

## 2. Format d'installeur : alternatives classées et coût

### Contraintes communes

- **Installation par utilisateur sans droits administrateur** : aucune écriture dans `HKLM`, aucun service, aucun manifeste d'élévation ; fichiers dans un dossier utilisateur, registre dans `HKCU`.
- **Désinstallation propre** : retrait exact des clés et valeurs créées, du raccourci et de l'entrée de désinstallation ; ne jamais toucher aux clés d'un autre lecteur ni à l'association par défaut choisie par l'utilisateur.
- **Confinement des fils** : le principal cherche ses trois fils à côté de lui (`crates/utsushi-app/src/app.rs:156-160`) ; les fils tournent en AppContainer sans capacité avec job object (`crates/utsushi-process/src/launch.rs:5`, `:33-34`, `:440`, `:451` ; `docs/PROCESSUS.md:72-80`). Les mesures montrent que `Program Files` donne `RX` à `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) mais que `Téléchargements`, `Bureau`, `Documents` et `LocalAppData\Programs` ne le donnent pas (`docs/MESURES-DROITS-CONFINEMENT.md`). Or l'installation sans administration se fait par défaut sous `%LOCALAPPDATA%\Programs` [S6]. **Conséquence : une installation par utilisateur sous `%LOCALAPPDATA%\Programs` ne permet pas le confinement sans ajouter le droit de lecture/exécution aux quatre exe, comme le fait déjà le bouton « Autoriser ce dossier »** (`crates/utsushi-process/src/acl_repair.rs:4-25`, `:46` ; `crates/utsushi-ui/ui/texts.slint:161`, `:188`). Le mécanisme existe et est testé (`docs/LOT-PREVERSION-WINDOWS.md`, V2), mais son application par l'installeur est une décision T2 (section 4).
- **Signature** : indépendante du format pour Inno Setup et MSI, obligatoire pour MSIX hors Store [S9].
- **Mises à jour** : aucune mise à jour automatique ni vérification réseau (C18, zéro réseau, `docs/MODELE-MENACE.md:52`) ; remplacement manuel par un nouvel installeur.
- **Aucune télémétrie** : ni l'installeur ni l'application n'émettent de donnée ; aucun chemin de fichier dans les journaux.
- **Nouvelle dépendance** : l'outil de construction de l'installeur est une nouvelle dépendance à approuver par l'utilisateur, même s'il n'est pas livré dans le produit.

### Alternatives classées

| Rang | Format | Sans admin | Désinstallation | Confinement (AppContainer, job objects) | Signature | Mises à jour | Licence et maintenance | Coût estimé (non mesuré) |
|---|---|---|---|---|---|---|---|---|
| **1** | **Inno Setup, installation par utilisateur** | Oui : `PrivilegesRequired=lowest`, mode non administratif, registre et désinstallation dans `HKCU` [S6] | Oui : section `[Registry]` et désinstalleur ; retrait scripté et vérifié | Compatible : fichiers dans `%LOCALAPPDATA%\Programs` ; ajouter le droit `(RX)` direct sur les quatre exe (T2) ou laisser le bouton existant | Facultative, gérée par l'outil ; l'installeur non signé avertit SmartScreen | Manuelle par nouvel installeur ; pas de réseau | Licence Inno Setup : usage libre y compris commercial, conditions de conservation ; l'éditeur demande l'achat d'une licence aux utilisateurs commerciaux [S5] ; actif (7.1.1 / 6.7.4, octobre 2026) [S16] | 3,5 à 5 j (dont script de nettoyage et essais) |
| **2** | **MSI (WiX)** | Oui, paquet double usage : `ALLUSERS=2` et `MSIINSTALLPERUSER=1`, Windows Installer 5, registre redirigé vers `HKCU`, ICE105 [S7] | Oui, tables MSI et `RemoveRegistry` [S7] | Compatible en théorie ; même droit `(RX)` à poser sur les quatre exe sous `%LOCALAPPDATA%\Programs` | Facultative ; MSI non signé : éditeur inconnu | Manuelle par nouveau MSI | Licence MS-RL [S8] ; outillage WiX (.NET) et base MSI, effort d'apprentissage | 5 à 8 j |
| **3** | **MSIX** | Oui pour l'installation par utilisateur, mais exige un paquet **signé** par un certificat de confiance de l'appareil [S9] | Oui : le paquet et ses écritures virtuelles sont retirés par Windows [S10] | **Non établi** : paquet installé par utilisateur sous `WindowsApps`, fichiers en lecture seule et verrouillés, écriture dans le paquet interdite [S10] ; l'application principale doit être en confiance totale (mediumIL), le tube nommé reste dans l'espace global [S11] ; le lancement de fils AppContainer avec job object depuis un paquet, la lisibilité des exe pour `S-1-15-2-1` et la réparation ACL sur `WindowsApps` ne sont pas documentés et doivent être éprouvés (le correctif refuse les dossiers système, `acl_repair.rs:10-12`) | **Obligatoire** hors Store (certificat de confiance sur l'appareil ; auto-signé = certificat à installer avec droits administrateur sur le poste de test) [S4][S9] | Par App Installer `.appinstaller` : vérification réseau à chaque contrôle [S13] ; à désactiver pour rester sans réseau, sinon remplacement manuel du `.msix` | Manifeste étendu (identité, `FileTypeAssociation`) [S12] ; outillage SDK Windows/Visual Studio ; signature payante ou SignPath | 5 à 8 j + signature |
| **4** | **Enregistrement par utilisateur depuis l'application** | Oui (écrit `HKCU`) | **Non satisfait seul** : supprimer le dossier du zip laisse les clés de registre orphelines ; il faudrait un bouton « Retirer les associations » que personne n'exécute avant de supprimer le dossier | Le dossier utilisateur garde le problème `(RX)` (bouton existant) | Facultative | Manuelle (application) | Aucun nouvel outil | 1,5 à 2,5 j, pour un résultat moins propre |

### Pourquoi Inno Setup est recommandé

- C'est le seul candidat qui satisfait **simultanément** : installation par utilisateur sans UAC [S6], écriture et retrait maîtrisés des clés `HKCU` de l'installeur, exécution sous `%LOCALAPPDATA%\Programs` compatible avec le confinement moyennant le droit `(RX)` direct sur les quatre exe (ou le bouton existant), et aucune obligation de signature. Il produit un exécutable d'installation unique, sans service ni runtime.
- Licence : le texte autorise l'usage, y compris commercial, avec conservation des mentions et sans réutilisation abusive de l'origine [S5] ; le site demande aux utilisateurs commerciaux d'acheter une licence [S16]. Utsushi est un projet GPL-3.0-or-later ; l'outil n'est pas lié au binaire livré. **C'est une dépendance d'outillage nouvelle : accord de l'utilisateur requis.**
- Mises à jour : nouvelle version = nouvel installeur, vérification de fermeture de l'instance ouverte avant remplacement (l'instance unique et les job objects tuent les fils avec le principal). Aucun réseau.
- Le coût de l'option 1 inclut le script de nettoyage et ses essais (environ +1 j, non mesuré) ; l'estimation initiale était de 2,5 à 3,5 j.

### MSIX : ce que la documentation vérifie et ce qui reste à éprouver

- MSIX hors Store impose une signature par un certificat de confiance de l'appareil ; l'auto-signature exige de faire confiance au certificat sur chaque poste (étape administrateur) [S4][S9]. C'est bloquant tant que la signature n'est pas décidée.
- Un paquet MSIX s'installe par utilisateur sous `C:\Program Files\WindowsApps\<package_full_name>`, fichiers en lecture seule et verrouillés par le système [S10]. Un paquet en **confiance totale** tourne en mediumIL (pas AppContainer) et crée ses objets nommés dans l'espace global, donc le tube nommé de l'instance unique n'est pas isolé par le paquet [S11]. Les extensions de manifeste `windows.fileTypeAssociation` déclarant les extensions font apparaître l'application dans « Ouvrir avec » [S12].
- AppContainer est le mécanisme d'isolation par processus, utilisable pour une application empaquetée (UWP ou MSIX configurée en AppContainer) comme pour une application non empaquetée [S15]. Utsushi doit garder le processus principal en confiance totale (fenêtre, fichiers, lancement des fils) ; seuls les trois fils sont en AppContainer.
- **Job objects et fils AppContainer** : ni la documentation MSIX ni celle des objets nommés ne documentent une incompatibilité pour un paquet en confiance totale ; en revanche, lancer un fils sous un profil AppContainer créé explicitement depuis un paquet MSIX, vérifier ses droits `S-1-15-2-1` sous `WindowsApps`, et modifier une ACL dans `WindowsApps` (interdit) ne sont pas couverts. **Compatibilité non établie sans prototype sur Windows 11 neuf.**
- Mises à jour automatiques : elles passent par un fichier `.appinstaller` hébergé et des contrôles réseau (`HoursBetweenUpdateChecks`, `UpdateURI`, etc.) [S13]. Pour respecter l'absence de réseau, ne pas les configurer ; mise à jour manuelle par un nouveau `.msix` signé.
- Désinstallation : le paquet et les écritures virtuellement capturées sont retirés [S10] ; le comportement exact des données `%LOCALAPPDATA%\Utsushi` en confiance totale reste à vérifier.

## 3. Associations de fichiers

### Règle d'or : jamais d'association par défaut modifiée

Depuis Windows 8, le choix par défaut est stocké sous `UserChoice` (`HKCU\Software\Microsoft\Windows\Shell\Associations\...`) avec un hachage par utilisateur et par application ; sans hachage valide, Windows ignore la valeur écrite [S2]. La documentation Microsoft rappelle que le choix de l'application par défaut doit venir de l'utilisateur et qu'une application ne doit jamais reprendre un défaut sans le demander [S1] ; les API `SetAppAsDefault*` sont dépréciées depuis Windows 8 [S1].

En conséquence, le lot 4 se limite à :

1. déclarer Utsushi comme **candidat** (« Ouvrir avec » et liste des applications par défaut) ;
2. enregistrer ses propres ProgIDs et capacités ;
3. laisser l'utilisateur choisir dans Windows (clic droit « Ouvrir avec » puis « Toujours utiliser cette application », ou Réglages > Applications > Applications par défaut). Aucune valeur de `UserChoice` n'est lue, écrite ni supprimée par l'installeur, l'application ou le désinstalleur.

### Clés et valeurs (HKCU uniquement)

- **Seules les extensions réellement lisibles** : `.mp4`, `.mov`, `.mkv`, `.avi` (`crates/utsushi-app/src/formats.rs:33-52`, `playable: true`). Ne pas déclarer les extensions seulement reconnues par la sonde mais non lisibles (`.webm`, `.ogv`, `.m4v`, `.ts`, `.m2ts`, `.m4a`, `.mka`, `.flac`, `.wav`, `.ogg`, `.oga`, `.mp3`) tant que `playable` reste faux. La liste de l'installeur doit correspondre à `FORMATS` filtré sur `playable`, vérifié par un test.
- **Un ProgID par extension** sous `HKCU\Software\Classes\Utsushi.Media.<ext>` (par exemple `Utsushi.Media.mp4`), avec :
  - `DefaultIcon` = `<dossier>\utsushi.exe,0` ;
  - `shell\open\command` = `"<dossier>\utsushi.exe" -- "%1"` en `REG_SZ` (pas `REG_EXPAND_SZ`, pour que les `%` d'un nom de fichier ne soient pas développés comme variables) ;
  - la valeur par défaut du ProgID décrit le type (« Vidéo MP4 », etc. ; textes fr/en à fixer avec l'interface, C104).
  Le `--` de C42 force l'interprétation du chemin comme fichier, même s'il commence par `-` (`docs/LOT-1.md:104` ; `crates/utsushi-ui/src/cmdline.rs:60-96`). Aucun autre verbe que `open`, aucun `cmd.exe`, aucun `start`, aucune extension shell.
- **Capacités** : `HKCU\Software\Utsushi\Capabilities` avec `ApplicationName`, `ApplicationDescription` et `FileAssociations` (`.mp4` = `Utsushi.Media.mp4`, etc.) ; `HKCU\Software\RegisteredApplications`, valeur `Utsushi` = `Software\Utsushi\Capabilities`. La documentation Default Programs indique que le chemin des capacités peut être sous `HKCU` ou `HKLM` [S1]. Après écriture ou retrait, appeler `SHChangeNotify(SHCNE_ASSOCCHANGED, ...)` [S1].
- **« Ouvrir avec »** : selon le résultat sur un Windows 11 neuf, ajouter uniquement, si nécessaire, la valeur de notre ProgID sous `HKCU\Software\Classes\.<ext>\OpenWithProgids` (ajout additif, sans toucher la valeur par défaut de l'extension ni `UserChoice`) ; ne retirer à la désinstallation que cette valeur. Le comportement exact de Windows 11 (liste « Ouvrir avec », Réglages) est **non vérifié** : la page Default Programs est antérieure aux changements de Windows 10 [S1], d'où un critère d'essai sur poste vierge.

### Chemin reçu au double clic : entrée non fiable

- Le shell lance `utsushi.exe -- "<chemin>"`. Le parseur de ligne de commande refuse une option inconnue ou répétée, deux fichiers, un chemin vide ou de plus de 32 767 unités UTF-16, avec code 2, sans fenêtre et sans écrire le chemin (`crates/utsushi-ui/src/cmdline.rs:11-12`, `:60-96` ; C42, C29).
- Le chemin reçu par association suit le même chemin que le clavier ou le glisser-déposer : `open_path` applique `checked_path` (`crates/utsushi-app/src/app.rs:791-801`), et le canal de l'instance unique décode strictement un chemin absolu UTF-16 sans NUL, de 32 767 unités au plus (`docs/INSTANCE-UNIQUE.md:21-29`). Le format est détecté par la signature d'en-tête, jamais par la seule extension (CF1). Le chemin n'est ni journalisé ni transmis aux fils (C14, C29).
- Risques propres à l'association : mauvais guillemetage de `%1`, chemin contenant `&`, `%`, des espaces, des caractères unicode ou commençant par `-`, lancement par un intermédiaire de coquille. La commande `-- "%1"` et les tests avec des noms `ZZ-TEST-*` couvrent ces cas. Le chemin reste une entrée non fiable au sens de `docs/MODELE-MENACE.md:23` ; rien dans le lot ne doit lui donner plus de droits que l'ouverture par dialogue ou glisser-déposer.

### Désinstallation

Retirer exactement les valeurs et clés créées par l'installeur (`Utsushi.Media.<ext>`, `HKCU\Software\RegisteredApplications\Utsushi`, `HKCU\Software\Utsushi\Capabilities`, éventuelle valeur `OpenWithProgids`), uniquement si elles désignent encore Utsushi. Ne **jamais** supprimer les clés partagées `.ext` ni `.ext\OpenWithProgids`, même vides : sur un profil vierge, l'installeur crée ces clés et la désinstallation les laisse vides, sans aucune valeur Utsushi. Inno Setup inscrit ses entrées `[Registry]` dans son désinstalleur ; un test compare un instantané récursif complet du registre avant installation et après chaque désinstallation, avec un cas dédié aux clés absentes avant installation (elles existent vides après désinstallation) et un cas aux clés préexistantes vides (elles restent présentes et vides). Les données `%LOCALAPPDATA%\Utsushi` (préférences, récents, reprise) ne sont pas des clés d'association : elles restent conservées par défaut à la désinstallation (D5) et le script de nettoyage ci-dessous propose de tout retirer sur confirmation.

### Nettoyage complet proposé après désinstallation (D5)

Solution retenue : un script PowerShell `Nettoyer-Utsushi.ps1`, livré dans le zip portable et à côté de l'installeur dans la release, et installé dans le dossier de l'application. À la fin de la désinstallation, le désinstalleur propose de le lancer par une case **décochée par défaut** ; s'il est accepté, le désinstalleur exécute une copie temporaire du script (extraite avant le retrait des fichiers) puis la retire. Le script reste aussi exécutable à la main depuis la release ou le zip ; il affiche toujours la liste complète des cibles et demande une confirmation explicite avant toute suppression. Alternative écartée en une ligne : une case du désinstalleur qui exécute le nettoyage directement en Pascal, sans script séparé (moins vérifiable, non testable seule et non réutilisable).

Ce que le code écrit réellement (identifié par lecture) et que le script doit retirer :

- **Données locales** dans `%LOCALAPPDATA%\Utsushi\` (`crates/utsushi-store/src/store.rs:61-68`, noms fixes `store.rs:19-26` ; `docs/DONNEES-LOCALES.md`, section Fichiers) : `preferences.toml`, `resume.dat`, `resume.key`, `recent.dat`, `exclusions.dat`, `intro.dat`, `utsushi.log`, `utsushi.log.1` (`crates/utsushi-store/src/journal.rs:12-13`) et les temporaires `preferences.toml.tmp`, `resume.dat.tmp`, `resume.key.tmp`, `recent.dat.tmp`, `exclusions.dat.tmp`, `intro.dat.tmp` (`crates/utsushi-store/src/fsio.rs:41-54`). C'est la liste de `OWNED_FILES` et de ses `.tmp` (`store.rs:26`, `:657-666`). Un fichier étranger dans ce dossier n'est **jamais** supprimé : il est signalé et le dossier n'est retiré que s'il est vide après le nettoyage (même règle que `erase_everything`).
- **Profils AppContainer** : l'application crée trois profils persistants, `utsushi.analyze`, `utsushi.decode` et `utsushi.audio` (`crates/utsushi-process/src/appcontainer.rs:45-49`, `:80-96`), sans jamais les supprimer (aucun appel à `DeleteAppContainerProfile` dans le code). Windows stocke leurs données sous `%LOCALAPPDATA%\Packages\<profil>\AC` et `AC\Temp` (`appcontainer.rs:216-240` ; `docs/PROCESSUS.md:79`). Le script supprime les trois profils par l'API Windows `DeleteAppContainerProfile` (appelée par P/Invoke `userenv.dll` depuis PowerShell), qui retire le profil de l'utilisateur courant ; elle exige que les poignées du profil soient fermées et, en cas d'échec, doit être rappelée (le statut peut rester indéterminé) [S17]. Le script vérifie ensuite l'absence des dossiers `Packages\<profil>` et signale tout résidu.
- **Registre HKCU** : uniquement les clés et valeurs qu'Utsushi a pu laisser, avec les mêmes règles que le désinstalleur : valeur `Utsushi` sous `HKCU\Software\RegisteredApplications` (si elle pointe vers `Software\Utsushi\Capabilities`), `HKCU\Software\Utsushi\Capabilities` (et `HKCU\Software\Utsushi` s'il devient vide), les quatre ProgID `HKCU\Software\Classes\Utsushi.Media.mp4`, `.mov`, `.mkv`, `.avi`, et la seule valeur de notre ProgID sous `HKCU\Software\Classes\.<ext>\OpenWithProgids` pour ces quatre extensions ; ne jamais supprimer les clés partagées `.ext` ni `OpenWithProgids`, même vides, ni une valeur d'un autre lecteur. Jamais de `HKLM`, jamais `UserChoice`, jamais les clés d'un autre lecteur. Les mappages de registre des profils AppContainer sont retirés par `DeleteAppContainerProfile` [S17].
- **Non retiré par le script** : la liste « Documents récents » de Windows (l'Explorateur peut l'alimenter avant Utsushi, `docs/DONNEES-LOCALES.md`, section Dossiers exclus, limite 4), les fichiers des autres applications, les dossiers de profil d'autres utilisateurs. Le désinstalleur retire lui-même le raccourci, l'entrée de désinstallation et le dossier d'installation.

Garde-fous du script :

- **Périmètre fermé** : aucun paramètre de chemin libre ; le dossier local est lu par le dossier connu Windows (`[Environment]::GetFolderPath('LocalApplicationData')`), jamais par la variable d'environnement `LOCALAPPDATA` ; seuls `%LOCALAPPDATA%\Utsushi` et `%LOCALAPPDATA%\Packages\utsushi.analyze`, `utsushi.decode`, `utsushi.audio` sont des cibles de fichiers, plus les clés HKCU listées. Dossier local absent, relatif ou introuvable : refus. Tout chemin résolu hors de ces racines, ou passant par une jonction, un lien symbolique ou un point d'analyse, est refusé avant toute suppression ; les cibles et les liens sont revalidés juste après la confirmation, avant de retirer quoi que ce soit.
- **Confirmation** : le script dresse d'abord la liste des cibles existantes (fichiers, profils, clés et valeurs) et la montre à l'utilisateur ; il ne supprime rien sans une réponse explicite affirmative (`o`), la réponse par défaut étant non. Un refus laisse tout intact et sort avec un code non nul. Les appels à `DeleteAppContainerProfile` sont isolés derrière `Invoke-DeleteAppContainerProfile` ; l'essai remplace cette fonction, le dossier local et la détection de la Corbeille par des doubles par dot-source dans un processus de test, sans variable d'environnement ni option exploitable en production, et n'appelle jamais l'API réelle de profils.
- **Application fermée** : si `utsushi.exe`, `utsushi-decode.exe`, `utsushi-analyze-child.exe` ou `utsushi-audio.exe` tourne, le script refuse et demande de fermer Utsushi ; il ne tue aucun processus. Fichier verrouillé ou échec d'une suppression : message avec le chemin concerné, arrêt sans forcer, code non nul, état restant affiché.
- **Corbeille** : avant toute suppression de fichier ou de dossier, le script vérifie que la Corbeille est disponible sur le volume (`SHQueryRecycleBin` et politique `NoRecycleFiles`) ; si elle l'est, les fichiers et le dossier de données vide y sont envoyés (API shell de recyclage via `Microsoft.VisualBasic.FileIO.FileSystem`) et l'affichage le dit ; si elle ne l'est pas, le script affiche que la suppression sera **définitive** et demande une confirmation explicite distincte `SUPPRIMER` (toute autre réponse annule sans rien retirer, ni fichier, ni profil, ni clé). En cas d'échec d'une suppression, la suppression permanente n'est pas silencieuse : la cible est signalée et laissée en place. Les clés de registre et les profils AppContainer ne passent pas par la Corbeille (suppression directe, API Windows pour les profils) [S17].
- **Sans privilège ni réseau** : le script s'exécute avec les droits de l'utilisateur courant, ne demande aucun UAC, n'écrit ni ne lit le réseau, n'écrit aucun journal ; il n'affiche que les cibles à supprimer, à l'utilisateur lui-même.

## 4. Hors périmètre, critères, alternatives, sécurité et décisions

### Hors périmètre

- Mise en œuvre (code, script Inno, workflow de release modifié) : livrée par les parties (a) à (d) ; ce document reste le cadrage de référence.
- Achat, souscription ou configuration d'un service de signature ; signature des binaires existants.
- Association par défaut automatisée, écriture de `UserChoice`, politique de groupe ou fichier XML d'associations par défaut.
- Mises à jour automatiques, vérification de mise à jour, télémétrie.
- Autres verbes de menu contextuel, vignettes, gestionnaires de propriétés, extensions shell, protocoles.
- Extensions audio seules et formats reconnus mais non lisibles tant qu'ils ne sont pas `playable`.
- Installation par machine dans `Program Files`, MSI/MSIX de production, macOS et Linux.
- Modification des préférences, des récents ou du modèle de menace hors de l'ajout de l'association (le modèle sera relu à la mise en œuvre).

### Critères GIVEN / WHEN / THEN

- **L4-1 (installation par utilisateur)** GIVEN un compte Windows 11 standard WHEN l'utilisateur lance l'installeur et l'installe THEN aucun UAC ni droit administrateur n'est demandé, aucun fichier ni clé n'est écrit dans `Program Files`, `HKLM` ou un service, les quatre exe sont dans le dossier utilisateur choisi (par défaut `%LOCALAPPDATA%\Programs\Utsushi`), et le confinement est utilisable soit par le droit `(RX)` posé sur les quatre exe (L4-8), soit par le bouton existant (L4-9).
- **L4-2 (désinstallation propre)** GIVEN Utsushi installé WHEN l'utilisateur désinstalle THEN un instantané du registre montre que toutes les clés et valeurs propres à Utsushi ont disparu (ProgIDs `Utsushi.Media.*`, valeur `Utsushi.Media.<ext>` dans `OpenWithProgids`, capacités, valeur `RegisteredApplications`) ; les clés partagées `.ext` et `.ext\OpenWithProgids` ne sont jamais supprimées et peuvent rester vides (sur un profil vierge, elles existent vides après désinstallation, sans aucune valeur Utsushi), le raccourci et l'entrée de désinstallation sont retirés, les quatre exe et leurs fichiers sont supprimés, les données locales sont conservées par défaut et une réinstallation fonctionne sans doublon ni orphelin.
- **L4-3 (aucun changement du défaut)** GIVEN un Windows 11 où un autre lecteur est le lecteur par défaut des `.mp4`, `.mov`, `.mkv`, `.avi` WHEN l'installeur s'exécute ou l'application démarre THEN les clés `UserChoice` et les associations par défaut sont identiques avant et après, aucun appel à une API de définition par défaut n'est fait, et Utsushi apparaît seulement comme candidat dans « Ouvrir avec » et dans les capacités (RegisteredApplications, ProgIDs).
- **L4-4 (extensions déclarées)** GIVEN le contenu du registre après installation WHEN on liste les ProgIDs et `FileAssociations` d'Utsushi THEN les extensions sont exactement celles de `FORMATS` avec `playable: true` (`.mp4`, `.mov`, `.mkv`, `.avi`), sans extension audio ou reconnue mais non lisible ; GIVEN une modification de `FORMATS` WHEN le test de correspondance s'exécute THEN il échoue si la liste de l'installeur n'est pas mise à jour.
- **L4-5 (double clic nominal)** GIVEN l'installation avec association enregistrée et un fichier `ZZ-TEST-clip.mp4` (idem `.mov`, `.mkv`, `.avi`) WHEN l'utilisateur double-clique le fichier dans l'Explorateur THEN Utsushi s'ouvre et lit le fichier ; GIVEN une instance Utsushi déjà ouverte WHEN un second double-clic a lieu THEN le fichier s'ouvre dans cette instance, sa fenêtre passe au premier plan (si Windows l'accorde), le second processus sort avec le code 0 en moins de 2 s, et le fichier n'est ouvert qu'une fois.
- **L4-6 (erreur et sécurité, nom de fichier hostile)** GIVEN un fichier de test nommé `ZZ-TEST--fullscreen & 100%.mp4` (et des variantes commençant par `-`, avec espaces, `&`, `%`, unicode) WHEN il est ouvert par l'association THEN le nom est reçu après `--` comme un fichier, aucune option n'est activée, aucun intermédiaire de coquille n'est lancé, le lecteur affiche son erreur sans le chemin si le fichier est illisible, et le chemin n'apparaît ni dans le journal ni dans un message. GIVEN un chemin de plus de 32 767 unités UTF-16 ou vide WHEN la commande est analysée THEN code 2, aucune fenêtre, aucun chemin affiché.
- **L4-7 (erreur, désinstallation après changement d'utilisateur)** GIVEN l'utilisateur a choisi un autre lecteur par défaut ou une autre application a modifié les clés voisines WHEN Utsushi est désinstallé THEN le désinstalleur ne supprime que ses propres valeurs et clés, laisse le choix de l'utilisateur et les clés des autres lecteurs intactes.
- **L4-8 (sécurité T2, si l'installeur pose le droit)** GIVEN une installation neuve WHEN on compare les ACL avant et après l'ajout du droit THEN chacun des quatre exe gagne exactement une entrée `(RX)` directe sans héritage pour `S-1-15-2-1`, les droits existants sont inchangés, le dossier parent et les autres fichiers ne sont pas touchés, et l'accès effectif des quatre exe est revérifié ; GIVEN un échec partiel WHEN l'installation se termine THEN l'état est restauré et un message clair est affiché sans laisser un dossier à moitié installé.
- **L4-9 (alternative si le droit reste au bouton existant)** GIVEN une installation sans droit `(RX)` sur les exe WHEN l'utilisateur double-clique un fichier THEN le message « Utsushi ne peut pas démarrer depuis ce dossier » propose « Autoriser ce dossier » ; après accord la lecture démarre, après refus rien n'est modifié. Ce critère est le repli si la décision D3 refuse que l'installeur touche aux ACL.
- **L4-10 (vie privée et réseau)** GIVEN installation, double-clic, lecture puis désinstallation et nettoyage WHEN on surveille les tables TCP/UDP des processus de l'installeur, du désinstalleur, du script de nettoyage et des quatre processus Utsushi THEN aucune connexion réseau n'est ouverte et aucune télémétrie n'est émise ; aucun chemin de fichier n'apparaît dans un journal applicatif, un message d'erreur de l'application ou un fichier créé par l'installeur (le script de nettoyage affiche ses cibles à l'utilisateur lui-même, jamais dans un journal) ; les données de test sont fictives (`ZZ-TEST-*`).
- **L4-11 (mise à jour par nouvel installeur)** GIVEN Utsushi ouvert WHEN l'utilisateur lance l'installeur d'une version suivante THEN l'installeur détecte l'instance ouverte, demande ou attend sa fermeture sans tuer de force un travail en cours, remplace les fichiers, conserve l'association et ne crée pas de doublon dans le registre ; les fils sont arrêtés avec le principal (job objects).
- **L4-12 (interface Windows 11, vérification manuelle sur poste vierge)** GIVEN un Windows 11 neuf WHEN on clique droit sur un fichier `.mp4` THEN Utsushi figure dans « Ouvrir avec » et dans Réglages > Applications > Applications par défaut, avec ses quatre extensions ; l'utilisateur peut le choisir comme défaut ; l'installation ne l'a pas choisi à sa place. Vérification manuelle convenue, non automatisable en CI.
- **L4-13 (zip portable inchangé)** GIVEN le zip portable extrait sans installeur WHEN on lit un fichier avec `utsushi.exe` THEN aucun accès au registre d'association n'est effectué, « Autoriser ce dossier » fonctionne comme avant, et la désinstallation reste la suppression du dossier.
- **L4-14 (script de nettoyage, cas nominal et proposition)** GIVEN Utsushi installé puis utilisé (préférences, reprise, récents, exclusions, journal et temporaires éventuels dans `%LOCALAPPDATA%\Utsushi`, trois profils AppContainer et clés d'association restantes) WHEN la désinstallation se termine THEN la proposition de lancer `Nettoyer-Utsushi.ps1` est décochée par défaut ; GIVEN l'utilisateur l'accepte ou lance le script puis répond `o` à la confirmation THEN la liste affichée contient chaque cible existante, les fichiers listés sont envoyés à la Corbeille quand elle est disponible (sinon voir L4-19), les trois profils sont supprimés par `DeleteAppContainerProfile` (un code de profil déjà absent est traité sans erreur, un échec après réessai signale « profil laissé ») et retirés de `%LOCALAPPDATA%\Packages`, les clés et valeurs HKCU listées sont retirées, le dossier `%LOCALAPPDATA%\Utsushi` est retiré s'il est vide, aucun autre fichier ni clé n'est touché, et le script sort avec 0 sans droits administrateur ni réseau.
- **L4-15 (refus de la confirmation)** GIVEN le script a affiché la liste des cibles WHEN l'utilisateur répond non (ou n'appuie pas sur Entrée pour confirmer) THEN aucun fichier, profil ni clé n'est supprimé, l'état est identique avant et après, le script le dit et sort avec un code non nul.
- **L4-16 (erreur, dossier absent)** GIVEN `%LOCALAPPDATA%\Utsushi` n'existe pas (ou plus) WHEN le script s'exécute THEN il le dit sans erreur, nettoie le cas échéant les profils et clés HKCU restants, et sort avec 0 s'il ne reste rien ; GIVEN tout est déjà propre WHEN le script s'exécute THEN message « rien à nettoyer », aucune erreur.
- **L4-17 (erreur, fichier verrouillé ou application ouverte)** GIVEN un fichier cible est tenu ouvert par un autre processus ou un processus Utsushi tourne WHEN le nettoyage est demandé THEN aucun processus n'est tué ; avec un processus Utsushi ouvert, le script refuse avant toute suppression ; avec un fichier verrouillé, il signale le chemin en échec, laisse la cible, ne prétend pas avoir fini et sort avec un code non nul.
- **L4-18 (erreur, chemin hors Utsushi ou lien)** GIVEN `%LOCALAPPDATA%\Utsushi` ou un dossier `Packages\utsushi.<role>` est remplacé par une jonction ou un lien symbolique vers un dossier de test extérieur, ou `%LOCALAPPDATA%` est absent ou relatif, ou un fichier étranger est placé dans `%LOCALAPPDATA%\Utsushi` WHEN le script s'exécute THEN il refuse le lien ou le chemin hors périmètre avant toute suppression, aucun fichier du dossier extérieur n'est supprimé, le fichier étranger n'est pas supprimé et il est signalé ; la clé `.ext\OpenWithProgids` garde les valeurs des autres lecteurs et `UserChoice` reste identique.
- **L4-19 (registre et Corbeille)** GIVEN les clés HKCU d'association et un autre lecteur partagent `HKCU\Software\Classes\.mp4\OpenWithProgids` WHEN le script nettoie THEN seule la valeur `Utsushi.Media.mp4` est retirée, l'autre valeur et `UserChoice` sont inchangées, aucune clé `HKLM` n'est lue ni modifiée, et les clés `.mp4`, `.mov`, `.mkv`, `.avi` avec leur `OpenWithProgids` existent toujours après le nettoyage, même vides ; GIVEN un fichier de données ordinaire WHEN il est supprimé par le script avec la Corbeille disponible THEN il se retrouve dans la Corbeille ; GIVEN la Corbeille indisponible sur le volume WHEN le script nettoie THEN il affiche que la suppression sera définitive et ne retire rien sans une confirmation distincte `SUPPRIMER` (non par défaut), puis supprime définitivement si elle est donnée, sans prétendre passer par la Corbeille.
- **Vérification de la partie (c)** : `scripts/tests/nettoyage.essai.ps1` lance le script par un lanceur qui le dot-source et remplace `Get-LocalAppDataRoot` (dossier `ZZ-TEST-*` temporaire), `Test-RecycleBinAvailable` et `Invoke-DeleteAppContainerProfile` par des doubles enregistrant les appels, sans appeler l'API réelle de profils ; ce mécanisme d'essai n'est pas exploitable en production et le dossier local de production reste lu par `GetFolderPath`. L'essai sauvegarde et restaure le registre par `reg export`/`reg import` (sans effacement de clé partagée au `finally`), couvre le cas nominal, `-WhatIf`, le refus `n` ou vide, le profil vierge, l'absence d'installation, le fichier verrouillé, le processus Utsushi ouvert, les jonctions de données ou de profil, le dossier local absent ou relatif, le fichier étranger conservé, les clés partagées présentes même vides, les codes de retour des profils (succès, profil absent, échec avec profil laissé), la Corbeille indisponible simulée (refus puis `SUPPRIMER` en suppression définitive) et la revalidation après confirmation (lien apparu) ; le cas nominal vérifie les fichiers présents dans la Corbeille par les paires `$R`/`$I` du dossier `$Recycle.Bin` de l'utilisateur courant (le nom d'affichage Shell n'est pas fiable pour `utsushi.log` sur le runner). Il vérifie aussi la présence du script dans l'installeur et le zip. La suppression réelle de profils AppContainer existants par l'API réelle et la case interactive du désinstalleur restent non vérifiées par l'essai automatisé.
- **L4-20 (partie d, chaîne de release unifiée)** GIVEN un tag `vX.Y.Z` ou `vX.Y.Z-rc.N` accepté par P5 WHEN le job `build` s'exécute THEN l'installateur Inno Setup est construit en CI depuis `target-build-1\release`, le même dossier que le zip portable (mêmes quatre exécutables, tous deux contenant `Nettoyer-Utsushi.ps1`), les noms sont stables `utsushi-<version>-windows-x64-setup.exe` et `utsushi-<version>-windows-x64.zip`, et `SHA256SUMS` contient une ligne stable `<sha256 minuscule>  <nom>` pour le zip, l'installateur et les quatre exécutables.
- **L4-21 (partie d, actifs et provenance)** GIVEN le job `build` réussi WHEN les jobs `attest` et `draft-release` s'exécutent THEN chacun vérifie que `dist/` contient exactement le zip, l'installateur et `SHA256SUMS` (aucun fichier supplémentaire), puis que leurs empreintes correspondent aux sorties de `build` avant d'attester ou de créer le brouillon ; l'upload des artefacts et l'attestation utilisent les chemins exacts issus des sorties de `build`, sans joker ; le brouillon joint le zip, l'installateur et `SHA256SUMS`, avec `--verify-tag` pour refuser un tag disparu, reste en brouillon et aucun tag n'est créé automatiquement.
- **L4-22 (partie d, cas d'erreur)** GIVEN l'installeur manquant, vide ou de nom inattendu, l'échec d'Inno Setup, l'absence de `Nettoyer-Utsushi.ps1`, ou une empreinte du zip, de l'installateur ou de `SHA256SUMS` divergente entre `build` et `attest` ou `draft-release`, WHEN la chaîne s'exécute THEN le job concerné échoue avant l'attestation ou la création du brouillon et aucune release n'est créée ou complétée ; GIVEN un tag invalide, hors `main` ou sans CI verte sur le SHA exact THEN le refus P5 existant s'applique avant toute construction.
- **L4-23 (partie d, notice et signature)** GIVEN la release, `docs/PREVERSION-WINDOWS.md` et `README.md` WHEN l'utilisateur lit THEN ils expliquent l'installateur et le zip portable, l'installation par utilisateur sans droits administrateur, la désinstallation, le nettoyage optionnel, l'avertissement SmartScreen pour l'installateur comme pour le lecteur, la vérification SHA-256 de chaque fichier téléchargé avec `SHA256SUMS` et le cas d'empreinte divergente (ne pas lancer, signaler) ; GIVEN SignPath Foundation n'est pas obtenu THEN aucun secret ni outil de signature n'est ajouté au workflow et les binaires restent non signés avec la notice SmartScreen, conformément à D4 et sans certificat payé.
- **L4-24 (partie d, permissions et actions)** GIVEN `.github/workflows/release.yml` WHEN on le relit THEN `permissions` par défaut est `contents: read`, `contents: write` n'apparaît que dans le job `draft-release`, `id-token: write` et `attestations: write` seulement dans `attest`, toutes les actions sont épinglées par un SHA de 40 caractères, aucun secret n'est ajouté, le workflow ne publie jamais la release (brouillon seulement) et `draft-release` passe `--verify-tag` à `gh release create`.
- **L4-32 (icône de l'installeur, correctif après l'essai de la 0.2.0-rc.1)** GIVEN l'installeur `utsushi-<version>-windows-x64-setup.exe` compilé par `scripts/build-installer.ps1` WHEN l'utilisateur le voit dans l'Explorateur, le lance ou le désinstalle depuis « Applications installées » THEN l'icône est celle de `utsushi.exe` (`assets/icone/utsushi.ico`, sans copie) et non l'icône par défaut d'Inno Setup, via `SetupIconFile={#IconFile}` (chemin transmis par `scripts/build-installer.ps1` dans `UTSUSHI_ICON_FILE`, valable pour tout emplacement du `.iss`, y compris les copies temporaires des essais) et `UninstallDisplayIcon={app}\utsushi.exe` ; GIVEN `SetupIconFile` qui ne vient pas de `UTSUSHI_ICON_FILE`, ou `build-installer.ps1` dont l'icône par défaut n'est pas `assets/icone/utsushi.ico` ou manque WHEN `scripts/tests/installeur.essai.ps1` s'exécute THEN il signale un échec (code de sortie non nul), et GIVEN l'installeur compilé THEN l'icône 32x32 extraite du `.exe` est identique pixel pour pixel à celle de `utsushi.ico`.
- **Vérification de la partie (d)** : essais locaux exécutables (`scripts/tests/release.essai.ps1`, isolés sous `%TEMP%` et nettoyés) : construction locale de l'installeur et du zip depuis les mêmes exécutables, `SHA256SUMS` à six lignes vérifié, contenu du zip, refus réels de l'omission de `-InstallerFile` sans `-PortableOnly`, de la combinaison `-PortableOnly -InstallerFile`, d'un installateur vide, d'un nom en mauvaise casse, d'un installateur manquant ou mal nommé, d'un installateur hors de `OutDir`, d'une jonction parente, d'un échec réel d'ISCC via un `.iss` invalide, des versions `0.1.0-beta.1`, `0.1.0-RC.1` et avec saut de ligne final (package et build), acceptation d'un `-OutDir` avec séparateur final, et détection d'une altération d'un octet contre `SHA256SUMS`. Contrôles statiques du YAML seulement (jobs Linux `attest`/`draft-release` non exécutés sur GitHub Actions) : chemins exacts sans joker dans upload/attest, contrôle de la liste exacte des trois fichiers dans `dist/` sans lien symbolique, `--verify-tag`, permissions minimales, pins SHA, absence de secrets, et refus de tag ou d'empreinte dans ces jobs.

### Alternatives écartées

- **Installer dans `Program Files` par machine** : exige l'élévation, contraire à l'objectif sans administrateur ; garde son intérêt pour une future option administrateur, hors lot.
- **Enregistrement des associations uniquement par l'application** : clés orphelines si le dossier est supprimé, pas de désinstalleur, et fait sortir le zip portable de son absence d'écriture de registre.
- **Nettoyage exécuté directement par une case du désinstalleur en code Pascal, sans script séparé** : moins vérifiable, non testable seul et non réutilisable ; préféré le script PowerShell proposé.
- **Écrire `UserChoice` ou le hachage, modifier l'association par défaut** : bloqué par Windows et contraire à la règle produit [S2][S1].
- **GPO ou XML `DefaultAssociationsConfiguration`** : domaine et administrateur requis, choix de l'utilisateur contourné [S1][S2].
- **MSIX avec certificat auto-signé** : impose de faire confiance au certificat sur chaque poste avec droits administrateur, et le comportement du confinement n'est pas établi [S4][S10].
- **MSI/WiX pour ce lot** : outillage plus lourd (base MSI, ICE, .NET) pour le même résultat ; à reconsidérer si un déploiement d'entreprise est demandé.
- **Mises à jour automatiques App Installer ou dossier en ligne** : réseau, contraire à C18 [S13].
- **Déclarer toutes les extensions reconnues par la sonde** : promet des formats non lisibles et détourne l'utilisateur vers des erreurs.
- **Extension shell, vignettes, verbes autres que `open`** : hors périmètre de #80.
- **Inscrire `HKLM` pour apparaître pour tous les utilisateurs** : écriture machine, élargit des droits et mélange les désinstallations par utilisateur.
- **Désinstalleur qui supprime les clés de l'extension `.ext` sans contrôle** : peut casser un autre lecteur ; retire uniquement les valeurs d'Utsushi.

### Sécurité et vie privée

Cinq questions RGPD pour les associations et l'installeur :

| Question | Réponse |
|---|---|
| Quelle donnée ? | Les clés de registre d'associations (extensions, ProgIDs, capacités) et le chemin du fichier ouvert, en transit. Aucune autre donnée personnelle. |
| Pourquoi ? | Faire apparaître Utsushi dans « Ouvrir avec » et ouvrir un fichier par double clic. |
| Qui la voit ? | L'utilisateur local et Explorer (registre `HKCU`) ; le chemin est vu par l'instance Utsushi destinataire comme pour un lancement manuel ; aucun journal, aucun réseau. |
| Combien de temps ? | Les clés vivent tant qu'Utsushi est installé ; le chemin n'est pas stocké par l'association (il suit les règles existantes de récents et de reprise, effaçables). |
| Comment effacer ? | Désinstallation : retrait des clés créées (L4-2) ; données locales, profils AppContainer et clés restantes : script `Nettoyer-Utsushi.ps1` proposé en fin de désinstallation (L4-14 à L4-19), ou « Effacer toutes les données » dans les Préférences pour la session en cours. |

Points de sécurité :

- **Modification d'ACL (T2)** : si l'installeur pose `(RX)` pour `S-1-15-2-1`, il reprend les règles strictes de V2 (quatre exe seulement, sans héritage, poignées sans suivi de liens, vérification effective, retour arrière). Niveau T2 : second avis requis. Sinon le bouton existant reste le seul chemin.
- **Installeur non signé** : SmartScreen avertit ; la notice doit expliquer la vérification SHA-256 et la provenance, comme pour le zip [S3]. Un installeur signé par SignPath Foundation s'affiche au nom de la Fondation [S14].
- **Dossier utilisateur modifiable par l'utilisateur** : une installation par utilisateur dans `%LOCALAPPDATA%\Programs` reste modifiable par un processus du même compte, comme le zip portable ; elle n'ajoute aucun privilège et n'échappe pas au modèle de menace (un attaquant déjà au niveau utilisateur peut déjà lancer `utsushi.exe`). Une installation par machine signée en MSIX serait verrouillée [S10], mais exige la signature.
- **Injection par le chemin** : guillemets autour de `%1`, `--` avant `%1`, `REG_SZ`, aucun intermédiaire de coquille ; voir L4-6.
- **Écriture registre limitée** : `HKCU` seulement, clés et valeurs exactes, jamais `UserChoice` ni `HKLM` ; un autre processus du compte peut modifier ces clés, mais il a déjà le même niveau de privilège (pas d'élévation).
- **Script de nettoyage** : exécuté sans élévation, périmètre fermé (chemins exacts, dossier local lu par `GetFolderPath`, refus des liens et des chemins hors racines), aucune suppression sans confirmation, revalidation juste après confirmation, Corbeille privilégiée avec confirmation `SUPPRIMER` si elle est indisponible, aucun réseau, aucun journal ; il manipule les mêmes données locales que l'application (récents et exclusions en clair) et les affiche seulement à l'utilisateur qui demande le nettoyage. Le script n'étant pas signé, Windows peut bloquer son exécution par la stratégie PowerShell ; la commande documentée et le désinstalleur passent `-ExecutionPolicy Bypass` pour ce seul processus dédié, et le désinstalleur le signale.
- **Données de test** : uniquement `ZZ-TEST-*` et noms fictifs, nettoyées après essai.

### Décisions de l'utilisateur (2026-12-18)

Toutes les recommandations sont retenues, avec D5 amendée : les données locales restent conservées par défaut à la désinstallation et un script de nettoyage complet est proposé à l'utilisateur.

| # | Décision | Recommandation retenue | Statut |
|---|---|---|---|
| **D1** | Format d'installeur : Inno Setup par utilisateur, MSI (WiX), MSIX ou application seule | **Inno Setup, installation par utilisateur sans admin** ; réévaluer MSIX seulement si la signature est décidée et après prototype du confinement | Décidé le 2026-12-18 |
| **D2** | Nouvelle dépendance d'outillage : Inno Setup | **Accepter** l'outil de construction (licence [S5], maintenance active [S16]), non livré dans le produit ; sans accord, seul l'enregistrement par l'application reste possible, avec des clés orphelines à la suppression du dossier | Décidé le 2026-12-18 |
| **D3** | Droit de lecture/exécution `S-1-15-2-1` sur les quatre exe : posé par l'installeur (T2) ou bouton existant au premier lancement | **Posé par l'installeur** (mêmes règles que V2, revue T2), seul moyen que « installer puis double-cliquer » lise le fichier sans clic supplémentaire ; repli : bouton existant (L4-9) | Décidé le 2026-12-18 |
| **D4** | Signature de l'installeur et des quatre exe : SignPath Foundation gratuit, Azure Artifact Signing / OV payant, ou rester non signé | **Demander SignPath Foundation si éligible** (coût nul) ; sinon rester non signé avec notice SmartScreen ; ne pas acheter d'EV pour SmartScreen [S3] | Décidé le 2026-12-18 |
| **D5** | Données locales `%LOCALAPPDATA%\Utsushi`, profils AppContainer et clés HKCU restantes à la désinstallation : conservées par défaut, et nettoyage complet proposé | **Conserver par défaut à la désinstallation ET fournir `Nettoyer-Utsushi.ps1`, proposé par une case décochée par défaut en fin de désinstallation** : liste les cibles, demande confirmation, envoie à la Corbeille quand c'est possible, supprime les profils AppContainer par `DeleteAppContainerProfile`, retire les clés HKCU restantes, sans droits administrateur ni réseau ; un fichier étranger dans le dossier de données n'est jamais supprimé | Décidé le 2026-12-18 |
| **D6** | Extensions déclarées : seulement les quatre lisibles, ou aussi les formats reconnus non lisibles | **Seulement `.mp4`, `.mov`, `.mkv`, `.avi`** (celles de `FORMATS` avec `playable: true`) ; les ajouter au fil des lots qui rendent un format lisible | Décidé le 2026-12-18 |
| **D7** | Mises à jour : nouvel installeur manuel, ou vérification/réseau | **Nouvel installeur manuel**, aucun réseau (C18) | Décidé le 2026-12-18 |

## Partie (e) winget

Décision de l'utilisateur du 2026-12-18 : publication sur `winget-pkgs`, `InstallerType: inno`, `Scope: user`, SHA256 de l'installeur de la release ; première soumission faite à la main avec `wingetcreate` pour la première version finale disposant d'un installeur ; automatisation ultérieure seulement si besoin ; le jeton GitHub nécessaire est créé par l'utilisateur lui-même, jamais par un bot. Cette partie est un cadrage : aucun manifeste, jeton ni PR winget-pkgs n'est créé dans ce lot.

### Identifiant de paquet

- `PackageIdentifier` : `Utsushi.Utsushi` (choix de l'utilisateur) ; `Publisher: Utsushi`, aligné sur `AppPublisher=Utsushi` (`installer/utsushi.iss:41`), pour que la fiche corresponde à l'entrée Ajout/Suppression de programmes (ARP) [S19].
- Dossier et fichiers attendus (casse exacte, manifeste multi-fichiers obligatoire) : `manifests/u/Utsushi/Utsushi/<version>/` avec `Utsushi.Utsushi.yaml` (version), `Utsushi.Utsushi.locale.en-US.yaml` (defaultLocale), `Utsushi.Utsushi.locale.fr-FR.yaml` (locale fr-FR en plus) et `Utsushi.Utsushi.installer.yaml` (installeur) [S18][S19].
- Avant la première soumission, vérifier `winget search Utsushi` et l'absence de PR ouverte sur winget-pkgs pour ce paquet [S18].

### Champs du manifeste (schéma 1.28.0)

Le schéma recommandé par le template de PR winget-pkgs est **1.28.0** (branche 1.x courante ; les manifestes singleton sont interdits dans le dépôt) [S18][S19]. Chaque fichier commence par l'en-tête `# yaml-language-server: $schema=...` de son type et porte `ManifestVersion: 1.28.0`. Les trois fichiers minimaux et le fichier locale fr-FR sont les suivants ; `<...>` marque une valeur à remplacer à la release.

Fichier version (`Utsushi.Utsushi.yaml`) :

```yaml
# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.1.28.0.schema.json
PackageIdentifier: Utsushi.Utsushi
PackageVersion: <version>
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.28.0
```

Fichier defaultLocale (`Utsushi.Utsushi.locale.en-US.yaml`) :

```yaml
# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.1.28.0.schema.json
PackageIdentifier: Utsushi.Utsushi
PackageVersion: <version>
PackageLocale: en-US
Publisher: Utsushi
PublisherUrl: https://github.com/GabrielFotoPoto/utsushi
PublisherSupportUrl: https://github.com/GabrielFotoPoto/utsushi/issues
PackageName: Utsushi
PackageUrl: https://github.com/GabrielFotoPoto/utsushi
License: GPL-3.0-or-later
LicenseUrl: https://github.com/GabrielFotoPoto/utsushi/blob/v<version>/LICENSE
ShortDescription: Video player written in Rust for MP4, MOV, MKV and AVI, with no telemetry or network.
Description: Utsushi plays MP4, MOV, MKV and AVI files in four confined processes, with no network socket and no telemetry.
Moniker: utsushi
Tags:
  - video
  - media-player
  - mp4
  - mkv
  - avi
  - rust
ReleaseNotesUrl: https://github.com/GabrielFotoPoto/utsushi/releases/tag/v<version>
ManifestType: defaultLocale
ManifestVersion: 1.28.0
```

Fichier locale fr-FR (`Utsushi.Utsushi.locale.fr-FR.yaml`) :

```yaml
# yaml-language-server: $schema=https://aka.ms/winget-manifest.locale.1.28.0.schema.json
PackageIdentifier: Utsushi.Utsushi
PackageVersion: <version>
PackageLocale: fr-FR
Publisher: Utsushi
PublisherUrl: https://github.com/GabrielFotoPoto/utsushi
PublisherSupportUrl: https://github.com/GabrielFotoPoto/utsushi/issues
PackageName: Utsushi
PackageUrl: https://github.com/GabrielFotoPoto/utsushi
License: GPL-3.0-or-later
LicenseUrl: https://github.com/GabrielFotoPoto/utsushi/blob/v<version>/LICENSE
ShortDescription: Lecteur vidéo écrit en Rust pour MP4, MOV, MKV et AVI, sans télémétrie ni réseau.
Description: Utsushi lit les fichiers MP4, MOV, MKV et AVI dans quatre processus confinés, sans socket réseau ni télémétrie.
Tags:
  - video
  - media-player
  - mp4
  - mkv
  - avi
  - rust
ReleaseNotesUrl: https://github.com/GabrielFotoPoto/utsushi/releases/tag/v<version>
ManifestType: locale
ManifestVersion: 1.28.0
```

Champs requis du defaultLocale : `PackageIdentifier`, `PackageVersion`, `PackageLocale`, `Publisher`, `PackageName`, `License`, `ShortDescription`, `ManifestType`, `ManifestVersion` [S19]. `License` vaut `GPL-3.0-or-later` (Cargo.toml) ; `LicenseUrl` vise la licence de la version publiée ; `ShortDescription` fait 3 à 256 caractères ; `Tags` accepte au plus 16 valeurs, en minuscules avec tirets [S19]. La locale par défaut est `en-US` (fichier `Utsushi.Utsushi.locale.en-US.yaml`) ; le fichier `Utsushi.Utsushi.locale.fr-FR.yaml` est un manifeste de locale supplémentaire (`ManifestType: locale`) avec au minimum `PackageIdentifier`, `PackageVersion`, `PackageLocale`, `ManifestType` et `ManifestVersion` [S19].

Fichier installer (`Utsushi.Utsushi.installer.yaml`) :

```yaml
# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.1.28.0.schema.json
PackageIdentifier: Utsushi.Utsushi
PackageVersion: <version>
InstallerType: inno
Scope: user
ElevationRequirement: elevationProhibited
MinimumOSVersion: 10.0.17763.0
Installers:
  - Architecture: x64
    InstallerUrl: https://github.com/GabrielFotoPoto/utsushi/releases/download/v<version>/utsushi-<version>-windows-x64-setup.exe
    InstallerSha256: <SHA256_64_HEX_MINUSCULE>
    InstallerSwitches:
      Silent: /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-
      SilentWithProgress: /SILENT /SUPPRESSMSGBOXES /NORESTART /SP-
      Upgrade: /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-
ManifestType: installer
ManifestVersion: 1.28.0
```

- `Architecture: x64` correspond aux binaires x64 installés (l'architecture décrit les binaires, pas seulement l'installeur) [S18] ; `InstallerType: inno` et `Scope: user` sont les valeurs décidées [S19]. `ElevationRequirement: elevationProhibited` est décidé pour refuser explicitement une installation depuis un contexte élevé, conformément à `PrivilegesRequired=lowest` (`installer/utsushi.iss:46`) et à `Scope: user` [S19].
- `InstallerUrl` est l'actif versionné de la release GitHub officielle. Le schéma du tag est `vX.Y.Z` ou `vX.Y.Z-rc.N` (`^v([0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?)$`, `.github/workflows/release.yml:71-74` ; première finale : `v<version>`) ; le nom de l'installeur est `utsushi-<version>-windows-x64-setup.exe` (`.github/workflows/release.yml:203,218` ; `scripts/package-windows.ps1:109`). Ne pas utiliser d'URL « latest », de redirection ou de miroir, sous peine d'échec de validation du domaine ou de hash [S20].
- `InstallerSha256` contient exactement 64 chiffres hexadécimaux en minuscules, alignés sur `SHA256SUMS` publié avec la release : lignes `<sha256 minuscule>  <nom>` avec deux espaces (`scripts/package-windows.ps1:218-226,239` ; `.github/workflows/release.yml:231-239,442`). Prendre la ligne de `utsushi-<version>-windows-x64-setup.exe` et vérifier qu'elle correspond au fichier téléchargé [S19][S20].
- `InstallerSwitches` : `Silent` et `SilentWithProgress` reposent sur les paramètres Inno Setup documentés `/VERYSILENT` ou `/SILENT`, `/SUPPRESSMSGBOXES` (sans effet hors mode silencieux), `/NORESTART` et `/SP-` (supprime la question « This will install... Do you wish to continue? » du début) [S22]. `Upgrade` reprend les mêmes paramètres pour les mises à jour manuelles ultérieures. Ne pas ajouter `/CURRENTUSER` ni `/ALLUSERS` : ces paramètres n'ont d'effet que si `PrivilegesRequiredOverridesAllowed=commandline` est déclaré, ce qui n'est pas le cas de l'installeur (`PrivilegesRequired=lowest`, `installer/utsushi.iss:46`, installation par utilisateur) ; `Scope: user` suffit [S22][S6]. Le nom du fichier d'installateur est fixé par `OutputBaseFilename=utsushi-{#AppVersion}-windows-x64-setup` (`installer/utsushi.iss:50`).
- `MinimumOSVersion: 10.0.17763.0` (Windows 10 1809) applique la décision d'utilisateur du 2026-12-18 de déclarer Windows 10. L'installeur ne fixe pas de directive `MinVersion` (`installer/utsushi.iss:35-57`) et le README déclare « Windows 11 (64 bits) seulement pour l'instant (Windows 10 non testé ; macOS et Linux sont en préparation) » (`README.md:7`) ; la notice indique aussi Windows 11 avec Windows 10 non testé (`docs/PREVERSION-WINDOWS.md:3-4`). La notice et l'essai Windows 10 restent à harmoniser et à vérifier.
- Si l'entrée ARP diffère du manifeste (nom affiché avec version, etc.), ajouter `AppsAndFeaturesEntries` (`DisplayName`, `Publisher`, `DisplayVersion` seulement si différent de `PackageVersion`) pour que `winget list` et `winget upgrade` corrèlent correctement [S18][S19].

### Soumission manuelle avec wingetcreate

La première soumission est faite à la main par l'utilisateur avec WingetCreate pour la première version finale disposant d'un installeur ; l'automatisation via la release ou la CI viendra plus tard si besoin. Aucun bot ne crée le jeton ni ne soumet à la place de l'utilisateur.

1. Publier la release avec un tag conforme au schéma `vX.Y.Z` ou `vX.Y.Z-rc.N` (`.github/workflows/release.yml:4-5,71-74` ; première finale : `v<version>`) et les actifs `utsushi-<version>-windows-x64-setup.exe`, `utsushi-<version>-windows-x64.zip` et `SHA256SUMS` (`.github/workflows/release.yml:230-239,480-483` ; `scripts/package-windows.ps1:109,161-163`). Récupérer l'URL GitHub de l'installeur, vérifier que le fichier téléchargé redonne l'empreinte de sa ligne dans `SHA256SUMS` au format `<sha256 minuscule>  <nom>` (deux espaces, `scripts/package-windows.ps1:218-226,239`) avec `winget hash <fichier>` ou `Get-FileHash -Algorithm SHA256`.
2. Compte et jeton (utilisateur uniquement) : utiliser le compte GitHub de l'utilisateur et accepter la CLA Microsoft de winget-pkgs à la première contribution [S18] ; créer soi-même un jeton d'accès personnel **classique** (PAT classic) avec la portée `public_repo` (facultativement `delete_repo` pour supprimer le fork en cas d'échec de soumission ; les jetons fine-grained ne sont pas supportés par WingetCreate) [S21]. Ne jamais écrire le jeton dans le dépôt, un fichier suivi, un journal, un message ou une sortie ; préférer le flux OAuth/jeton en cache (`wingetcreate token -s`) et éviter l'argument `--token`, qui peut journaliser le jeton ; pour une automatisation future en CI, utiliser la variable d'environnement `WINGET_CREATE_GITHUB_TOKEN` [S21].
3. Installer WingetCreate (`winget install wingetcreate` ou release officielle) et préparer le test local : `winget settings --enable LocalManifestFiles` sur le poste de test (cette activation demande une invite administrateur, uniquement pour le test local) ou le bac à sable Windows avec `Tools/SandboxTest.ps1` [S18][S23].
4. Générer le manifeste : `wingetcreate new https://github.com/GabrielFotoPoto/utsushi/releases/download/v<version>/utsushi-<version>-windows-x64-setup.exe -o <dossier>` puis renseigner les champs (ou éditer les quatre YAML selon le schéma 1.28.0 : version, defaultLocale en-US, locale fr-FR et installer) ; vérifier en particulier `PackageIdentifier`, `PackageVersion`, `Publisher`, `InstallerUrl`, `InstallerSha256`, `InstallerType: inno`, `Scope: user`, `ElevationRequirement: elevationProhibited`, `MinimumOSVersion` et `InstallerSwitches`. Valider avec `winget validate --manifest <dossier>`, tester `winget install --manifest <dossier>` sur Windows 11 non élevé puis `winget uninstall`, ou passer par `Tools/SandboxTest.ps1` [S18][S21][S23].
5. Soumettre sous le compte de l'utilisateur : `wingetcreate submit --prtitle "New package: Utsushi.Utsushi version <version>" <dossier>` après authentification OAuth/jeton en cache (ne pas passer `--token` en clair) [S21]. La PR ne contient qu'un seul manifeste et une seule version, uniquement les fichiers YAML, avec l'en-tête `$schema` et sans aucun autre fichier ; suivre les 10 étapes de validation, répondre aux labels du bot et aux retours du modérateur ; après validation et approbation, la fusion est automatique et la publication apparaît dans la source winget en général en moins d'une heure [S20][S18].

### Validation winget-pkgs d'un installeur non signé

- Les 10 étapes documentées de la validation winget-pkgs ne demandent pas de signature Authenticode de l'installeur [S20]. Un installeur non signé doit néanmoins passer les contrôles suivants : URL HTTPS joignable et domaine officiel du projet (étape 03 et 04 ; l'URL d'une release du dépôt officiel et `PackageUrl`/`PublisherUrl` aident), conformité du manifeste au schéma 1.28.0 et aux politiques (étapes 01, 02 et 05), cohérence du catalogue (étape 06), analyse des binaires (étape 07), installation réelle (étape 08), métadonnées et icône (étape 09) [S20].
- Étape 07 : `InstallerSha256` est comparé au fichier téléchargé ; un écart échoue immédiatement (`Error-Hash-Mismatch`). Le fichier est analysé par plusieurs moteurs antivirus pour les signatures malveillantes et les heuristiques, et contrôlé contre les critères PUA ; un paquet signalé malware ou PUA est refusé, même s'il est légitime. En cas de faux positif, l'utilisateur soumet le fichier à Microsoft Defender for Business/WDSI en indiquant l'URL de la PR, puis un modérateur peut relancer la validation avec `@wingetbot run` [S20][S24].
- SmartScreen : l'étape 03 refuse les URL signalées par Microsoft Defender SmartScreen comme malveillantes ou de faible réputation ; côté utilisateur, un binaire non signé peut conserver l'avertissement SmartScreen selon sa réputation [S3][S20]. La signature Authenticode n'est pas listée comme condition de validation, mais elle reste recommandée (D4, SignPath Foundation si éligible) ; la première soumission ne l'attend pas.
- Étape 08 : l'installation est exécutée dans un environnement isolé avec un compte utilisateur standard non élevé ; elle doit être silencieuse sans dialogue ni UAC, avec `InstallerType: inno` pour que winget applique les bons commutateurs silencieux, se terminer par un code de succès et laisser le scan Defender post-installation sans détection. Un échec d'installation, un mauvais `InstallerType` ou une invite bloquante fait échouer la validation [S20].
- La signature de la CLA Microsoft est contrôlée séparément par le bot CLA de winget-pkgs et bloque la fusion tant qu'elle n'est pas faite par l'utilisateur ; elle est distincte de la validation du manifeste [S18].

### Hors périmètre

- Automatisation de la soumission ou des mises à jour winget via la release/CI (y compris jeton en secret GitHub Actions) : à faire plus tard seulement si besoin.
- Création du jeton GitHub par un bot, soumission, fork ou acceptation de la CLA au nom d'un bot.
- Signature Authenticode/SignPath et suppression de l'avertissement SmartScreen (D4, hors partie (e)).
- Toute modification de documentation, d'outils ou d'autres paquets dans `microsoft/winget-pkgs` ; la PR de manifeste Utsushi décrite ci-dessus est soumise manuellement par l'utilisateur.
- Autres types d'installeur (MSI, MSIX, portable, zip), autres architectures (arm64, x86), autres canaux de distribution (Microsoft Store, Chocolatey, Scoop) ou sources privées/REST d'entreprise.
- Mises à jour automatiques ou réseau dans l'application, télémétrie.
- Modification des scripts d'installation/désinstallation ou du workflow de release (parties (a) à (d), désormais sur main).

### Critères GIVEN / WHEN / THEN

- **L4-25 (identité et structure du manifeste)** GIVEN la première version finale avec installeur et `Utsushi.Utsushi` WHEN le manifeste est préparé THEN `PackageIdentifier`, `PackageVersion`, `Publisher` (`Utsushi`), `PackageName`, `License`, `DefaultLocale: en-US`, `PackageLocale` et `LicenseUrl` sont renseignés, les fichiers multi-fichiers 1.28.0 avec en-tête `$schema` (`Utsushi.Utsushi.yaml`, `Utsushi.Utsushi.locale.en-US.yaml` en defaultLocale, `Utsushi.Utsushi.locale.fr-FR.yaml` en locale et `Utsushi.Utsushi.installer.yaml`) sont placés dans `manifests/u/Utsushi/Utsushi/<version>/` avec la casse exacte, `winget search Utsushi` et la recherche de PR ne montrent ni doublon ni PR ouverte, et `winget validate --manifest <dossier>` sort sans erreur [S18][S19][S21].
- **L4-26 (manifeste Inno par utilisateur)** GIVEN le fichier installer WHEN on le relit THEN `InstallerType: inno`, `Scope: user`, `Architecture: x64`, `ElevationRequirement: elevationProhibited`, `MinimumOSVersion: 10.0.17763.0`, `InstallerUrl` HTTPS avec tag `v<version>` et nom `utsushi-<version>-windows-x64-setup.exe`, `InstallerSha256` de 64 chiffres hexadécimaux minuscules, `InstallerSwitches.Silent` et `SilentWithProgress` contiennent les commutateurs définis ci-dessus ; aucun `/CURRENTUSER`, `/ALLUSERS`, `InstallerType: exe` ni `ElevationRequirement: elevationRequired` ; `winget list` reconnaît l'entrée ARP ou `AppsAndFeaturesEntries` corrèle le paquet [S19][S22].
- **L4-27 (installation silencieuse utilisateur standard)** GIVEN un Windows 11 propre et un compte standard (Windows 10 est déclaré dans `MinimumOSVersion` mais reste non testé, `README.md:7`) WHEN `winget install --manifest <dossier>` s'exécute THEN aucune invite UAC ni boîte de dialogue ne bloque, l'installation se termine dans `%LOCALAPPDATA%\Programs\Utsushi`, l'entrée ARP ou `AppsAndFeaturesEntries` corrèle le paquet (`Utsushi`, éditeur `Utsushi`, version `PackageVersion`), `winget list` reconnaît le paquet, puis `winget uninstall` retire l'application [S20][S23].
- **L4-28 (SHA256 exact)** GIVEN l'URL d'actif de la release WHEN `winget hash` ou `Get-FileHash -Algorithm SHA256` est calculé sur le fichier téléchargé THEN la valeur de 64 chiffres hexadécimaux en minuscules est égale à `InstallerSha256` et à la ligne `<sha256 minuscule>  utsushi-<version>-windows-x64-setup.exe` de `SHA256SUMS` publié avec la release [S20].
- **L4-29 (erreur, SHA256 qui ne correspond pas)** GIVEN un manifeste dont `InstallerSha256` ne correspond pas au fichier servi par `InstallerUrl` (actif remplacé, mauvaise version ou hash erroné) WHEN la validation winget-pkgs s'exécute THEN l'étape 07 échoue immédiatement avec `Error-Hash-Mismatch`, l'installation et la fusion sont bloquées, et le manifeste doit être corrigé avec le hash du fichier téléchargé sans jamais remplacer l'actif sous la même URL [S20].
- **L4-30 (soumission manuelle et responsabilités)** GIVEN la release vérifiée WHEN l'utilisateur soumet avec WingetCreate THEN la PR est ouverte sous son compte GitHub avec un seul manifeste/version, uniquement les fichiers YAML avec en-tête `$schema`, la CLA Microsoft signée par lui et un jeton classique `public_repo` (ou `delete_repo` facultatif) créé par lui, jamais par un bot ; aucun jeton n'est écrit dans le dépôt, les fichiers, les journaux ou les arguments transmis à un bot ; la PR suit les 10 étapes de validation, les labels du bot et la revue du modérateur [S18][S21][S20].
- **L4-31 (validation d'un installeur non signé)** GIVEN l'installeur non signé soumis WHEN les étapes 03, 07 et 08 de validation s'exécutent THEN les étapes documentées ne demandent pas de signature Authenticode, l'URL HTTPS officielle est joignable et non signalée par SmartScreen comme malveillante ou de faible réputation, les scans antivirus multiples et PUA ne détectent rien, l'installation silencieuse en utilisateur standard réussit et le scan Defender post-installation ne détecte rien ; en cas de faux positif antivirus/PUA, l'utilisateur soumet le fichier à Microsoft Defender for Business/WDSI avec l'URL de la PR puis un modérateur relance `@wingetbot run` ; l'avertissement SmartScreen côté utilisateur reste possible tant que l'installeur n'est pas signé [S20][S3].

### Alternatives écartées

- **Ne pas publier sur winget** : installation et mise à jour manuelles uniquement, pas de découverte ni de gestion par winget ; la décision est de publier.
- **Manifeste singleton** : interdit dans le dépôt communauté ; le schéma 1.28.0 impose le multi-fichiers [S18][S19].
- **`InstallerType: exe` générique** : risque de mauvais commutateurs silencieux et d'échec de l'étape 08 ; `inno` est le type documenté pour cet installeur [S19][S20].
- **Ajouter `/CURRENTUSER` ou `/ALLUSERS` aux commutateurs** : inopérant sans `PrivilegesRequiredOverridesAllowed=commandline` ; `Scope: user` et `PrivilegesRequired=lowest` suffisent [S22].
- **URL « latest », CDN, redirection ou miroir** : hash instable et validation du domaine/URL en échec ; URL versionnée de la release officielle [S20].
- **Attendre une signature Authenticode avant la première soumission** : non exigée par les 10 étapes documentées ; la signature reste suivie par D4 et réduit SmartScreen à terme [S20][S3].
- **Automatiser la soumission dès la première version** : la décision est une première soumission manuelle avec jeton utilisateur ; l'automatisation est hors périmètre pour l'instant.
- **Faire créer le jeton ou soumettre par un bot** : contraire à la décision de sécurité ; le jeton et le compte restent ceux de l'utilisateur [S21].
- **Autres canaux (Microsoft Store, Chocolatey, Scoop, source privée)** : hors périmètre de la publication winget.

### Points ouverts restants

- Compte GitHub de l'utilisateur, jeton PAT classic `public_repo` créé par lui-même et CLA Microsoft signée par lui au moment de la première soumission, jamais par un bot [S18][S21].

## 5. Non vérifié

- Le fonctionnement réel sur un Windows 11 neuf de l'installation, de « Ouvrir avec », de Réglages > Applications > Applications par défaut et de la désinstallation : à éprouver par L4-2, L4-3 et L4-12 (aucun essai n'a été fait dans ce cadrage, qui est documentation seule).
- La présence exacte de la valeur `OpenWithProgids` nécessaire sous Windows 11, et le comportement actuel de `SHChangeNotify` : à confirmer sur poste vierge ; la page Default Programs consultée date de Windows Vista/7 et signale que Windows 10 a changé les associations [S1].
- La compatibilité MSIX avec les fils AppContainer, les job objects et le contrôle `S-1-15-2-1` sur `WindowsApps` : non documentée et non éprouvée ; la note sur les objets nommés couvre le tube de l'instance unique pour une application en confiance totale [S11].
- L'ajout de l'ACE `(RX)` directe sans héritage pour `S-1-15-2-1` sur les quatre exe par l'installeur Inno non administrateur est livré en partie (b) et couvert par `scripts/tests/installeur.essai.ps1` ; l'essai sur un Windows 11 neuf hors session de test reste à faire.
- Partie (b), échec de la pose du droit lors d'une **mise à jour d'une installation existante** : le retour arrière retire les droits déjà posés mais ne supprime ni les fichiers ni les clés de l'installation précédente ; de nouveaux binaires peuvent rester sans ACE, le bouton « Autoriser ce dossier » sert alors de repli. Ce cas n'est pas couvert par un essai automatique.
- La politique de signature SignPath Foundation pour un installeur publié pour la première fois, et les conditions tarifaires d'Azure Artifact Signing / OV à la date de la mise en œuvre : vérifiées sur les pages citées au moment du cadrage, pas contractuellement.
- L'absence de télémétrie et de réseau de l'installeur et du désinstalleur Inno Setup : non mesurée (seule l'application Utsushi est couverte par C18 pour l'instant).
- Le script `Nettoyer-Utsushi.ps1` est livré et couvert par `scripts/tests/nettoyage.essai.ps1` avec des doubles (dossier local temporaire, Corbeille disponible ou non, API de profils) ; la suppression réelle de profils AppContainer existants par `DeleteAppContainerProfile` (P/Invoke depuis PowerShell sans élévation, codes de retour réels), la case interactive du désinstalleur, la Corbeille réellement absente sur un poste et le blocage éventuel par la stratégie PowerShell restent non vérifiés hors essai isolé.
- Le retrait complet des profils AppContainer par `DeleteAppContainerProfile` sans droits administrateur et l'éventuel résidu de dossiers `Packages` en cas d'échec (l'API peut demander un second appel) [S17] : à vérifier sur un poste réel.
- Partie (d), chaîne de release réelle : aucun tag ni aucune release n'ont été créés pendant ce lot ; les essais exécutables locaux (`scripts/tests/release.essai.ps1`) couvrent la construction de l'installeur, du zip et de `SHA256SUMS` et les erreurs de `package-windows.ps1`/`build-installer.ps1`, mais les jobs Linux `attest` et `draft-release` (liste exacte de `dist/`, `--verify-tag`, refus de tag ou d'empreinte, attestation, téléversement et brouillon GitHub) ne sont vérifiés que par contrôle statique du YAML et n'ont pas été exécutés sur GitHub Actions. La signature SignPath Foundation n'est pas obtenue (D4 : binaires non signés et notice SmartScreen) ; SmartScreen sur un poste neuf et winget (partie (e)) restent hors de ce lot.
- Les coûts en jours estimés (dont environ +1 j pour le script de nettoyage et ses essais) : non mesurés.

## 6. Sources

- [S1] Default Programs, Microsoft Learn : https://learn.microsoft.com/en-us/windows/win32/shell/default-programs
- [S2] Windows 8 : Associate a file type or protocol with a specific app using GPO (hachage `UserChoice`), Microsoft Learn archive : https://learn.microsoft.com/en-us/archive/blogs/mrmlcgn/windows-8-associate-a-file-type-or-protocol-with-a-specific-app-using-gpo-e-gdefault-mail-client-for-mailto-protocol
- [S3] SmartScreen reputation for Windows app developers, Microsoft Learn : https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation
- [S4] Sign your MSIX package - end-to-end guide, Microsoft Learn : https://learn.microsoft.com/en-us/windows/msix/package/sign-msix-package-guide
- [S5] Inno Setup License : https://jrsoftware.org/files/is/license.txt
- [S6] Inno Setup, PrivilegesRequired : https://jrsoftware.org/inno-setup/documentation/topic_setup_privilegesrequired.htm ; mode non administratif : https://jrsoftware.org/inno-setup/documentation/topic_admininstallmode.htm
- [S7] Single Package Authoring, Microsoft Learn : https://learn.microsoft.com/en-us/windows/win32/msi/single-package-authoring
- [S8] WiX Toolset License (MS-RL) : https://raw.githubusercontent.com/wixtoolset/web/refs/heads/master/src/Docusaurus/versioned_docs/version-v3/main/license.md
- [S9] Distribute LOB apps to enterprises (signature MSIX obligatoire hors Store), Microsoft Learn : https://learn.microsoft.com/en-us/windows/apps/publish/distribute-lob-apps-to-enterprises
- [S10] Understanding how packaged desktop apps run on Windows (MSIX, installation par utilisateur, `WindowsApps` en lecture seule, désinstallation), Microsoft Learn : https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes
- [S11] Sharing named objects (applications empaquetées en confiance totale et espace de noms global), Microsoft Learn : https://learn.microsoft.com/en-us/windows/apps/develop/communication/sharing-named-objects
- [S12] Integrate your desktop app with Windows by using packaging extensions (`windows.fileTypeAssociation`, « Ouvrir avec »), Microsoft Learn : https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/desktop-to-uwp-extensions
- [S13] Auto-update and repair apps (MSIX App Installer, contrôles réseau), Microsoft Learn : https://learn.microsoft.com/en-us/windows/msix/app-installer/auto-update-and-repair--overview
- [S14] SignPath Foundation, conditions pour les projets open source : https://signpath.org/terms.html ; https://signpath.org/
- [S15] AppContainer for legacy apps, Microsoft Learn : https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-for-legacy-applications-
- [S16] Inno Setup (version et demande de licence commerciale) : https://jrsoftware.org/inno-setup
- [S17] DeleteAppContainerProfile function, Microsoft Learn : https://learn.microsoft.com/en-us/windows/win32/api/userenv/nf-userenv-deleteappcontainerprofile
- [S18] Windows Package Manager community repository (winget-pkgs) : Authoring Manifests https://github.com/microsoft/winget-pkgs/blob/master/doc/Authoring.md ; First-time contributor checklist https://github.com/microsoft/winget-pkgs/blob/master/doc/FirstContribution.md ; test et soumission https://github.com/microsoft/winget-pkgs/blob/master/doc/README.md ; template de PR https://github.com/microsoft/winget-pkgs/blob/master/.github/PULL_REQUEST_TEMPLATE.md ; CLA https://cla.opensource.microsoft.com/
- [S19] WinGet manifest schema 1.28.0 : documentation https://github.com/microsoft/winget-pkgs/tree/master/doc/manifest/schema/1.28.0 ; JSON Schemas https://github.com/microsoft/winget-cli/tree/master/schemas/JSON/manifests/v1.28.0 ; versions prises en charge https://github.com/microsoft/winget-pkgs/blob/master/doc/manifest/README.md
- [S20] winget-pkgs validation et politiques : Validation https://github.com/microsoft/winget-pkgs/blob/master/doc/Validation.md ; Policies https://github.com/microsoft/winget-pkgs/blob/master/doc/Policies.md ; FAQ sécurité https://github.com/microsoft/winget-pkgs/blob/master/doc/FAQ.md#how-do-i-know-the-packages-in-the-community-repository-are-safe ; politiques Microsoft Learn https://learn.microsoft.com/en-us/windows/package-manager/package/windows-package-manager-policies
- [S21] WingetCreate : dépôt et installation https://github.com/microsoft/winget-create ; commande new https://github.com/microsoft/winget-create/blob/main/doc/new.md ; commande submit https://github.com/microsoft/winget-create/blob/main/doc/submit.md ; jeton et permissions https://github.com/microsoft/winget-create/blob/main/doc/token.md
- [S22] Inno Setup, paramètres de ligne de commande : https://jrsoftware.org/inno-setup/documentation/topic_setupcmdline.htm ; PrivilegesRequiredOverridesAllowed : https://jrsoftware.org/inno-setup/documentation/topic_setup_privilegesrequiredoverridesallowed.htm
- [S23] winget-pkgs, test local et bac à sable Windows : https://github.com/microsoft/winget-pkgs/blob/master/doc/README.md ; https://github.com/microsoft/winget-pkgs/blob/master/doc/Authoring.md
- [S24] Microsoft Defender for Business/WDSI, soumission d'un faux positif : https://www.microsoft.com/wdsi/filesubmission
