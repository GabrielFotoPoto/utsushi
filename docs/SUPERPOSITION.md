# Afficher du texte par-dessus la vidéo (note de conception)

Statut : note de conception, **aucun code** (2026-12-11). Elle répond au point soulevé par la relecture de Gemini-Carbon sur la comparaison avec MPC-HC : sous-titres, OSD (messages brefs : « Volume », « +5 s ») et indicateur de débit se dessinent **par-dessus** la vidéo, or la vidéo est dans une fenêtre fille wgpu qui passe **toujours au-dessus** de la scène Slint (D1, [lot 1](LOT-1.md)). MPC-HC est une inspiration fonctionnelle seulement : aucun de ses codes n'est repris (GPL).

## Contrainte (mesurée)

- La fenêtre fille de la vidéo est de classe `STATIC` et laisse passer la souris (`HTTRANSPARENT`) : les clics atteignent la fenêtre du principal (`spikes/s4-composition/README.md:38`).
- Rien de Slint ne peut se superposer à la fenêtre fille. La barre du plein écran passe par **une seconde fenêtre Slint possédée, sans activation**, créée une fois puis masquée et remontrée (C37, `spikes/c37-fenetre-possedee/README.md:27`).
- L'interface entière tourne sur le moteur logiciel de Slint (D1).
- Au lot 1, **rien d'autre n'est dessiné sur la vidéo** : pause et erreurs remplacent la zone vidéo (maquette, choix validés le 2026-12-11).

## Options

| | A. Couche dans la passe wgpu (`utsushi-render`) | B. Fenêtre possédée transparente, comme la barre de C37 |
|---|---|---|
| Principe | le texte est rendu en pixels (RGBA) par ailleurs, envoyé comme texture et mélangé (alpha) à la vidéo dans la même passe, image par image | une fenêtre Slint à fond transparent, sans activation, insensible à la souris (`WS_EX_TRANSPARENT`), posée sur la zone vidéo ; Slint dessine le texte |
| Qui dessine le texte | à décider : soit le principal rend un composant Slint hors écran avec le moteur logiciel (non essayé), soit une bibliothèque de texte (**nouvelle dépendance**, à approuver) ; pour les sous-titres en images (PGS, VobSub) : les bitmaps du fichier, sans police | Slint (polices, retours à la ligne, écriture de droite à gauche, styles) : aucune dépendance de plus |
| Synchronisation | parfaite avec l'image (même passe, même présentation) ; suit tout seul le redimensionnement, le plein écran et le changement d'écran | à maintenir : position et taille suivies à chaque déplacement, redimensionnement et changement de densité (DPI) ; un sous-titre peut paraître une image en retard |
| Coût d'écriture | élevé : chemin de téléversement de texture, deuxième pipeline (blend), mise en forme du texte à écrire ou emprunter | faible : même fabrique de fenêtre possédée que C37, un paramètre « transparente » de plus |
| Coût d'exécution | une petite texture par changement de texte, une passe de plus : négligeable | une fenêtre de plus composée par le gestionnaire de fenêtres ; **non mesuré** (la mesure C37 portait sur une barre opaque) |
| Risques | dépendance de texte ; deux rendus du texte (Slint pour l'interface, autre chose pour la vidéo), donc deux apparences à accorder | transparence par pixel avec le moteur logiciel de Slint **non essayée** ; focus et activation (déjà éprouvés par C37) ; scintillement possible à la superposition |
| Interface au clavier | inchangée | une fenêtre de plus, mais sans activation, donc hors ordre de focus |

## Recommandation

**Option B, avec une seule fenêtre possédée transparente et insensible à la souris** pour tout le texte superposé (OSD, indicateur de débit, sous-titres texte), à introduire au **lot 2** (OSD avec le volume) puis au lot 3 (sous-titres). Raisons : aucune dépendance de plus (règle du projet), même mécanisme que la barre de C37 déjà mesuré, et le texte de l'interface et celui de la superposition restent rendus par le même moteur (mêmes polices, mêmes langues, même thème). L'option A reste le repli si la transparence se révèle fragile, et **le choix naturel des sous-titres en images** (PGS, VobSub), qui sont déjà des bitmaps : elle n'est donc pas écartée, elle est repoussée.

**Ce que le lot 1 doit seulement ne pas empêcher (aucun jour de plus) :**
1. La fabrique de fenêtre possédée sans activation de 1.7 (barre de C37) prend un **paramètre « transparente »** (inutilisé au lot 1) plutôt que de coder la barre en dur.
2. `utsushi-render` expose **une seule passe vidéo** dont la sortie reste un rectangle connu (`geometry::fit_rect`) : la fenêtre de superposition se cale sur ce rectangle ; rien dans la passe n'interdit d'y ajouter plus tard une couche A.
3. Aucune API ne suppose que le principal est le seul à dessiner dans la zone vidéo.

**À mesurer avant de coder au lot 2 (micro-spike d'une demi-journée) :** une fenêtre possédée transparente sans activation au-dessus de la fenêtre fille, avec le moteur logiciel de Slint : alpha par pixel correct, aucun scintillement à 60 i/s, suivi d'un redimensionnement, plein écran, deux densités d'écran, coût CPU. Si la transparence ne tient pas : option A, avec décision explicite sur la dépendance de texte.

## Non vérifié

- La transparence par pixel d'une fenêtre Slint (moteur logiciel) sur une fenêtre possédée : non essayée.
- Le rendu hors écran d'un composant Slint vers un tampon de pixels : connu de la documentation de Slint, non essayé ici.
- Les coûts d'exécution ci-dessus sont des ordres de grandeur, aucune mesure.
- Le comportement de MPC-HC n'a pas été relu dans son code : les trois rapports de comparaison s'appuient sur sa documentation et ses ressources d'interface.

## Verdict du spike #73 (2026-12-11)

**GO pour l'option B** : une fenêtre Slint possédée, transparente, sans activation et insensible à la souris tient au-dessus de la fenêtre fille DX12 avec le moteur logiciel (PR #90, `spikes/s73-superposition-transparente/RAPPORT.md`). Conditions : `with_transparent(true)` dans le hook d'attributs winit, `set_cursor_hittest(false)` pour le clic traversant, masquage par `ShowWindow` (pas par `hide()` de Slint), suivi de la fenêtre fille à chaque déplacement, redimensionnement et changement d'échelle, et reprise de la boucle d'événements si la création échoue. Mesures : coût CPU non distinguable du témoin hors pire cas (+2,3 à +3,1 points d'un cœur), +19 Mo en plein écran, suivi à 2,5 ms au plus, premier plan jamais pris. **Vérification visuelle** : la composition finale a été vue et validée par l'utilisateur pendant les essais (2026-12-11). **Non vérifié** : un vrai changement de densité d'écran. Plein écran exclusif : incompatible, non utilisé. Détail et cadrage de la mise en oeuvre : [LOT-2.md](LOT-2.md), sous-lot 2.8.

## Menu contextuel : spike de la voie A (lot M.0)

**GO pour la voie A** : une fenêtre Slint possédée par la fenêtre du lecteur, créée sans activation par la fabrique commune (`WindowSpec`, sans fond transparent), s'affiche **au-dessus** de la fenêtre fille de la vidéo. Mesuré avec de vraies fenêtres (`crates/utsushi-app/tests/menu_contextuel.rs`, la vraie classe `VideoWindow` couvrant toute la zone cliente) : le point au centre du menu appartient au menu et non à la vidéo, y compris après un masquage et un remontrage par `ShowWindow` ; le menu est possédé par le lecteur, sans entrée dans la barre des tâches, entièrement dans la zone de travail de l'écran ; la flèche Bas et un clic sur la deuxième ligne lui parviennent. De bout en bout (`menu_contextuel_e2e.rs`, vrai `utsushi.exe`) : un clic droit posté ouvre le menu coin haut gauche au pointeur, la touche Menu l'ouvre au centre, Échap le ferme.

**Non vérifié** : le premier plan réellement pris par le menu (`SetForegroundWindow`) : Windows le refuse à un processus de test lancé sans interaction (premier plan inchangé), le test le dit sans le contourner ; il est demandé sur un geste de l'utilisateur dans le processus, comme la barre du plein écran, mais n'a pas été vu sous une vraie souris. Un changement de densité d'écran n'a pas été essayé.
