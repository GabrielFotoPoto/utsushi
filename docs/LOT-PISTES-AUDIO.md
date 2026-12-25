# Lot pistes audio : cadrage du choix de la piste (issue #6)

Statut : **cadrage et maquette validés par l'utilisateur le 16/12/2026 (section 10)**, documentation seule, aucun code produit, aucune dépendance ajoutée. Ce document détaille le sous-lot **S.5** de [LOT-SON.md](LOT-SON.md) (lignes 228 à 245) et la décision **Q4** (même fichier, ligne 357) ; il ne les contredit pas, il les précise et signale les écarts à trancher (section 9). Maquette : [`maquettes/pistes/pistes-fr.html`](maquettes/pistes/pistes-fr.html) (aperçu : [`pistes-fr.png`](maquettes/pistes/pistes-fr.png)). Méthode : [METHODE.md](METHODE.md).

Base de l'état relevé : `main` au commit `7e0b191`.

> **R4 livré** (bascule automatique à l'ouverture, `crates/utsushi-app/src/piste_audio.rs`) : voir CHANGELOG.
>
> **Décision mise à jour (retour d'essai `0.4.0-rc.1`, pour la `0.4.0-rc.2`)** : remplace P9a/P9b et la décision 2 du 16/12/2026. Le choix manuel d'une piste audio (menu Audio ou raccourci « piste audio suivante ») retient automatiquement sa langue ISO 639-2 normalisée (`fre`/`fra`, `ger`/`deu` équivalents) dans `preferences.toml` (schéma v4 inchangé, clés facultatives `audio_language` et `audio_remember`), contrôlée par la case « Retenir la langue audio d'un fichier à l'autre » dans l'encadré « Audio » des Préférences (cochée par défaut). Si la piste choisie manuellement n'indique aucune langue, son `track_id` est retenu pour ce fichier seul dans `resume.dat` (4e colonne facultative, même purge et effacement que la reprise, rien d'écrit en mode privé, dossier exclu ou reprise désactivée) sans modifier la langue générale. À la réouverture, la priorité est : choix propre au fichier, puis langue générale retenue, puis règle habituelle du fichier. Un choix automatique (ouverture, secours après blocage, relance du décodeur, piste illisible sautée) ne retient rien.
>
> **Compatibilité et retour arrière (vérifié dans les tags `v0.3.0` et `v0.4.0-rc.1`)** :
> - **Montée de version** (`0.3.0` -> `0.4.0-rc.2` et `0.4.0-rc.1` -> `0.4.0-rc.2`) : sans perte (`preferences.toml` v3 migré en mémoire vers v4 ; `resume.dat` à 3 colonnes relu tel quel).
> - **Retour vers `0.3.0`** : `preferences.toml` (v4) est refusé en entier (`CURRENT_VERSION = 3` dans `v0.3.0:crates/utsushi-store/src/prefs.rs`, `PrefsFault::VersionOther` : valeurs par défaut en mémoire, fichier conservé intact sur disque) ; `resume.dat` est effacé en entier (`ResumeCache::parse` exige exactement 3 colonnes dans `v0.3.0:crates/utsushi-store/src/resume.rs` et `store.rs` appelle `self.discard(CacheKind::Resume)`) dès qu'au moins une ligne porte la 4e colonne (perte de toutes les positions de reprise ; aucune perte si toutes les lignes n'ont que 3 colonnes).
> - **Retour vers `0.4.0-rc.1`** : `preferences.toml` est refusé en entier (`CURRENT_VERSION = 4` mais schéma fermé `_ => Err(PrefsFault::UnknownKey)` dans `v0.4.0-rc.1:crates/utsushi-store/src/prefs.rs` : valeurs par défaut en mémoire, fichier conservé intact sur disque) dès que `audio_language` ou `audio_remember = false` est écrit (lisible si réglages audio par défaut) ; `resume.dat` a le même parseur strict à 3 colonnes et `self.discard(CacheKind::Resume)` que `0.3.0` (perte de toutes les positions de reprise dès qu'au moins une ligne a 4 colonnes ; aucune perte sinon).

## 1. Ce qui existe (état réel, `main`)

| Sujet | Fichier:ligne | Constat |
|---|---|---|
| Le son marche | `crates/utsushi-app/src/engine.rs:646-657` | Si la sonde contient au moins une piste `TrackKind::Audio`, le moteur lance `AudioThread::spawn(..., &analysis.file, 0, false)` : **aucun indice de piste** n'est passé, le départ est à 0 us. |
| La piste lue est celle que choisit Symphonia | `crates/utsushi-audio/src/decode.rs:148` et `:299` | `format.default_track(TrackType::Audio)` (Symphonia 0.6.1, `symphonia-core`, `formats/mod.rs:630`) : la première piste audio portant le drapeau « par défaut », **sinon la première piste audio dont le codec est connu** (pas simplement la première). Le fils audio n'a aucun autre critère. Symphonia désigne une piste par `Track.id` (numéro de piste du conteneur), pas par son rang dans `ProbeInfo::tracks`. |
| (P.2b livré : `SelectAudioTrack` porte `track_id`, `OpenAudio` et `AudioTrackReply` existent, protocole v6) Un message de sélection existait dans le contrat | `crates/utsushi-ipc/src/message.rs:403-407` | `Message::SelectAudioTrack { epoch, track_index }` : l'indice est celui de `ProbeInfo::tracks`. Validé `< MAX_TRACKS` (64) à `message.rs:475`, encodé à `codec.rs:102` et `:213`, accepté par la session pour le pair audio seulement (`session.rs:142-143`). |
| **Mais il est ignoré** | `crates/utsushi-audio/src/child_main.rs:261` (`stream_decoded_epoch`) et `:387` (`wait_after_eos`) | Les deux boucles réelles répondent `Ok(Some(Message::SelectAudioTrack { .. })) if epoch => {}` : le message est lu et **jeté**. Le `:363` (`stream_synth_epoch`) est un crochet de test (`test-hooks`), pas du code livré. Aucun appelant côté principal non plus (aucune occurrence dans `utsushi-app`). |
| La sonde ne décrit pas les pistes audio | `crates/utsushi-analyze/src/probe.rs:865` | Toute piste est construite par `TrackInfo::basic(kind, language, title)` : `codec = Unknown`, `channels = 0`, `sample_rate = 0`, `default = false`. Seuls `kind`, `language` (ISO 639-2 trois lettres, `mdhd` pour MP4/MOV) et `title` sont remplis (`probe.rs:111-112`, `:879-914`). `TrackInfo` porte déjà les champs `codec`, `channels`, `sample_rate`, `default` (`message.rs:246-259`). **MKV** passe par `probe.rs:622` (`demux.tracks()`) et `demux/mkv.rs:1274` (`TrackInfo::basic(kind, None, Title::sanitized(""))`) : **ni langue ni titre** non plus. Le sous-lot P.1 corrige MP4/MOV et MKV (section 9). |
| Bornes de validation des titres | `crates/utsushi-ipc/src/message.rs:195-240` | `Title::new` refuse plus de `MAX_TITLE_LEN` (64) octets et les caractères de contrôle ou BiDi (C47). |
| Refus de codec | `crates/utsushi-audio/src/decode.rs:155-199`, `crates/utsushi-app/src/map.rs:26-27` | AC-3 et E-AC-3 sont décodés depuis le lot `docs/LOT-AC3.md` (`UnsupportedAudioAc3` ne reste émis que pour un flux AC-3 brut sans conteneur) ; autre codec refusé : `UnsupportedAudio` ; mappés vers un avis traduit sous la vidéo (`Event::AudioNotice`, `engine.rs:658`, `:813`, `:827`). |
| Préférences | `crates/utsushi-store/src/prefs.rs:76-110`, `:234` | `Preferences` ne contient **aucune clé audio** ; le schéma est en version 2 ; une version inconnue est refusée en entier (`prefs.rs:132`). Fichier `%LOCALAPPDATA%\Utsushi\preferences.toml`, 16 Kio (`DONNEES-LOCALES.md`). |
| Interface | `docs/maquettes/son/son-fr.html:141-190`, `:399-405` | Maquette validée le 2026-12-15 du sélecteur de piste et d'un champ « Langue audio préférée » dans les préférences. Aucun code Slint correspondant. **Le champ des préférences (`:399-405`) n'est pas livré par ce lot** (décision du 16/12 : écriture par le seul bouton) ; il reste une piste future, hors périmètre. |

Conclusion : **aujourd'hui, la piste audio jouée est celle que le conteneur marque par défaut, sans choix possible, sans description des pistes dans l'interface et sans mémoire**. Le contrat IPC de sélection est prêt mais inerte.

## 2. Intention

Permettre de choisir la piste audio (langue, version : original, commentaire, audiodescription) **pendant la lecture, sans la redémarrer**, de voir ce que chaque piste contient (langue, titre, codec, canaux), et de **retrouver sa langue d'un fichier à l'autre** sans rien retenir sur les fichiers eux-mêmes. Un fichier dont une piste est illisible ne doit jamais produire de silence ni couper la vidéo.

## 3. Hors périmètre

- Sous-titres (issue #5, cadrée à part, voir section 8) et leur sélection.
- Vitesse de lecture (issue #69).
- Pistes audio externes (fichier séparé), mixage de deux pistes, délai audio manuel.
- Mémorisation de la piste **par fichier** (écartée, section 6).
- Passthrough, AC-3 et E-AC-3 (sous-lot S.2b : ces pistes restent affichées « non prises en charge »), downmix avancé et normalisation (S.4).
- Fichiers audio seuls et playlists (S.6, S.7) : le menu y servira plus tard sans changement.

## 4. Critères GIVEN / WHEN / THEN

Fichiers de test fictifs uniquement (`ZZ-TEST-*`, titres `DEMO-*`).

- **P1** GIVEN un fichier `ZZ-TEST-bipiste.mkv` à deux pistes audio (FR en premier et par défaut, EN ensuite) WHEN l'utilisateur ouvre le menu « Piste » THEN les deux pistes sont listées avec indice, langue, titre assaini, codec, canaux et fréquence, la piste active est marquée, la lecture continue pendant l'ouverture.
- **P2** GIVEN la lecture de la piste 1 WHEN l'utilisateur choisit la piste 2 THEN le son bascule en 150 ms au plus (CS15), sans recréer le décodeur vidéo, sans changer la position (écart d'image inférieur à 40 ms), et le bouton et la zone d'état annoncent la nouvelle piste.
- **P3** GIVEN une préférence « langue audio préférée = anglais » (`eng`) et un fichier FR (défaut) + EN, les deux jouables WHEN le fichier s'ouvre THEN la piste EN est jouée dès le début. GIVEN la même préférence et un fichier sans piste EN (FR par défaut, jouable) WHEN le fichier s'ouvre THEN la piste FR par défaut est jouée, sans avis.
- **P4** GIVEN un fichier à plusieurs pistes sans piste dans la langue préférée, dont la piste marquée « par défaut » est **jouable** WHEN il s'ouvre THEN c'est elle qui est jouée ; GIVEN qu'aucune n'est marquée par défaut WHEN le fichier s'ouvre THEN la première piste jouable est jouée (règle de la section 5, la même pour tous les fichiers).
- **P5** *(erreur : codec refusé)* GIVEN un fichier dont la piste 3 est en AC-3 (ou DTS, ou corrompue) WHEN l'utilisateur la choisit THEN un avis traduit FR/EN, sans chemin (C29), dit que la piste n'est pas prise en charge, **la piste précédente reste active**, la vidéo continue, aucun silence.
- **P6** *(erreurs de choix, trois frontières distinctes, un test chacune)*
  - **P6a (contrat IPC)** GIVEN un `SelectAudioTrack` (v6) dont le champ `track_id` (identifiant de piste du conteneur, `u32`) vaut 0, valeur réservée « invalide » (la borne remplace l'ancienne borne `track_index < MAX_TRACKS` de la v5, qui ne vaut plus que pour le nombre de pistes de `ProbeInfo`) WHEN le principal l'encode THEN l'encodage est refusé par `validate` (`message.rs:475`) et **rien n'est envoyé** ; GIVEN la même trame forgée arrivant au fils WHEN il la décode THEN le décodage est refusé par `validate` (`codec.rs:221`) **avant toute remise au gestionnaire du fils** ; dans les deux cas aucun effet sur la lecture **côté principal** (rien n'est envoyé) ; **côté fils**, aujourd'hui, un message inattendu ou refusé arrête le fils (`child_main.rs:265` : `_ => return StreamOutcome::Error`, puis sortie de code 2 à `:198`). **P.2 ajoute un rejet non fatal** : une sélection refusée renvoie une erreur typée au principal, la piste refusée n'est pas activée, **la lecture en cours continue inchangée** et le fils ne s'arrête pas ; ce comportement est testé en P.2 (un test : trame forgée ou refusée en cours de lecture, puis les blocs PCM suivants arrivent toujours).
  - **P6b (session, époque)** GIVEN un `SelectAudioTrack` d'une époque périmée WHEN le principal l'envoie THEN la session le refuse (`IpcError::EpochMismatch`, `session.rs:334`) ; rien n'est transmis.
  - **P6c (règle métier, fils audio)** GIVEN un `track_id` valide pour le contrat (non nul) mais qui désigne une piste qui n'est pas audio, ou qui n'existe pas dans le fichier ouvert WHEN le fils le reçoit THEN il répond une erreur typée par le rejet non fatal de P.2 (pas de panique, pas d'arrêt du fils), la lecture en cours n'est pas modifiée, rien du contenu n'est journalisé.
- **P7** *(erreur : défaut illisible à l'ouverture)* GIVEN un fichier dont la piste choisie automatiquement (P3, ou défaut du conteneur) est **illisible** (codec refusé ou corrompue) WHEN il s'ouvre THEN la piste jouable suivante dans l'ordre de la section 5 est essayée et un avis dit que la première a été écartée ; GIVEN qu'aucune piste n'est jouable WHEN le fichier s'ouvre THEN avis et vidéo sans son (comportement actuel). Un défaut **jouable** n'affiche aucun avis (P3, P4).
- **P8** *(sécurité, D10 et C47)* GIVEN un fichier dont un titre de piste dépasse 64 octets ou contient des caractères de contrôle ou BiDi, ou dont la sonde annonce plus de 64 pistes WHEN la sonde confinée et le principal le traitent THEN les titres sont assainis côté producteur, revalidés côté principal, jamais journalisés ; plus de 64 pistes est refusé (`TooManyTracks`, comportement existant).
- **P9** *(vie privée, scénarios complets)*
  - **P9a (cas positif, hors mode privé)** GIVEN la piste active est l'anglaise (`eng`) et le mode privé est inactif WHEN l'utilisateur clique « Utiliser English par défaut » THEN `preferences.toml` reçoit uniquement `audio_language = "eng"` (aucun autre champ modifié, aucun nom ni chemin de fichier, aucun indice de piste) ; le bouton mémorise **la langue de la piste active**, ni la langue de l'interface ni la préférence précédente.
  - **P9b (choix manuel, aucune écriture)** GIVEN la même situation WHEN l'utilisateur choisit simplement une autre piste dans la liste THEN aucun fichier n'est écrit et `audio_language` garde sa valeur ; la préférence ne change que par P9a (aucun champ éditable dans les préférences dans ce lot, décision du 16/12).
  - **P9c (mode privé)** GIVEN le mode privé actif WHEN le menu s'ouvre THEN le bouton « Utiliser ... par défaut » **n'est pas proposé** et rien n'est écrit, quel que soit le choix de piste.
  - **P9d (piste sans langue)** GIVEN la piste active n'a pas de langue connue WHEN le menu s'ouvre THEN le bouton n'est pas proposé (on ne mémorise pas « inconnue »).
- **P10** *(accessibilité et clavier)* GIVEN le menu ouvert WHEN l'utilisateur utilise Haut, Bas, Entrée, Échap THEN la sélection suit le clavier, Échap ferme et rend le focus au bouton « Piste » ; l'ouverture a un raccourci sans touche seule (D15, proposé : `Ctrl+Maj+A`) ; la piste non prise en charge est signalée par du texte, pas par la seule couleur.
- **P11** GIVEN un fichier à une seule piste audio WHEN le menu s'ouvre THEN il montre cette piste et dit qu'il n'y en a pas d'autre ; le bouton n'est jamais désactivé.
- **P12** *(préférences corrompues)* GIVEN un `preferences.toml` dont `audio_language` est absent, mal formé ou inconnu WHEN le lecteur démarre THEN la valeur par défaut « aucune préférence » s'applique et le fichier n'est pas réécrit (règle existante de `prefs.rs`).

## 5. Règle de choix de la piste à l'ouverture

1. Si une langue préférée est définie et qu'une piste **jouable** dans cette langue existe : la première de cette langue.
2. Sinon, la première piste marquée « par défaut » par le conteneur, si jouable (MKV : `FlagDefault`, 1 si absent ; MP4 : piste activée, voir P.1).
3. Sinon, la première piste audio jouable.
4. Sinon, pas de son et un avis (comportement actuel).

« Jouable » = codec pris en charge par le fils audio **et données lisibles** ; « illisible » = codec refusé **ou données corrompues** (flux tronqué, paquet invalide, première trame non décodable). La sonde, qui ne décode pas, ne le sait pas à l'ouverture : le principal essaie dans l'ordre et passe à la suivante sur refus (P7). La même règle sert au menu pour le marquage « Défaut ». Elle remplace le `default_track` implicite de `decode.rs:148` (qui se replie sur la première piste de codec connu) par une sélection explicite : le principal envoie le `track_id` de la piste choisie dans `SelectAudioTrack` (v6, section 5 ci-dessous).

**Indice et `track_id`** : l'indice du contrat (`SelectAudioTrack.track_index`, `ProbeInfo::tracks`) est un **rang parmi toutes les pistes** dans l'ordre du fichier, alors que Symphonia désigne une piste par `Track.id` (numéro de piste du conteneur : `track_ID` de `tkhd` en MP4, `TrackNumber` en MKV) et peut ne pas lister une piste qu'elle ne reconnaît pas. La sonde n'expose pas ce numéro. **Décision technique pour P.2 (retenue le 16/12, option préférée par la relecture)** : ajouter un champ `track_id` borné à `TrackInfo` (l'identifiant du conteneur, rempli par la sonde) et le transmettre jusqu'au décodeur, qui **valide côté fils** que cet identifiant existe, est une piste audio et est décodable (sinon P6c) ; le rang seul peut confondre deux pistes (piste non listée par Symphonia, ordre différent). C'est un changement de contrat : `PROTOCOL_VERSION` passe de 5 (`crates/utsushi-ipc/src/lib.rs:31`) à 6, avec ses tests de contrat et sa propre revue. Le sous-lot P.1 ne l'ajoute pas et ne change pas le contrat ; le remplissage de `track_id` par la sonde est une première étape de P.2.

## 6. Mémorisation du choix : revue vie privée

Décision Q4 reprise : **une seule langue préférée globale**, jamais une piste par fichier.

1. **Quelle donnée** : un code de langue ISO 639-2 en trois lettres minuscules (par exemple `fra`) ou « aucune ». Pas d'indice de piste, pas de nom ni de chemin de fichier, pas d'empreinte de fichier.
2. **Pourquoi** : retrouver la langue voulue d'un fichier à l'autre (finalité unique : choisir la piste à l'ouverture).
3. **Qui la voit** : l'utilisateur local. Elle n'est jamais envoyée sur le réseau (C18), jamais journalisée, jamais transmise aux processus confinés (le principal décide et n'envoie que le `track_id` de la piste, jamais la langue).
4. **Combien de temps** : tant que l'utilisateur ne la change pas ; pas d'expiration (c'est un réglage, pas une trace d'usage).
5. **Comment l'effacer** : « Réinitialiser les réglages » (supprime `preferences.toml`, `DONNEES-LOCALES.md`), ou supprimer le fichier. Écrite uniquement hors mode privé, et uniquement par un seul geste explicite : le bouton « Utiliser <langue de la piste active> par défaut » (P9).

Stockage : nouvelle clé `audio_language` dans `preferences.toml`, ce qui impose le **schéma en version 3** avec une migration en mémoire de 2 vers 3 (valeur « aucune ») ; un Utsushi plus ancien refusera ce fichier (comportement de `prefs.rs:132`, à signaler dans le CHANGELOG). Aucune nouvelle donnée n'est écrite par le choix manuel d'une piste : il ne vaut que pour le fichier ouvert et se perd à la fermeture. La valeur est contrôlée (trois lettres a-z ou absente) : aucun texte libre n'est enregistré.

## 7. Alternatives écartées

- **Mémoriser la piste par fichier** : écarté (Q4) : crée une trace de visionnage par fichier, la minimisation suffit avec une langue globale.
- **Mémoriser le dernier choix manuel comme préférence implicite** : écarté, une écriture silencieuse que l'utilisateur ne voit pas ; l'écriture est un geste explicite.
- **Fermer et rouvrir tout le fichier pour changer de piste** : écarté (écran noir, perte de fluidité, contraire à l'issue #6).
- **Choix dans le menu contextuel de la zone vidéo seulement** : écarté, la fenêtre fille vidéo passe au-dessus de Slint (D1) et le menu doit être accessible au clavier.
- **Touche à une seule lettre pour changer de piste** : écartée (D15).
- **Cycle de piste à chaque appui sans menu** : gardé en option de raccourci (P.4), car sans menu on ne voit pas la piste.
- **Décoder toutes les pistes et mixer à la volée** : écarté, coûte du CPU et de la mémoire sans besoin (D9).
- **Détecter la langue par analyse du son** : écarté, hors sujet et coûteux.

## 8. Coordination avec les sous-titres (issue #5)

Cadrée en parallèle par Sonnet-2 ; proposition à confirmer avec lui, non engageante :

- **Un seul bouton et un seul menu « Pistes »**, deux sections : « Audio » et « Sous-titres » (une ligne « Désactivés » en tête de la seconde). Un seul raccourci d'ouverture, un seul modèle de liste de pistes côté interface (`TrackInfo` y est déjà commun avec `TrackKind::Subtitle`, `message.rs:154`).
- **Deux préférences distinctes** : `audio_language` (ce lot) et une langue de sous-titres (lot #5), même schéma en version 3 si les deux sont livrés ensemble pour ne pas incrémenter deux fois.
- Les sous-lots P.1 (sonde enrichie) et le composant de menu peuvent être partagés ; la maquette de ce lot ne montre que la section Audio, **la section Sous-titres reste à définir par #5**.

## 9. Découpage en sous-lots

Chaque sous-lot : tests écrits d'abord, PR petite, CI verte, `CHANGELOG.md`.

- **P.1 Sonde enrichie** (`utsushi-analyze`, sans droit) : renseigner `codec`, `channels`, `sample_rate`, `default` et la langue pour MP4/MOV et MKV dans `TrackInfo`, indices et bornes validés (P8). Aucun changement d'interface. Critères : P1 (données), P8. Réalisé et relu dans une PR de code séparée : MKV remplit aussi la langue et le nom ; « par défaut » vaut `FlagDefault` en MKV et « piste activée » (bit 0 de `tkhd`) en MP4 ; le numéro de piste du conteneur (`track_id`) n'est pas ajouté (voir section 5).
- **P.2 Choix à l'ouverture et sélection dans le fils audio** : règle de la section 5, `track_id` du conteneur ajouté à `TrackInfo` et transmis jusqu'au décodeur (protocole v6, section 5), validé côté fils (`SelectAudioTrack` porte `track_id: u32` en v6, 0 refusé), **rejet non fatal** d'une sélection refusée (le fils ne s'arrête plus, la lecture continue inchangée, testé), traitement réel de `SelectAudioTrack` dans `child_main.rs` (au lieu de `=> {}`) avec rouverture du flux audio à la position courante, repli sur la piste précédente en cas de refus. Critères : P2, P4, P5, P6 (a, b, c), P7.
- **P.3 Menu de choix** (`utsushi-ui`, après validation de la maquette) : bouton « Piste », liste, clavier, annonces, textes FR/EN (C104, `traductions.rs`), avis de refus. Critères : P1, P10, P11.
- **P.4 Langue préférée** (`utsushi-store`, `utsushi-ui`) : clé `audio_language`, schéma v3 et migration, action « Utiliser <langue de la piste active> par défaut » (absente en mode privé ou sans langue connue), **sans champ éditable dans les préférences**. Critères : P3, P9a à P9d, P12.
- **P.5 Rattrapage** : raccourci de cycle, tests de bout en bout sous confinement D10, mesure de latence (50 ms de commande, 150 ms de bascule) et de fuites (10 changements de piste, 0 fuite de poignée, `LOT-SON.md:104`).

Ordre : P.1, P.2, P.3, P.4, P.5 ; P.1 et P.2 ne changent pas l'écran.

## 10. Décisions de l'utilisateur (16/12/2026) et question restante

1. **Mémorisation (ex-question 2) : décidé, OUI à la langue globale seulement.** Aucune mémoire de la piste par fichier (Q4 confirmée). Deux versions d'une même langue (original, audiodescription) ne se distinguent donc pas à l'ouverture : la règle de la section 5 s'applique.
2. **Écriture de la préférence (ex-question 3) : décidé, par le bouton explicite seulement** (« Utiliser ... par défaut ») : ni champ dans les préférences, ni écriture à un choix manuel de piste (critère P9b).
3. **Menu commun audio et sous-titres (ex-question 4)** : relayé à Sonnet-2, qui aligne le lot #5 sur un menu « Pistes » commun (section 8).
4. **Maquette (ex-question 1) : validée par l'utilisateur le 16/12/2026.** Le codage peut commencer par P.1 (sans écran), puis P.2 ; P.3 suit la maquette validée.

## 11. Non vérifié

- Aucun code lancé ni compilé : tout vient de la lecture du dépôt (références ci-dessus à relire si `main` a bougé).
- La mention « `default_track` retient la piste par défaut, à défaut la première » est le comportement documenté de Symphonia, non testé ici avec un fichier à deux pistes.
- La maquette n'a pas été vue avec un lecteur d'écran (Chromium seul pour la capture) ; la version anglaise vient après validation.
