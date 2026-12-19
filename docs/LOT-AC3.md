# Lot AC-3 / E-AC-3 (sous-lot S.2b de `docs/LOT-SON.md`)

Décision de l'utilisateur du 19/12 : forks miroirs figés, revue ciblée du décodeur, puis intégration.

## Intention

Lire le son AC-3 (Dolby Digital) et E-AC-3 (Digital Plus) des MKV et MP4, stéréo et 5.1 (7.1 si le décodeur le fournit), puis le ramener en stéréo par le downmix BS.775 existant (`crates/utsushi-audio/src/downmix.rs`). Jusqu'ici ces pistes étaient refusées (`UnsupportedAudioAc3`).

## Dépendances

- `oxideav-ac3` 0.0.13 et `oxideav-core` 0.1.44 (licence MIT, Rust pur ; `oxideav-ac3` ne contient pas de `unsafe` dans son code de décodage, `oxideav-core` en contient dans son module d'arène : `src/arena/mod.rs:159-160` (`unsafe impl Send/Sync`), `:189` (`alloc_zeroed`), `:204`, `:214`, `:528`, `:710`, et `src/arena/sync.rs`).
- Forks miroirs `GabrielFotoPoto/oxideav-ac3` (commit `a1aee47e354975cd557a0d72517a567157a704ba`, étiquette `v0.0.13`) et `GabrielFotoPoto/oxideav-core` (commit `698fa021dab5b67eaceec1b1d02ccb957833b429`, étiquette `v0.1.44`), sans aucune modification : code vérifié identique aux crates évaluées. Épinglés par `rev` complet dans `crates/utsushi-audio/Cargo.toml` ; `[patch.crates-io]` force `oxideav-core` sur le même fork (la crate AC-3 le demande à crates.io), dans `Cargo.toml` et `fuzz/Cargo.toml`.
- `deny.toml` : `allow-git` ne contient que ces deux dépôts. Dépendances transitives : `thiserror`, `serde_json` et leurs sous-dépendances, `bytemuck` (toutes sous licences déjà acceptées).
- `THIRD-PARTY-LICENSES` est généré à l'empaquetage par `cargo about` (`about.toml`, liste de licences alignée sur `deny.toml`, MIT acceptée) : pas de fichier à éditer dans le dépôt.

## Revue ciblée E.2 (chemin réellement appelé : `send_packet`, `receive_frame`)

- `unsafe` : aucun dans `oxideav-ac3` (un seul, dans un test de l'encodeur, non compilé dans notre usage). `oxideav-core` en contient dans l'arène (voir plus haut). Ce chemin arène n'est pas appelé par le décodeur : `oxideav-ac3` ne référence pas l'arène (aucune occurrence de `arena` dans `src/`), et nous n'utilisons que `send_packet` / `receive_frame` (`crates/utsushi-audio/src/ac3.rs`, `Ac3Decoder::decode_packet`), dont les trames sont des `AudioFrame` à `Vec<Vec<u8>>` (`oxideav-core/src/frame.rs:141-150`) ; `receive_arena_frame` n'est jamais appelé. Variables d'environnement `AC3_TRACE_*` lues par le décodeur : sans effet sur la sécurité, sans donnée sensible.
- Indices : 11 200 cas de fuzz (flux valides altérés et octets aléatoires) sans panique.
- Mémoire pilotée par le flux : proportionnelle à la taille du paquet (environ 19 fois ; 64 Mo d'un seul paquet de trames valides : pic de 1,2 Gio). Borné ici par un paquet à la fois, plafonné à 16 Kio (`MAX_AC3_PACKET_BYTES`) et par `MAX_PENDING_SAMPLES`.
- Boucles : aucune boucle non bornée observée (chaque tour consomme des octets) ; aucun blocage en fuzz.
- Changement de fréquence en cours de flux : le décodeur n'annonce pas de fréquence par trame. Contrôle ajouté (`packet_sample_rate`, lecture de `fscod`/`fscod2` de la première trame du paquet) ; un changement donne `CorruptMedia`.
- Changement du nombre de canaux en cours de flux : passait sans signal (6, 2, 6) ; le nombre est figé à la première trame et tout écart donne `CorruptMedia`.
- 7.1 : l'ordre de sortie du décodeur (FL FC FR SL SR LFE BL BR) diffère de l'ordre WAVE attendu ; remis dans l'ordre. Sur les vrais 7.1 E-AC-3 évalués, le décodeur ne sort que 6 canaux (sous-flux dépendant ignoré) : lus comme du 5.1.
- Verdict : aucun bloquant, sous réserve de ces garde-fous.

## Hors périmètre

Atmos (JOC) : jamais activé, cœur 5.1 lu. Flux AC-3 brut hors conteneur (reste refusé). Passthrough S/PDIF ou HDMI, DTS, TrueHD. DRC et `dialnorm`. Correction de l'écart de bruit haute fréquence du décodeur (non bit-exact : rapport signal/bruit de 30 à 54 dB contre une référence). Avis juridique #15 sur les brevets (aucun avis rendu). Seul le contrôle de fréquence sur la première trame d'un paquet est fait (un paquet hostile contenant plusieurs trames de fréquences différentes n'est pas détecté ; effet : hauteur erronée, sans risque mémoire).

## Critères (chacun est un test de `crates/utsushi-audio/tests/ac3_eac3.rs`, données fictives `ZZ-TEST-lotac3-*`)

- GIVEN un MKV E-AC-3 5.1 (ou AC-3 5.1) WHEN il est décodé THEN 6 canaux en ordre WAVE, 48 kHz, FL et FC portent le signal, les autres canaux sont muets.
- GIVEN un MKV E-AC-3 stéréo WHEN il est décodé THEN 2 canaux, chemin stéréo inchangé.
- GIVEN un 5.1 décodé WHEN le downmix BS.775 s'applique THEN stéréo conforme (R = 0,707 x FC).
- GIVEN un 7.1 dans l'ordre du décodeur WHEN il est remis en ordre THEN ordre WAVE.
- GIVEN un 7.1 déclaré décodé sur 6 canaux WHEN le nombre de canaux est négocié THEN chemin 5.1 sans erreur ; 3, 5, 7 ou 9 canaux : `UnsupportedAudio`.
- GIVEN une trame de fréquence différente (ou un nombre de canaux changé) WHEN elle est décodée THEN la session s'arrête aussitôt en `CorruptMedia`, sans la tolérance de 8 paquets réservée aux paquets simplement illisibles (test au niveau session, `tests/ac3_garde_fous.rs`).
- GIVEN un décodeur qui n'émet que des évènements non audio WHEN un paquet est décodé THEN la lecture s'arrête après 64 sorties (`LimitExceeded`).
- GIVEN un E-AC-3 déclaré à 8, 5 ou 7 canaux mais décodé sur 6 WHEN la session s'ouvre THEN 6 canaux, chemin 5.1 (fixture synthétique modifiée) ; un décodeur qui sort 5 ou 7 canaux : `UnsupportedAudio`.
- GIVEN un paquet de plus de 16 Kio WHEN il est décodé THEN `LimitExceeded`, sans décodage.
- GIVEN des paquets aléatoires ou un fichier altéré WHEN ils sont décodés THEN ni panique ni blocage, erreur typée ou fin propre, sortie bornée.
- Non-régression : tests AAC, FLAC, Vorbis, MP3 existants inchangés.

## Non vérifié

- Délai d'amorçage (priming) : `docs/LOT-SON.md` prévoit 256 échantillons à retirer en AC-3. Aucun retrait n'est fait ici (`priming_remaining` reste à 0 pour l'AC-3) et la valeur exacte du décodeur n'a pas été mesurée : un décalage de l'ordre de 5 ms est possible au début de la lecture. Pas de correctif dans ce lot.
- 7.1 réel : les décodages réels évalués sortent en 6 canaux ; le remap 8 canaux n'est testé que sur données synthétiques.
- Fuzzing libFuzzer long de `decode_ac3` (graines atteignant la borne de 16 Kio et d'autres fréquences, mais pas de campagne longue).

## Alternatives écartées

- Décodeur Media Foundation AC-3 : non évalué ici (le cadrage `docs/CADRAGE.md` le laisse à vérifier) ; `oxideav-ac3` tourne dans le fils confiné sans dépendre de l'OS.
- Dépendre des crates publiées sur crates.io : pas de contrôle sur un dépôt très jeune ; le fork figé épinglé par `rev` garantit l'octet près le code revu.

## Vie privée (5 questions)

- Quelle donnée : le son du fichier ouvert, en mémoire du fils confiné. Pourquoi : le lire. Qui la voit : le fils audio, puis la sortie son. Combien de temps : le temps de la lecture, rien n'est écrit. Comment l'effacer : fermer le fichier ; aucune donnée persistante, aucun chemin ni journal.
