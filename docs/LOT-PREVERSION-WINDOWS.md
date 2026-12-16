# Lot pré-version Windows : cadrage de la première publication (GitHub Releases)

Statut : **cadrage, sans code, sans tag, sans release** (2026-12-16). Méthode : `docs/METHODE.md`. Décision de l'utilisateur du 2026-12-16 : **pas de signature de code** pour cette pré-version.

## 1. Ce qui existe sur `main` (7e0b191)

Vérifié par lecture, sauf mention contraire.

- **CI** : `.github/workflows/ci.yml`, déclenchée par PR et push sur `main`, **ignorant `*.md`, `docs/**` et `LICENSE`** (lignes 8-20), permissions `contents: read` (ligne 22), actions épinglées par SHA. Jobs : `windows` (fmt, clippy `-D warnings`, `cargo test --workspace --locked`, deux essais `test-hooks`, `cargo build --workspace --release --locked`, refus des binaires de test en release et de `test-faults` / `test-hooks`, lignes 33-70) et `deny` (`cargo deny check --all-features`, lignes 72-90). `codeql.yml` et `fuzz.yml` existent. **Il n'existe aucun workflow de release**. Les tests qui exigent un GPU ne tournent pas en CI (`scripts/verify.ps1`, local).
- **Version** : `0.0.0` pour tout l'espace de travail (`Cargo.toml:8`, `version.workspace = true` dans chaque crate), `publish = false`. Aucun tag, aucune release.
- **Binaires livrables** (`cargo build --workspace --release`) : `utsushi.exe` (`crates/utsushi-app`), `utsushi-decode.exe` (`crates/utsushi-media/Cargo.toml:18-19`), `utsushi-analyze-child.exe` (`crates/utsushi-analyze/Cargo.toml:24-25`), `utsushi-audio.exe` (`crates/utsushi-audio/Cargo.toml:14-15`). **Non livrables** : `utsushi-analyze.exe`, `mov-demux-test-child.exe` (CI, lignes 45-49), `utsushi-fuzz.exe`.
- **Emplacement** : le principal cherche ses fils **à côté de lui** (`crates/utsushi-app/src/app.rs:155-160`, `sibling_exe`). Les quatre exe doivent donc rester dans un même dossier.
- **Confinement** : les fils vidéo et analyse tournent en AppContainer (`engine.rs:584,884,911`), l'audio aussi (`utsushi-audio`, S.3a). Avant le lancement **de chaque fils**, `utsushi-process` calcule en lecture seule la liste de droits **de chaque exécutable** (`appcontainer.rs:183`, `launch.rs:362-374`, aucun repli non confiné) : lecture et exécution pour le SID du profil **ou** pour `ALL APPLICATION PACKAGES` (`S-1-15-2-1`), sinon `SpawnError::ExecutableUnreadableByAppContainer` (`crates/utsushi-process/src/appcontainer.rs:120-160`), traduit en `ErrorKind::SandboxFolderUnreadable` (`crates/utsushi-app/src/map.rs:73`, `audio.rs:144`). **Un message existe déjà** (`crates/utsushi-ui/ui/texts.slint:160,187`) : « Confinement impossible depuis ce dossier ... Installez Utsushi via l'installateur ou déplacez le dossier ... ». **Il parle d'un installateur qui n'existe pas** et ne donne pas la réparation.
- **Pas de repli non confiné** : un dossier illisible bloque la lecture (`orchestration_f2d3.rs:576`), ce qui est voulu (D10).
- **Documents** : `README.md` (« aucune version publiée », « Aucun installateur ni binaire publié », ligne 7 et 29), `CHANGELOG.md` (section « Non publié » seule), `SECURITY.md` (signalement privé), `LICENSE` GPL-3.0, `deny.toml` (licences permises : MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, MPL-2.0, GPL-3.0 ; cible `x86_64-pc-windows-msvc`), `.cargo/config.toml` (`-C control-flow-guard`).
- **Codecs** : aucun décodeur H.264 ou HEVC n'est embarqué, ils viennent de Media Foundation et, pour HEVC, de l'extension du Store (`docs/CADRAGE.md:47,69,123-128`) ; audio Rust pur (Symphonia MPL-2.0, `rubato`, `ebur128`, `oxideav-ac3`).
- **Non vérifié** : droits réels d'un dossier `Téléchargements` et de `Program Files` pour `S-1-15-2-1` (à mesurer, section 4) ; Windows minimal supporté ; besoin du runtime Visual C++ (liaison statique ou non) ; version de Rust figée (pas de `rust-toolchain.toml` trouvé) ; fonctionnement de la marque « Mark of the Web » sur les exe d'un zip pour les fils lancés par `utsushi.exe`.

## 2. Intention

Publier **v0.1.0-rc.1**, une pré-version Windows 64 bits **testable par n'importe qui sur GitHub Releases**, honnête sur ses limites (non signée, codecs du système, fonctions en cours), vérifiable (empreinte SHA-256, sources correspondantes) et qui **ne plante pas ni n'échoue de façon obscure** quand on l'extrait dans un dossier ordinaire.

## 3. Hors périmètre

macOS et Linux ; signature de code (décision du 16/12) ; mise à jour automatique (jamais de réseau par défaut, C18) ; installateur de niveau production et MSIX (voir 5) ; version finale (feu vert de l'utilisateur après essai) ; hébergement de codecs ; télémétrie.

## 4. Le piège du confinement (point central)

**Constat attendu, à mesurer en V1** : un zip extrait dans `Téléchargements` hérite des droits du profil de l'utilisateur, où `ALL APPLICATION PACKAGES` n'a pas lecture et exécution ; `Program Files` les donne par défaut. Sans ce droit, le lecteur refuse tout (pas de repli non confiné, voulu), donc **la première chose que verra un testeur serait une erreur**.

**Options pour le zip portable** :

1. **Documenter seulement** (commande `icacls "<dossier>" /grant "*S-1-15-2-1:(OI)(CI)(RX)"`) : correct mais hostile pour un grand public.
2. **Réparation proposée par l'application** : au premier échec `SandboxFolderUnreadable`, une boîte non technique propose « Autoriser Utsushi à fonctionner depuis ce dossier » ; sur accord explicite, `utsushi.exe` **résout le dossier réel** de ses exe (chemin canonique, **jonctions, liens symboliques et chemins redirigés exclus**), puis ajoute pour `S-1-15-2-1` **un droit lecture et exécution limité aux quatre exécutables du lot** (entrée appliquée à ces seuls fichiers, ou héritage restreint aux objets, jamais aux sous-dossiers ni au dossier parent). Il **revérifie ensuite l'accès effectif de chacun des quatre exe** (même calcul que le produit) avant de relancer le lancement confiné, et s'arrête avec un message si l'un d'eux reste refusé. Aucune écriture hors de ces droits. **Recommandé** : garde le zip portable et le confinement intact. Code T2 (modifie des droits d'accès) ; la possibilité pour le propriétaire de le faire sans élévation est à prouver en V2.
3. **Script `Autoriser-Utsushi.ps1`** dans le zip : même effet, mais lancer un script non signé ajoute un deuxième avertissement. Repli si l'option 2 est refusée.
4. **Dossier cible imposé** (`%LOCALAPPDATA%\Programs\Utsushi`, hérite de droits de profil, donc même problème ; à mesurer) : écarté tant que la mesure V1 ne dit pas le contraire.

Dans tous les cas **le message actuel est corrigé** (il cite un installateur inexistant) : titre « Utsushi ne peut pas démarrer depuis ce dossier », texte en deux phrases sans sigle, bouton ou commande exacte selon l'option retenue.

## 5. Forme de livraison

| Forme | Verdict |
|---|---|
| **Zip portable** (`utsushi-0.1.0-rc.1-windows-x64.zip`) | **Recommandée pour rc.1**, avec la réparation de la section 4 (option 2) : zéro dépendance, vérifiable, désinstallation = supprimer le dossier, aucune écriture hors du dossier et de `%LOCALAPPDATA%` existant |
| Installateur (Inno Setup, NSIS, WiX) | Plus tard (rc.2 ou finale) : installer dans `Program Files` règle le confinement par défaut, mais ajoute une dépendance d'outillage et un exécutable non signé qui demande l'élévation ; **Inno Setup** : licence permissive propre (non vérifiée ici) et maintenu (non vérifié) : à nommer pour accord avant tout usage |
| MSIX | **Écarté** : un MSIX non signé ne s'installe pas, et la signature est exclue ; `docs/CADRAGE.md:241` note aussi le comportement de Media Foundation hors paquet comme non vérifié |

## 6. Critères (chacun devient un test ou une vérification, écrits avant le code)

- **P1** *(confinement, cas nominal)* GIVEN le zip extrait dans un dossier sans droit `S-1-15-2-1` WHEN l'utilisateur ouvre une vidéo THEN une boîte non technique propose d'autoriser le dossier, et après accord la vidéo se lit avec son (confinement intact). **P1b** *(refus)* GIVEN l'utilisateur refuse THEN rien n'est modifié, le message dit comment faire à la main, le fichier reste ouvert à l'écran d'erreur, aucune lecture non confinée.
- **P2** *(sécurité du correctif, T2)* GIVEN la réparation WHEN elle s'exécute THEN les listes de droits des **quatre exe** gagnent **exactement** une entrée `(RX)` pour `S-1-15-2-1` (comparaison avant et après), les droits existants sont inchangés, le dossier parent, les sous-dossiers et tout autre fichier ne sont pas touchés, et l'accès effectif de chaque exe est revérifié **avant** la relance confinée ; GIVEN un dossier atteint par jonction, lien symbolique ou chemin redirigé, un dossier réseau, la racine d'un disque ou le dossier système WHEN la réparation est demandée THEN elle est **refusée** avec un message et rien n'est modifié ; GIVEN un échec (droit insuffisant, un seul des quatre exe réparé) WHEN la réparation se termine THEN message clair, état restauré, aucune relance.
- **P3** *(dossier lisible d'office)* GIVEN `Program Files` ou un dossier dont les quatre exe sont déjà lisibles pour `S-1-15-2-1` WHEN l'utilisateur lance Utsushi THEN aucune boîte, aucune modification de droits, démarrage normal (aucun coût).
- **P4** *(contenu du zip)* GIVEN le zip publié WHEN on liste et inspecte son contenu THEN il contient exactement les quatre exe, `LICENSE`, `README` de pré-version, `THIRD-PARTY-LICENSES`, et `SHA256SUMS` est publié à côté ; **aucun** `.pdb`, aucun binaire de test (`utsushi-analyze.exe`, `mov-demux-test-child.exe`), aucun chemin de la machine de build dans le texte des exe (test de recherche de chaîne) ; un fichier en trop fait échouer la vérification.
- **P5** *(chaîne, déclencheur)* GIVEN un tag `vX.Y.Z-rc.N` WHEN le workflow de release démarre THEN il vérifie que le **SHA exact du tag** est sur `main` et porte une **CI verte sur ce même SHA** (rouge, absente, en cours ou sur un autre SHA : arrêt sans publier) ; un tag sur une branche ou un fork : refusé. **Le tag n'est créé qu'après l'accord explicite de l'utilisateur** (décision humaine tracée dans la PR de passage à `0.1.0`), jamais automatiquement.
- **P6** *(build reproductible)* GIVEN deux constructions du même tag dans deux jobs CI WHEN on compare THEN les quatre exe ont la **même empreinte** ; sinon le workflow publie quand même, **le dit dans les notes** (« non reproductible bit à bit ») et liste la cause (tolérance fixée par le lot, pas un échec silencieux). Moyens : `--locked`, version de Rust figée, `--remap-path-prefix`, `/Brepro`.
- **P7** *(empreintes)* GIVEN la release WHEN on la télécharge THEN `SHA256SUMS` (zip et exe) est publié et `certutil -hashfile` (ou `Get-FileHash`) redonne les mêmes empreintes (procédure testée sur le zip réel avant publication) ; GIVEN un fichier altéré WHEN on recalcule THEN l'empreinte diffère et le README dit de ne pas le lancer.
- **P8** *(GPL-3.0, GPLv3 §6)* GIVEN la release WHEN on cherche les sources THEN elles sont au même endroit que le binaire et couvrent les **sources correspondantes du binaire exact** : archive du tag, `Cargo.lock`, **scripts de construction** (workflow `release.yml`, `.cargo/config.toml`, version de Rust figée, scripts de `scripts/`) et la commande de reconstruction dans les notes ; `LICENSE` est dans le zip et `THIRD-PARTY-LICENSES` liste chaque dépendance, sa version et le texte de sa licence (MPL-2.0 de Symphonia : mention que ses sources sont disponibles) ; GIVEN une dépendance sans licence détectée WHEN le job de notices s'exécute THEN il échoue et rien n'est publié.
- **P9** *(audit)* GIVEN le tag WHEN la release démarre THEN `cargo deny check` passe (avis de sécurité, licences, sources) **au moment de la release**, pas seulement à la dernière fusion ; un avis ouvert bloque.
- **P10** *(workflow, jobs séparés)* GIVEN `release.yml` THEN il comporte **trois jobs distincts** : (1) **build** (`contents: read`, aucun secret, produit zip, exe et `SHA256SUMS` en artefacts, sans droit d'écriture ni `id-token`) ; (2) **attestation** (seulement `id-token: write` et `attestations: write`, ne reconstruit rien, atteste les artefacts du job 1) ; (3) **brouillon de release** (seulement `contents: write`, ne construit rien, crée la release **en brouillon, marquée pré-version**, publiée à la main après essai) ; permissions par défaut `contents: read` au niveau du workflow, actions épinglées par SHA, `persist-credentials: false` ; GIVEN une entrée de workflow ou un nom de tag hostile WHEN le workflow s'exécute THEN rien n'est interpolé dans un script (variable d'environnement, motif de tag validé par expression régulière) ; GIVEN un artefact reçu par le job 2 ou 3 dont l'empreinte diffère de celle du job 1 WHEN il démarre THEN il s'arrête.
- **P11** *(SmartScreen)* GIVEN le README et les notes de version WHEN un testeur ouvre le programme pour la première fois THEN ils expliquent, avec captures, l'avertissement « Windows a protégé votre ordinateur », le geste « Informations complémentaires » puis « Exécuter quand même », **pourquoi** (pas de signature, décision du projet), et comment vérifier l'empreinte avant d'ouvrir ; **cas d'erreur** : GIVEN l'empreinte ne correspond pas WHEN le testeur compare THEN la page dit de ne pas lancer le fichier et de le signaler (`SECURITY.md`).
- **P12** *(mentions codecs)* GIVEN le README et les notes de version THEN ils contiennent le texte de la section 13 (codecs fournis par le système, formats refusés, licences, nature non juridique de l'analyse) ; GIVEN une mention absente ou une affirmation sans appui dans le code THEN la relecture de la PR de documentation la refuse. Texte rédigé après l'analyse brevets et codecs du 2026-12-16, qui **ne bloque pas** la publication Windows.
- **P13** *(vie privée)* GIVEN la pré-version WHEN on lance, lit une vidéo puis ferme THEN aucune connexion réseau n'est ouverte (C18), aucun chemin de fichier ni donnée personnelle n'apparaît dans les journaux ni dans les notes ; la release ne publie aucun fichier de test contenant de vraies données (vidéos `ZZ-TEST` seulement).
- **P14** *(démarrage sur poste neuf)* GIVEN un Windows 11 propre (machine ou VM sans Rust ni Visual Studio) WHEN le zip est extrait, le dossier autorisé (P1) et `utsushi.exe` lancé THEN la fenêtre s'ouvre et une vidéo `ZZ-TEST` se lit. **Deux cas d'erreur distincts** : (a) **DLL d'import manquante** (par exemple le runtime Visual C++) : Windows arrête le processus **avant notre code**, l'application ne peut afficher aucun message ; la mesure V1 liste les DLL requises et le **README documente le prérequis** (ou le zip embarque ce qu'il faut) ; (b) **erreur GPU ou carte non prise en charge** : l'application tourne et **affiche son propre message lisible**, sans fenêtre d'erreur système brute ni plantage. Matrice minimale : Windows 11 (autres versions : « non testé » dans les notes).

## 7. Numéro de version et CHANGELOG

- **v0.1.0-rc.1** (tag `v0.1.0-rc.1`), puis `-rc.2` si des correctifs ; **v0.1.0** seulement après essai de l'utilisateur et son feu vert. Le `0.0.0` de l'espace de travail passe à `0.1.0` dans une PR dédiée (la version `-rc.N` n'est que dans le tag et le nom du zip).
- `CHANGELOG.md` : la section « Non publié » devient `## [0.1.0-rc.1] - date`, avec les rubriques : **Ajouté** (lecteur, son, vitesse), **Limites connues**, **Non vérifié**, **Codecs**, **Sécurité** ; une nouvelle section « Non publié » reste en tête. Les notes de release reprennent cette section.

## 8. Préalables bloquants (aucune publication tant qu'ils ne sont pas levés)

1. **#24 fusionnée** (horloge audio maître, synchronisation son et image, en cours chez Neon-4-High) : sans elle, le son dérive de l'image.
2. **Analyse brevets et codecs** : terminée le 2026-12-16, **ne bloque pas** la publication (avis non juridique) ; la section 13 reprend ses conclusions vérifiées dans le code ; la question 13.5 reste ouverte.
3. **CI de `main` verte** sur le commit tagué (P5) **et** `scripts/verify.ps1` (tests GPU locaux) passé et cité dans les notes (la CI n'a pas de GPU).
4. **Réparation du confinement (section 4)** livrée et essayée sur un poste neuf (P1, P2, P14) : sinon le premier lancement échoue.
5. Décisions de la section 10 (obtenues le 2026-12-16).

## 9. Alternatives écartées (une ligne chacune)

- **MSIX** : ne s'installe pas sans signature.
- **Installateur dès rc.1** : outillage et élévation en plus ; différé après la mesure de P1.
- **Désactiver le confinement dans un dossier illisible** : écarté (D10 : pas de repli non confiné).
- **Demander de lancer en administrateur** : élargit inutilement les droits.
- **Modifier les droits d'un dossier parent (Téléchargements)** : trop large ; seul le dossier d'Utsushi est touché.
- **Binaire unique fusionnant les fils** : casse le confinement par processus.
- **Release automatique à chaque fusion** : pas de feu vert humain, pas de pré-version contrôlée.
- **Mise à jour automatique** : réseau, hors périmètre.
- **Publier sans empreinte ni sources** : contraire à la GPL et à la vérifiabilité.

## 10. Décisions de l'utilisateur (2026-12-16) : toutes les recommandations validées

1. **Forme** : zip portable avec réparation proposée par l'application (« Autoriser ce dossier »).
2. **Réparation** : l'application peut modifier les droits de **son propre dossier** (un droit `(RX)` pour `ALL APPLICATION PACKAGES`, **limité aux quatre exe, dossier réel résolu, jonctions exclues**, voir section 4), **après un clic explicite**. Code **T2** : relecture de Sol et second avis.
3. **Version** : `v0.1.0-rc.1`.
4. **Notices de licences** : `cargo-about`, sous réserve de vérification. Relevé le 2026-12-16 (source : dépôt `EmbarkStudios/cargo-about` et crates.io) : licence **MIT OR Apache-2.0** (compatible GPL-3.0-or-later, outil de construction non livré) ; dernière version **0.9.3 publiée le 2026-10-26** (version minimale de Rust 1.88, compatible avec 1.95 du projet) ; dépôt non archivé, 816 étoiles, 36 tickets ouverts, environ 1,7 million de téléchargements ; fichier `SECURITY.md` présent, **aucun avis de sécurité publié** ; mainteneur Embark Studios (même organisation que `cargo-deny`, déjà utilisé par la CI). **Non vérifié** : audit de son code (aucun audit indépendant connu), arbre de ses dépendances (à passer au `cargo deny` avant usage). Condition : installé **à une version fixée** (`--locked`, `0.9.3`) dans le job de release seulement, jamais dans les dépendances de l'espace de travail.
5. **Provenance** : attestation GitHub de construction (`actions/attest-build-provenance`, épinglée par SHA, permissions `id-token: write` et `attestations: write` limitées à l'étape de release), **en plus** des empreintes SHA-256.
6. **Systèmes** : **Windows 11** officiellement ; **Windows 10 indiqué « non testé »** dans le README et les notes.

## 11. Découpage en sous-lots

| Sous-lot | Contenu | Dépend de | Effort (non mesuré) | Niveau |
|---|---|---|---|---|
| **V1 mesures** | droits de `S-1-15-2-1` sur `Téléchargements`, `Bureau`, `%LOCALAPPDATA%`, `Program Files` ; `icacls` du zip extrait ; DLL requises (`dumpbin /dependents`) ; Windows minimal ; marque d'origine du zip ; rapport dans `docs/` | rien | 0,5 j | T0 |
| **V2 réparation du confinement** | boîte et action « Autoriser ce dossier », garde-fous P2, message corrigé fr et en (C104), tests de droits avant et après | V1, accord question 2 | 2,5 j | **T2** |
| **V3 workflow de release** | `release.yml` : trois jobs séparés (build, attestation, brouillon, P10), vérification de la CI verte sur le SHA exact, build figé, deux constructions comparées, zip, `SHA256SUMS`, notices, brouillon pré-version ; permissions minimales | V1 | 2 j | **T2** (chaîne de livraison) |
| **V4 documents** | README de pré-version avec SmartScreen et empreinte (captures), notes, section codecs à compléter, CHANGELOG, mise à jour de `README.md:7,29` | V3 | 1 j | T1 |
| **V5 essai sur poste neuf** | P14 et P1 sur Windows 11 propre, rapport ; essai à blanc sur un tag de test dans le dépôt de l'agent, supprimé après | V2, V3, V4 | 0,5 j | T0 |
| **V6 publication** | PR de passage à `0.1.0`, tag `v0.1.0-rc.1` **sur ordre de Codync**, relecture de la release en brouillon, publication par l'utilisateur | #24, analyse codecs, V5, feu vert | 0,5 j | décision humaine |

Total environ 7 j-bot (non mesuré, marge 30 %). Second avis requis pour V2 et V3.

## 12. Sécurité et vie privée (cinq questions)

Donnée : aucune nouvelle ; le zip ne contient aucune donnée personnelle ni chemin local. Finalité : distribuer l'application. Qui la voit : le public (dépôt public). Conservation : les releases restent tant qu'elles ne sont pas supprimées ; une release défectueuse est retirée et son tag n'est jamais réutilisé. Effacement : suppression du dossier ; Utsushi n'écrit hors de son dossier que ses préférences existantes (`docs/DONNEES-LOCALES.md`). Risque propre au lot : **la modification de droits (V2)** et **le workflow de release avec droit d'écriture (V3)** : d'où T2, droits minimaux et second avis.

## 13. Mentions codecs (texte de référence du README et des notes de version)

Chaque affirmation ci-dessous a été relue dans le code le 2026-12-16 (analyse brevets et codecs du même jour, **qui n'est pas un avis juridique**).

1. **Codecs fournis par le système.** Utsushi n'embarque **aucun décodeur H.264, HEVC ni AAC** : il utilise ceux de Windows (Media Foundation). Seules les transformations Microsoft connues sont acceptées, par CLSID et nom exacts : « Microsoft H264 Video Decoder MFT » (`crates/utsushi-media/src/mft.rs:54-58`), l'extension du Store HEVC de Microsoft (`mft.rs:60-66`, `HEVCVideoExtension`, qui doit être installée par l'utilisateur) et « Microsoft AAC Audio Decoder MFT » (`crates/utsushi-audio/src/mft_aac.rs:26-36`). Texte : « Les codecs vidéo H.264 et HEVC et le codec audio AAC sont fournis par le système Windows ; Utsushi n'en embarque aucun. »
2. **Décodage audio en Rust (code livré).** `symphonia` 0.6.1, licence **MPL-2.0**, avec les fonctions `wav`, `pcm`, `flac`, `ogg`, `vorbis`, `mp3` et les lecteurs de conteneurs `mkv`, `isomp4` (`crates/utsushi-audio/Cargo.toml:19-28`) : le décodage couvre **PCM, FLAC, Vorbis et MP3**. Les fonctions `mp1` et `mp2` de Symphonia **ne sont pas activées** : MP1 et MP2 ne sont donc pas décodés (correction de la liste reçue, qui les citait).
3. **Formats refusés, avec message** (jamais de silence) : audio AC-3 et E-AC-3 (`ErrorCode::UnsupportedAudioAc3`), Opus et ALAC (`UnsupportedAudio`) : `crates/utsushi-audio/src/decode.rs:154-159`. Vidéo : seuls H.264 (MP4, MOV, MKV) et HEVC (MOV, MKV) sont acceptés (`crates/utsushi-app/src/map.rs:110-117`) ; le démultiplexeur MKV ne reconnaît que `V_MPEG4/ISO/AVC` et `V_MPEGH/ISO/HEVC` (`crates/utsushi-analyze/src/demux/mkv.rs:1281-1285`) ; **tout autre codec vidéo est refusé**, dont AV1, VP9, MPEG-2 et VC-1 (le code ne les nomme pas : il refuse par défaut). `ffmpeg` n'est utilisé que par des tests (`crates/*/tests/`), jamais livré.
4. **Licences.** Le projet est **GPL-3.0-or-later**. Slint 1.19.1 est proposé sous « GPL-3.0-only OU licences Slint » (champ `license` de sa description de paquet) : **le binaire distribué est sous GPL-3.0 seule pour Slint**, ce que le README et les notes disent en une phrase. Fichier **`THIRD-PARTY-LICENSES`** dans le zip, produit par `cargo-about` (décision du 16/12), avec la mention que les sources de Symphonia (MPL-2.0) sont disponibles. Les noms **Dolby** et **DTS** s'écrivent en texte neutre (« AC-3, E-AC-3 ») sans logo ni marque ; Utsushi n'affirme aucune certification ni partenariat. Avertissement : « l'utilisation de certains formats peut relever de brevets dans certains pays ; ce logiciel n'est pas un avis juridique. »
5. **Question ouverte pour un avocat, non vérifiée** : la licence de Windows couvre-t-elle une **application tierce** qui utilise les transformations Media Foundation du système ? Aucune réponse n'est affirmée dans le README ni les notes ; le risque est porté par le projet jusqu'à avis.
