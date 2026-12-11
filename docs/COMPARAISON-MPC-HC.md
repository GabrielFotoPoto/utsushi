# Comparaison avec MPC-HC (inspiration fonctionnelle)

Statut : synthèse du 2026-12-11 de trois avis (Claude-Fable, Gemini-Neon-3, Gemini-Carbon) qui ont comparé **MPC-HC** (`clsid2/mpc-hc`) à Utsushi. **Aucun code de MPC-HC n'est repris** (licence GPL, projet différent) : seule l'idée de fonction est empruntée. Les avis ne sont pas dans le dépôt ; cette page en garde la substance, et chaque fonction retenue devient une issue qui renvoie ici.

## Décision de l'utilisateur (2026-12-11)

« Les 4 points structurants + souris de base, le reste en issues lots 2 à 4 ». Dans le lot 1 ([LOT-1.md](LOT-1.md), critères C39 à C43) :

1. table d'actions nommées (clavier et souris passent par des identifiants d'action) ;
2. anti-veille de l'écran pendant la lecture seulement ;
3. grammaire de ligne de commande pensée pour l'instance unique, et préférences versionnées ;
4. note de conception sur l'affichage par-dessus la vidéo ([SUPERPOSITION.md](SUPERPOSITION.md)) ;
5. souris de base : clic, double clic, molette, curseur masqué en plein écran.

L'**instance unique** elle-même n'entre pas au lot 1 : seule la grammaire de la commande y est figée (voir LOT-1.md, « Décision du 2026-12-11 (MPC-HC) »).

## Points propres à Gemini-Carbon (état du code fusionné)

- Vidéo dans une fenêtre fille wgpu au-dessus de Slint : texte par-dessus la vidéo à décider avant 1.7 (réponse : [SUPERPOSITION.md](SUPERPOSITION.md)).
- IPC de 1.2 déjà clos (`docs/IPC.md`) : `MAX_FRAME_LEN` de 256 octets, sonde à une piste sans pistes ni chapitres, pool implicite NV12 8 bits (pas de `PixelFormat` P010 ni de SAR), seek par `Open` complet. Protocole versionné, donc **version 2 au lot 2**, en séparant `Open` et `Seek`.
- Actions nommées (`ActionId`, clavier et souris) et version dans le fichier de préférences (C31 refuse les clés inconnues).
- `SetThreadExecutionState` en lecture dès 1.7 ; filtre d'exclusion de vie privée (dossiers exclus) pour les récents et la reprise.

## Fonctions retenues, par lot (une issue GitHub chacune, label `enhancement`)

| Lot | Fonction |
|---|---|
| 2 | IPC version 2 (`Open` et `Seek` séparés, mode de seek, format de pixel, SAR, pistes et chapitres) |
| 2 | Instance unique et transmission de la commande à l'instance déjà lancée |
| 2 | Navigation dans le temps : sauts réglables, début et fin, aller à un temps, temps restant ou écoulé |
| 2 | Image par image vers l'avant |
| 2 | Fichier suivant et précédent du dossier, ouvrir l'emplacement, fermer sans quitter |
| 2 | Boucle A-B, boucle du fichier, action de fin de lecture |
| 2 | Vitesse de 0,25x à 4x avec correction de hauteur (horloge à taux variable) |
| 2 | Volume : molette, muet, touches multimédia (SMTC) |
| 2 | Fenêtre : toujours au-dessus, position et taille mémorisées, plein écran au démarrage, vue minimale |
| 2 | Filtre d'exclusion de vie privée (dossiers exclus) pour récents et reprise |
| 2 | Superposition de texte : micro-spike de la fenêtre transparente, puis OSD |
| 3 | Rotation, miroir, rapport forcé, zoom et rognage |
| 3 | Capture d'image |
| 3 | Chapitres |
| 3 | Liste de lecture légère (dossier, glisser-déposer, M3U local) |
| 3 | Raccourcis et gestes réglables (sur la table d'actions du lot 1) |
| 4 | Image par image vers l'arrière |
| 4 | Associations de fichiers (avec l'installeur) |
| 4 | Aperçu miniature au survol de la barre de position |
| 4 | Réglages d'image (luminosité, contraste, teinte, saturation) |
| 4 | HDR et profils ICC |
| 4 | Favoris et barre de commandes personnalisable (à cadrer, données personnelles) |

Fonctions couvertes par des issues **existantes** (commentées, pas dupliquées) : indicateur de débit, informations techniques et statistiques (#4) ; sous-titres : délai, forcés, double sous-titre, chargement automatique (#5) ; pistes audio : délai audio, pistes externes, langues préférées (#6) ; colorimétrie (#25, lien avec les réglages d'image).

## Écartés

Réseau et ce qui l'impose (serveur web, `/slave`, flux par URL, yt-dlp, téléchargement de sous-titres, mise à jour automatique, rapport de plantage envoyé : zéro réseau, C18, #31) ; filtres DirectShow, shaders et plugins externes (pas de code exécutable chargé, D8) ; DVD, Blu-ray, télévision, capture ; archives RAR ; extinction du poste en fin de lecture ; zone de notification, priorité de processus, afficheur Logitech, rendu D3D exclusif et rendus anciens.

## Non vérifié

Les trois avis s'appuient sur la documentation, la version 2.8.6 et les ressources d'interface de MPC-HC, pas sur une lecture complète de son code ni de son journal des changements. Fable n'a lu que `LOT-1.md` et `CADRAGE.md`, pas le code fusionné de 1.2 à 1.6. Les tailles de lot sont celles des avis, non mesurées.
