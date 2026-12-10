# Cadrage initial d'Utsushi

Statut : réflexion, aucun code. Document vivant, mis à jour par pull request.

## Intention

Un lecteur vidéo simple à utiliser, sobre en ressources, très accessible, avec un haut niveau de sécurité et de respect des données personnelles. Usage personnel et professionnel, licence open source. Windows, macOS et Linux.

## Hors périmètre (à ce stade)

- Aucun code n'est écrit : ce document ne décrit que des besoins et une piste.
- Pas de bibliothèque multimédia, de gestion de playlists en ligne, de streaming ni de service en ligne.
- Pas de télémétrie, de compte ni de réseau par défaut.
- Pas d'extensions exécutables (les thèmes sont des données, pas du code).

## Besoins exprimés

Chaque besoin a une issue dans le dépôt (milestone « Cadrage »).

1. **Plusieurs langues** : interface traduisible (i18n), français et anglais au minimum.
2. **Personnalisation de l'interface** par thèmes et templates, **sans code exécutable** : uniquement des fichiers de données déclaratifs.
3. **Indicateur continu du débit** vidéo et audio, affichable à la demande.
4. **Sous-titres** : pistes externes et intégrées, style lisible et réglable.
5. **Choix des pistes audio** : sélection de la langue ou de la piste, mémorisation du choix.
6. **Bonne gestion du son sur installation stéréo** (besoin prioritaire). Les pistes 5.1 rendent souvent les effets plus forts que les voix une fois réduites en stéréo. Il faut donc :
   - un downmix correct qui remonte le canal central (voix) ;
   - un mode « voix claires » ;
   - un mode « nuit » (compression de la dynamique) ;
   - la prise en compte des métadonnées de volume des fichiers ;
   - une normalisation du volume entre fichiers.
7. **Accessibilité** : ergonomie très accessible, y compris aux technologies d'assistance (lecteurs d'écran), au clavier seul et aux contrastes élevés.
8. **Sécurité** : décodage de fichiers non fiables isolé, surface d'attaque minimale.
9. **Vie privée** : aucune télémétrie, aucun réseau par défaut, pas de donnée personnelle dans les journaux.

## Critères (exemples, à compléter par lot)

- GIVEN un fichier en 5.1 lu sur une sortie stéréo WHEN le mode « voix claires » est actif THEN le canal central est remonté par rapport aux effets.
- GIVEN un thème contenant un fichier non déclaratif WHEN il est chargé THEN il est refusé et aucun code n'est exécuté.
- GIVEN une installation par défaut WHEN le lecteur est lancé THEN aucune connexion réseau n'est ouverte.
- GIVEN un fichier vidéo corrompu ou malveillant WHEN le décodage échoue THEN seul le processus de décodage s'arrête et le lecteur reste utilisable.

## Piste technique recommandée (à confirmer par l'étude)

Moteur **hybride** :

- conteneurs, audio, AV1 et sous-titres en Rust ;
- décodage matériel fourni par le système pour H.264 et HEVC : Media Foundation (Windows), VideoToolbox (macOS), VA-API (Linux) ;
- rendu avec wgpu ;
- décodage isolé dans un processus sans droits ;
- aucun réseau ni télémétrie par défaut ;
- accessibilité via AccessKit.

## Alternatives écartées

- **libmpv / FFmpeg** : bibliothèques en C, surface d'attaque importante.
- **GStreamer** : lourd en dehors de Linux.
- **Moteur 100 % maison avec codecs H.264/HEVC réécrits** : des années de travail et des brevets.

## Décisions prises

Décisions validées par l'utilisateur le 2026-12-10. Une issue par décision (milestone « Cadrage », libellé `decision`), fermée avec la décision citée.

| Décision | Choix retenu | Date | Statut | Issue |
|---|---|---|---|---|
| Licence | GPL-3.0-or-later (cohérence avec Kikan) ; texte officiel dans `LICENSE` | 2026-12-10 | validée par l'utilisateur | [#13](https://github.com/GabrielFotoPoto/utsushi/issues/13) |
| Ordre des systèmes | Windows d'abord, puis macOS, puis Linux | 2026-12-10 | validée par l'utilisateur | [#14](https://github.com/GabrielFotoPoto/utsushi/issues/14) |
| Codecs à brevets (H.264, HEVC, etc.) | uniquement via le décodage du système ou un module optionnel que l'utilisateur installe lui-même, jamais téléchargé automatiquement ; avis juridique avant toute publication | 2026-12-10 | validée par l'utilisateur | [#15](https://github.com/GabrielFotoPoto/utsushi/issues/15) |
| Données par défaut | reprise de lecture et fichiers récents activés, désactivables et effaçables ; aucun réseau ni télémétrie par défaut | 2026-12-10 | validée par l'utilisateur | [#19](https://github.com/GabrielFotoPoto/utsushi/issues/19) |

## Décisions ouvertes

Une issue par décision (milestone « Cadrage », libellé `decision`). Recommandation de l'étude dans la deuxième colonne.

| Décision | Recommandation | Issue |
|---|---|---|
| Moteur | hybride par étapes | [#11](https://github.com/GabrielFotoPoto/utsushi/issues/11) |
| Interface | après le spike, a priori Slint | [#12](https://github.com/GabrielFotoPoto/utsushi/issues/12) |
| Isolation | IPC et processus séparé dès le début | [#16](https://github.com/GabrielFotoPoto/utsushi/issues/16) |
| Accessibilité | critères mesurables et testeur humain | [#17](https://github.com/GabrielFotoPoto/utsushi/issues/17) |
| Audio par défaut | BS.775 neutre, « voix claires » en un clic, -23 LUFS | [#18](https://github.com/GabrielFotoPoto/utsushi/issues/18) |
| Moyens | à définir (développeurs, signature de code, langues de départ) | [#20](https://github.com/GabrielFotoPoto/utsushi/issues/20) |

Le périmètre de la première version se décide avec la feuille de route ci-dessous.

## Étude de cadrage (2026-12-10)

### Verdict

La piste hybride est **tenable, avec trois corrections** :

1. Il n'existe pas de décodeur H.264/HEVC mûr en Rust (OpenH264 est en C++ seulement). H.264 et HEVC passent par le décodeur du système ; AV1 passe par dav1d ou rav1d.
2. Linux est le maillon faible : libva 0.1.5, cros-codecs 0.0.6 et vk-video 0.3.1 sont très jeunes.
3. Le décodage matériel limite l'isolation. Trois processus sont nécessaires :
   - **principal** : fenêtre, audio, traitement du signal ;
   - **analyse, sans aucun droit** : démultiplexage, parseurs, décodeurs logiciels ;
   - **décodage matériel, restreint**.

   Cela impose de partager des textures GPU entre processus : en copie, un flux 4K NV12 à 60 images par seconde représente environ 746 Mo/s.

### Briques

- **Symphonia 0.6.1** (MPL-2.0) : démultiplexage MP4 et MKV, audio. Pas de vidéo, ni Opus, HE-AAC, AC-3 ou DTS.
- **oxideav-ac3 0.0.12** : AC-3 et E-AC-3 en Rust, très jeune.
- **cpal, rubato, ebur128, wgpu** : matures.
- **Sous-titres** : écrire SRT, WebVTT et un sous-ensemble d'ASS sur cosmic-text.

### Interface

- **Slint 1.19.1** : AccessKit en option, traductions intégrées ; GPL-3.0, ou royalty-free, ou licence commerciale.
- **egui/eframe 0.38** : AccessKit par défaut.
- **iced** : écarté, l'issue d'accessibilité #552 est ouverte.
- **Spike** de 1 à 2 semaines, Slint contre egui, avec NVDA, VoiceOver et Orca.

### Brevets (pas un avis juridique)

- Libres : AV1, VP9, Opus, Vorbis, FLAC.
- AC-3 : brevets expirés en 2017 (sources secondaires).
- OpenH264 : couverture seulement pour le binaire fourni par Cisco, pas pour une compilation maison.
- HEVC : via l'OS (extension du Store sous Windows).

### Isolation

- Windows : AppContainer.
- macOS : service XPC sandboxé.
- Linux : Landlock et seccomp.

### Son (priorité)

Downmix propre à Utsushi, en chaîne flottante :

- Lo/Ro selon BS.775 (coefficient 0,707) ;
- canal central renforcé par paliers ;
- DRC et dialnorm AC-3 et E-AC-3 ;
- mode nuit ;
- EBU R128, cible -23 LUFS ;
- limiteur ;
- rééchantillonnage.

### Vie privée et sécurité

- **Vie privée** : aucune télémétrie ni réseau par défaut. Reprise de lecture 365 jours, récents 10 entrées, cache de sonie 90 jours, mode privé ; tout est désactivable et effaçable.
- **Sécurité** : processus sans droits, fuzzing, IPC borné, thèmes en données seules, `cargo deny`.

### Feuille de route (estimations non mesurées)

| Piste | Contenu | Durée estimée |
|---|---|---|
| 0 | Spikes | 3 à 4 semaines |
| 1 | Premier lecteur MP4/MKV sous Windows, puis macOS (environ 6 semaines), puis Linux (environ 8) | 14 à 18 semaines pour Windows |
| 2 | Isolation, ASS, chapitres, AC-3 | 10 à 16 semaines |
| 3 | HDR, sous-titres bitmap, passthrough, décodeurs maison, séparation de voix | non estimé |

### Vérifié

Vérifié par l'étude le 2026-12-10 : versions et licences de Symphonia 0.6.1, oxideav-ac3 0.0.12, ebur128, rubato, Slint 1.19.1 et egui/eframe 0.38, absence de décodeur H.264/HEVC mûr en Rust, limites fonctionnelles de Symphonia, état de l'issue d'accessibilité #552 d'iced, couverture de brevets d'OpenH264.

### Non vérifié

- Les versions de libva, cros-codecs et vk-video, citées par le rapport de l'étude sans contrôle séparé ici.
- Toutes les durées de la feuille de route.
- Le comportement de VideoToolbox sous le sandbox macOS.
- L'expiration des brevets AC-3 (sources secondaires seulement) ; plus généralement, tout le point sur les brevets, qui n'est pas un avis juridique.
- Les coûts de partage de textures GPU entre processus (le chiffre de 746 Mo/s est un calcul de copie, pas une mesure).
- L'accessibilité réelle de Slint et d'egui avec les lecteurs d'écran (objet du spike).
- La maturité d'oxideav-ac3 sur des fichiers réels.
