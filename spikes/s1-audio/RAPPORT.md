# Rapport du spike S1 : audio sans interface

Date : 2026-12-11. Machine : Windows 11, AMD Ryzen 9 9950X3D, binaire `--release`. Programme de test : 60 s de 5.1 synthétique à 48 kHz (voix synthétique sur le centre, bruit rose sur les effets, sinus 50 Hz sur le LFE), généré par le code. Reproduction : voir le [README](README.md).

## Verdict (15 lignes)

1. **GO** pour la chaîne de sonie : downmix BS.775, « voix claires », EBU R128 (`ebur128`), limiteur vraie crête. Les 11 critères de `tests/criteres.rs` passent ; sonie à -23, -18 et -16 LUFS mesurée à 0,00 LU de la cible, vraie crête à -7,3, -2,3 et -1,07 dBTP (plafond -1 dBTP tenu).
2. **GO** pour `rubato` (FFT, 44,1 kHz vers 48 kHz) : rapport signal/résidu supérieur à 128 dB sur un sinus de 1 kHz, 0,05 % d'un cœur.
3. **GO** pour la sortie Windows (`cpal` 0.18 sur WASAPI partagé) : 4 s à 48 kHz stéréo f32, 399 rappels de 480 images (10 ms), 0 erreur, 0 sous-alimentation ; 44,1 kHz accepté tel quel sur un périphérique réglé à 96 kHz (conversion par le moteur Windows, qualité non mesurée).
4. **GO PARTIEL** pour les décodeurs multicanal : voir le tableau. Symphonia 0.6.1 décode FLAC, Vorbis et PCM en 5.1 et 7.1 ; `oxideav-ac3` décode AC-3 et E-AC-3. **NO-GO** pour AAC multicanal (Symphonia refuse plus de 2 canaux), DTS, TrueHD et Opus : aucun décodeur dans les briques citées par le cadrage.
5. Coût CPU de toute la chaîne (hors décodage) : 0,90 % d'un cœur en temps réel ; le décodage AC-3 5.1 coûte environ 0,6 % (180 fois le temps réel).

## Décodeurs multicanal (fichiers de 20 s générés par le code, encodés puis décodés de référence par ffmpeg 9.1)

SNR = rapport signal/erreur entre le décodage Utsushi et celui de ffmpeg, par canal, après alignement.

| Fichier | Résultat | Détail |
|---|---|---|
| FLAC 5.1 et 7.1 (Symphonia) | OK, identique au bit près | SNR > 330 dB, ordre des canaux correct |
| Vorbis 5.1 (Symphonia) | OK | SNR 139 dB, ordre des canaux correct (le réordonnancement propre à Vorbis est fait) |
| WAV flottant 5.1 (Symphonia) | OK | aller-retour exact |
| AC-3 et E-AC-3 5.1, flux brut, MP4, MKV (oxideav-ac3) | OK sur contenu tonal : SNR 98 à 108 dB | sur du bruit rose et de la voix : SNR 22 dB (FL, FR), 39 dB (FC) ; cause non vérifiée (hypothèse : le bruit de remplissage `bap=0` n'est pas normatif) |
| AC-3 dans MP4 et MKV | OK : Symphonia démultiplexe, `oxideav-ac3` décode | 256 échantillons de latence d'amorçage à retirer par le lecteur (5,3 ms) |
| AAC 5.1 et 7.1 en M4A | **ÉCHEC** : « aac too complex » (5.1), « invalid channel configuration » (7.1) | le décodeur AAC de Symphonia refuse plus de 2 canaux et tout SBR (`symphonia-codec-aac`, `mod.rs:91-96`) |
| Opus 5.1 (MKA) | **ÉCHEC** : codec non couvert | pas de décodeur Opus dans Symphonia 0.6.1 |
| TrueHD 5.1 (MKA) | **ÉCHEC** : codec non couvert | idem |
| DTS 5.1 (flux brut) | **ÉCHEC** : conteneur non reconnu | idem |

Tous les échecs renvoient une erreur explicite (jamais un silence), testé par `fichiers_invalides_donnent_une_erreur`.

## Rapport voix / effets (sonie intégrée EBU R128 des pistes séparées, pendant la scène d'action)

| Réglage | Voix (LUFS) | Effets (LUFS) | Voix moins effets (dB) |
|---|---|---|---|
| BS.775 neutre | -27,7 | -12,9 | -14,9 |
| Voix claires +3 dB | -24,7 | -12,9 | -11,9 |
| Voix claires +6 dB | -21,7 | -12,9 | -8,9 |
| LFE à -10 dB avec passe-haut 120 Hz ou 10 Hz | -27,7 | -12,9 / -12,8 | -14,9 / -15,0 |
| +3 dB et compression 2:1 ou 3:1 | -25,7 / -27,9 | -13,7 / -16,0 | -11,9 / -12,0 |

La compression liée n'améliore pas le rapport voix/effets (elle baisse voix et effets de la même quantité) ; elle réduit l'écart entre scènes : écart de sonie entre dialogue et action après la chaîne complète à -18 LUFS : 15,0 LU (neutre), 12,0 (+3 dB), 11,1 (+3 dB, 2:1), 8,9 (+3 dB, 3:1). La sonie LUFS pondère très peu les graves : elle ne voit presque pas l'effet du LFE sur le masquage des voix.

## Normalisation : estimation précoce

Programme qui commence par 20 s de dialogue calme, puis 20 s d'action forte (sonie intégrée -15,1 LUFS) : un gain calculé sur les 3 ou 10 premières secondes laisse **12,6 LU d'erreur** sur la sonie finale ; sur 30 s l'erreur est de 0,1 LU. L'estimation précoce seule est donc insuffisante ; la décision « métadonnées d'abord, mesure complète en tâche de fond » est confirmée.

## CPU et latences (médiane, 60 s de 5.1)

| Étage | Temps | % d'un cœur en temps réel |
|---|---|---|
| Downmix 5.1 vers stéréo | 4,9 ms | 0,01 |
| Compresseur | 31,9 ms | 0,05 |
| Mesure `ebur128` (I, LRA, vraie crête) | 63,5 ms | 0,11 |
| Limiteur vraie crête (x4), blocs de 480 | 413,6 ms | 0,69 |
| Chaîne complète | 541,6 ms | 0,90 |
| `rubato` 44,1 vers 48 kHz / 96 vers 48 kHz | 31,3 / 36,1 ms | 0,05 / 0,06 |
| Symphonia, WAV flottant 5.1 | 41,7 ms | 0,07 |
| `oxideav-ac3`, AC-3 5.1 | 111 ms pour 20 s | 0,56 |

Latences : limiteur 3,15 ms (3 ms d'anticipation) ; sortie Windows annoncée à 33 ms (rappel de 10 ms) sur le périphérique par défaut de cette machine, un périphérique virtuel (SteelSeries Sonar), donc non représentatif d'une carte réelle. WASAPI en mode partagé ignore la taille de tampon demandée (64, 128 ou 256 images : toujours 480).

## Sécurité et dépendances

- `cargo deny check` : advisories, bans, licences et sources OK (`deny.toml` du spike, liste de licences fermée). `cargo clippy -- -D warnings` : 0 avertissement. Aucun `unsafe` dans le code du spike.
- Dépendances directes : les cinq du cadrage (`symphonia` avec `wav pcm flac ogg vorbis mkv isomp4 aac`, `ebur128`, `rubato`, `cpal`, `oxideav-ac3`) plus **`oxideav-core`**, imposée car `oxideav-ac3` ne ré-exporte pas les types de son interface publique. À valider.
- `unsafe` dans les dépendances (comptage de lignes contenant le mot) : `ebur128` 44, `rubato` 54, `oxideav-core` 11, `oxideav-ac3` 1 (Symphonia l'interdit : `forbid(unsafe_code)`). `ebur128` et `rubato` ne traitent que du PCM déjà décodé ; `oxideav-ac3` et `oxideav-core` lisent des flux non fiables : à garder dans le processus de décodage.
- `oxideav-ac3` est en version 0.0.12 (très jeune, MIT) : prévoir un test de robustesse (fuzzing) sur des flux malformés avant de l'adopter ; non fait ici.

## Non vérifié

- Aucune écoute : la voix est synthétique, l'intelligibilité n'est mesurée qu'en sonie relative ; les valeurs +3 et +6 dB sont à confirmer à l'oreille. Aucun son audible n'a été joué (la sonde joue du silence).
- Un seul périphérique de sortie (virtuel) ; macOS et Linux non testés ; E-AC-3 7.1, JOC, dialnorm et DRC non exercés ; coefficients du downmix 7.1 (0,5) : choix du spike, pas une norme.
- L'inventaire des codecs audio des fichiers réels de l'utilisateur n'est pas fait (règle : aucun fichier personnel).
- Performances en profil `debug` non mesurées ; la mesure de fond `ebur128` a été chronométrée en une passe, pas en flux.
- La cause de l'écart de 22 dB d'AC-3 sur du bruit n'est pas établie ; la limite de 250 lignes du cadrage est dépassée (environ 880 lignes de source, 200 de tests) : le spike couvre aussi le limiteur et la sonde de sortie.
