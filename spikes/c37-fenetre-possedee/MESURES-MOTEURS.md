# C37 : mesure des moteurs Slint pour la barre du plein écran

Jetable. Tranche C37 avant le sous-lot 1.7 : quel moteur Slint pour l'interface, sachant que la barre du plein écran est une seconde fenêtre Slint possédée, sans activation, au-dessus de la vidéo ([README](README.md), [LOT-1.md](../../docs/LOT-1.md) D1 et C37).

## Recommandation

**Moteur logiciel de Slint (`renderer-software`) pour toute l'application.**

| | Logiciel | `femtovg-wgpu` | femtovg OpenGL (D1 d'origine) |
|---|---|---|---|
| CPU, 1080p60 plein écran, barre affichée (médiane, plage de 5) | 6,3 % (5 à 10,9) | 8,1 % (2,5 à 9,1) | 7,2 % (4,1 à 10,6), barre invisible |
| Mémoire résidente, plein écran, barre affichée | **138 Mo** | 265 Mo (+127 Mo) | 166 Mo |
| 1re apparition de la barre | **115 ms** (112 à 118) | 337 ms (331 à 353) | jamais (3 s d'attente) |
| Réapparition après masquage | 27 ms | 14 ms | jamais |
| Images perdues ou en retard (plus de 25 ms) | 0 | 0 | 0 |
| Arbre UI Automation, `Invoke`, `SetValue` | oui | oui | oui (la fenêtre est invisible) |

Raisons chiffrées :

- **Le CPU ne départage pas** les options : les plages de 5 exécutions se recouvrent largement (plages de 4 à 8 points de large sur un poste partagé). La médiane du logiciel n'est pas plus haute que celle des autres (5 à 8 % dans toutes les phases).
- **La mémoire départage** : le logiciel tient 119 Mo en fenêtre et 138 Mo en plein écran, contre 207 à 265 Mo pour `femtovg-wgpu`. Le repli (a) coûte +87 Mo avant même que la barre existe, +143 Mo avec elle (S4 annonçait +80 Mo).
- **L'apparition** : 115 ms contre 337 ms (+222 ms) pour la première, et la barre créée une fois puis masquée revient en 27 ms. Le sous-lot 1.7 doit donc créer la barre au premier passage en plein écran et la masquer ensuite, jamais la recréer.
- **femtovg OpenGL n'est plus une option sur ce poste** (voir « Cause du blanc ») : la fenêtre principale seule y est blanche aussi.

Ce que le logiciel ne prouve pas encore : une interface animée ou défilante (liste de pistes, thème avec ombres) en plein écran 2880 x 1800, non mesurée. Le critère de repli est simple : si 1.7 ou 1.8 mesure plus de 15 % d'un cœur sur une interface active, passer à `femtovg-wgpu` (+127 Mo, +222 ms) en gardant la barre inchangée.

## Méthode

- Programme : `spikes/c37-fenetre-possedee` en mode `C37_BENCH=1` (`src/bench.rs`, `tools/bench.ps1`). Un processus par exécution (37 s), 5 exécutions par option **en tournant** (logiciel, wgpu, OpenGL, puis on recommence) pour répartir la charge du poste. Médiane de 5.
- Phases mesurées 5 s chacune après 2,5 à 3 s de stabilisation : fenêtre sans barre, fenêtre avec barre, plein écran avec barre, plein écran barre masquée (`hide()`). Puis la barre est remontrée pour mesurer la réapparition.
- CPU : temps noyau + utilisateur du processus (`GetProcessTimes`) sur la durée de la phase, en % d'un cœur. Mémoire : working set (résidente) et `PagefileUsage` (privée) du processus. Images perdues : `Pacer` (jetées) + intervalles de plus de 25 ms entre deux images montrées.
- Apparition : temps entre l'appel `show()` et la première lecture du pixel d'écran (BitBlt avec `CAPTUREBLT`, toutes les 2 ms, trois lectures concordantes) à la couleur du bouton de la barre (#1c232b). Sans correspondance en 3 s : `blanche`.
- Vidéo : producteur de synthèse du rendu (1.6) à **1920 x 1080, 60 i/s**, importé en zéro-copie dans la fenêtre fille wgpu. Le CPU mesuré est donc celui de l'interface, du rendu et du producteur de synthèse, **sans décodage Media Foundation** (qui tournera dans un autre processus).
- La barre reçoit une mise à jour de sa position 4 fois par seconde, comme en lecture. Sa hauteur est de 64 pixels logiques (le spike d'origine la donnait en pixels physiques).
- Poste : Windows 11, RTX 5070 Ti (pilote 621.14), écran 2880 x 1800 à 100 % (facteur d'échelle 1). Charge CPU totale de 5,3 % avant la série ; en parallèle : Chrome, Codync (plusieurs fenêtres), TBPanel, Docker, Outlook ouvert dans le navigateur. La fenêtre du lecteur est mise au premier plan en permanence (`AlwaysOnTop`) pour qu'elle ne soit pas masquée.
- Accessibilité : `tools/essai.ps1` pour chaque moteur (journaux dans `captures/uia-*/essai.log`). La barre est un `Window` sous la fenêtre du lecteur avec deux `Button` (`InvokePattern`) et un `Slider` (`RangeValuePattern`) ; `Invoke` déclenche `toggle-play`, `SetValue(120)` relit 120, le premier plan ne bouge pas à l'affichage (`foreground_unchanged_by_show=true`), l'activation programmée donne le focus UI Automation au premier bouton. **Aucune touche ni souris** : le script agit par UI Automation sur le seul processus du spike (garde sur le `ProcessId` avant chaque action) ; aucune vérification de focus de touche n'a donc été nécessaire.

## Mesures (médiane de 5 exécutions, CPU en % d'un cœur)

Brutes : `captures/bench/bruts.txt`, résumé : `captures/bench/resume.txt`.

| Option | Phase | CPU | Plage CPU | Résidente (Mo) | Privée (Mo) | Images perdues | Plus grand écart (ms) |
|---|---|---|---|---|---|---|---|
| Logiciel | fenêtre, sans barre | 7,2 | 4,7 à 10,6 | 119 | 354 | 0 | 19 |
| Logiciel | fenêtre, barre | 8,1 | 4,4 à 10,6 | 120 | 355 | 0 | 19 |
| Logiciel | plein écran, barre | 6,3 | 5,0 à 10,9 | 138 | 374 | 0 | 20 |
| Logiciel | plein écran, masquée | 7,2 | 4,4 à 8,7 | 138 | 374 | 0 | 19 |
| `femtovg-wgpu` | fenêtre, sans barre | 8,1 | 3,8 à 8,8 | 207 | 461 | 0 | 20 |
| `femtovg-wgpu` | fenêtre, barre | 7,5 | 4,1 à 9,7 | 262 | 546 | 0 | 19 |
| `femtovg-wgpu` | plein écran, barre | 8,1 | 2,5 à 9,1 | 265 | 548 | 0 | 20 |
| `femtovg-wgpu` | plein écran, masquée | 8,1 | 3,4 à 10,3 | 265 | 548 | 0 | 19 |
| femtovg OpenGL | fenêtre, sans barre | 5,9 | 4,1 à 8,4 | 156 | 420 | 0 | 19 |
| femtovg OpenGL | fenêtre, barre | 6,6 | 4,7 à 7,5 | 166 | 433 | 0 | 19 |
| femtovg OpenGL | plein écran, barre | 7,2 | 4,1 à 10,6 | 166 | 494 | 0 | 19 |
| femtovg OpenGL | plein écran, masquée | 7,2 | 2,8 à 8,4 | 167 | 494 | 0 | 19 |

Lecture : 60,0 i/s partout, 0 image jetée, 0 intervalle de plus de 25 ms, plus grand écart de 18 à 20 ms (la cadence). Le plein écran ajoute 18 Mo résidents au logiciel (surface de 2880 x 1800) et presque rien aux autres. Barre affichée ou masquée : pas de différence de CPU mesurable (la barre est statique, 4 mises à jour de position par seconde).

Apparition (ms, 5 mesures) : logiciel 112 114 115 117 118 puis 23 27 27 28 30 ; `femtovg-wgpu` 331 336 337 350 353 puis 11 13 14 17 21 ; femtovg OpenGL : 5 fois `blanche`.

## Option 3 : OpenGL pour la fenêtre principale, logiciel pour la barre seule

**Impossible avec Slint 1.19.1 sans nouvelle dépendance.**

- Le moteur est une propriété du backend, pas de la fenêtre : `create_renderer(&self.shared_data)` lit `shared_data.renderer_name` pour chaque fenêtre (`i-slint-backend-winit/lib.rs:941` et `:1337-1340`).
- Une plate-forme Slint est propre à un fil (`GLOBAL_CONTEXT` est `thread_local`), donc une seconde plate-forme sur un autre fil est possible en théorie. Essai (`C37_BENCH=1 C37_MIXED=1`, `captures/bench/mixte.txt`) : `Error initializing winit event loop: EventLoop can't be recreated` : winit n'accepte qu'une boucle d'événements par processus.
- Restent, non essayés : la barre dans un second processus (fenêtre possédée par la fenêtre d'un autre processus, fragile) ou une plate-forme Slint écrite à la main (`slint::platform::Platform` avec le rendu logiciel de la barre et un contexte GL pour la fenêtre principale, c'est-à-dire réécrire le backend). Aucun des deux ne tient dans « sans nouvelle dépendance » ni dans le budget du lot.

## Option 4 : cause du blanc en femtovg OpenGL

**Cause non établie, mais l'hypothèse de départ est fausse : le blanc n'est pas propre à la fenêtre possédée.** Essais (`C37_GLTEST=...`, 1 h environ), avec contrôle par capture d'écran (`CopyFromScreen`, et BitBlt) :

| Essai | Résultat (femtovg OpenGL) |
|---|---|
| Fenêtre du lecteur **seule** (aucune barre, aucune vidéo) | **blanche** |
| Même chose sans le hook d'attributs de fenêtre (`C37_NOHOOK`) | blanche |
| Binaire S4 d'origine (`play --mode b`, copié et lancé tel quel) | blanc aussi aujourd'hui |
| Deux fenêtres ordinaires, une seule fenêtre, fenêtre avec ou sans bord, tailles 132 x 64 à 1000 x 640 | blanches (sans bord : même invisibles) |
| Redessins toutes les 50 ms, rendu continu (97 i/s selon Slint), changement de contenu toutes les 100 ms, taille changée d'un pixel, contournement de S4 (redessin 300 ms après la 1re image, demandé depuis le notifier), création d'une fenêtre fille comme S4 | blanche |
| Version d'OpenGL demandée : ES, ES 2.0, OpenGL, 2.1, 3.3 | blanche |
| Contexte obtenu | `NVIDIA GeForce RTX 5070 Ti`, `OpenGL ES 3.2 NVIDIA 621.14` : Slint rend bien (images comptées, pas d'erreur), l'écran ne montre pas le résultat |

Conséquences : ni le contexte GL partagé, ni la fenêtre sans activation, ni la possession, ni l'ordre de création ne sont en cause. Pistes restantes : la présentation WGL (glutin, `ApiPreference::FallbackEgl`, WGL d'abord) sur ce pilote, ou ce poste (une alerte Bitdefender est apparue pendant les essais de 1.6). Slint 1.19.1 n'expose pas le choix EGL/ANGLE, et le contourner demanderait un backend maison. À tenter plus tard : un autre poste, un autre pilote.

**Correction du README du spike** : « la fenêtre principale du même processus s'affiche » n'est pas vérifié (aucune capture de la fenêtre principale en OpenGL ; elle est blanche aujourd'hui). Et la remarque de S4 sur la « première image blanche » est le même défaut, pas un défaut de première image.

**Conséquence pour D1** : le choix (b) du lot 1 prévoyait femtovg OpenGL pour toute l'interface. Sur ce poste, aujourd'hui, cette combinaison ne s'affiche pas. La recommandation ci-dessus (logiciel pour toute l'application) rend le point sans objet pour le lot 1, mais à reporter dans LOT-1.md (D1) par la PR qui l'adopte.

## Non vérifié

- Décodage réel : le producteur de synthèse remplace Media Foundation (dans un autre processus en production) ; le CPU du décodeur est hors mesure et le même pour toutes les options.
- Interface active en logiciel : liste défilante, survol, animations, thèmes avec ombres ; clic souris sur la barre ; masquage après inactivité ; Échap ; NVDA.
- Facteur d'échelle de 200 % (le poste est à 100 %), plusieurs écrans, changement d'écran à densité différente.
- Un seul poste, partagé avec l'utilisateur au travail : plages de CPU de 4 à 8 points, médiane de 5 seulement. Les écarts de CPU de moins de 3 points ne sont pas interprétables.
- L'apparition mesure le pixel présenté à l'écran à 2 ms près, avec un sondage sur un fil à part ; elle inclut l'attente de la boucle d'événements de Slint.
- La mémoire est celle du processus (résidente et engagée), pas la mémoire vidéo.
- Les journaux UI Automation de `femtovg` (OpenGL) prouvent que l'arbre existe, pas que la fenêtre est visible (elle ne l'est pas).
