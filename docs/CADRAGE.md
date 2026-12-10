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

## Décisions ouvertes

- **Licence** open source : à choisir (décision de l'utilisateur ; le dépôt passera en public ensuite).
- **Interface** : Slint, iced ou egui (critères : accessibilité, licence, poids).
- **Périmètre de la première version**.

## Étude de cadrage en cours

Sera complétée.
