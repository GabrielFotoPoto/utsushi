# Spike C37 : seconde fenêtre Slint possédée, sans activation, au-dessus de la vidéo

Jetable. Répond à C37 de `docs/LOT-1.md` (barre de commandes du plein écran, option (b) de D1) : une vraie
fenêtre Slint, **possédée** par la fenêtre du lecteur et **montrée sans activation**, au-dessus de la fenêtre
fille qui porte la vidéo (`utsushi-render`). Aucune touche n'est envoyée ni lue : le programme joue une
chronologie seul ; `tools/essai.ps1` lit l'arbre UI Automation, prend des captures et agit par UI Automation
(`Invoke`, `SetValue`) sur le processus du spike seulement.

## Lancer

```powershell
cd spikes/c37-fenetre-possedee
cargo build --release
$env:C37_RENDERER = 'software'   # ou femtovg (défaut), femtovg-wgpu
powershell -File tools/essai.ps1   # ~30 s ; des fenêtres s'affichent sur le bureau
```

Variables de diagnostic : `C37_RENDERER`, `C37_ACTIVATE` (la barre prend l'activation, pour comparer),
`C37_PLAIN` (fenêtre ordinaire, ni possédée ni sans activation), `C37_PLACE=outside` (barre hors de la
vidéo), `C37_NOVIDEO`, `C37_BAR_MS`, `C37_NO_NOTIFIER`. Résultats consignés : `captures/software/` et
`captures/femtovg/` (journal et deux captures chacun).

## Verdict (Windows 11, RTX 5070 Ti, Slint 1.19.1, winit 0.30)

| Question | Résultat |
|---|---|
| Possédée et sans activation | **Oui.** `with_winit_window_attributes_hook` + `with_owner_window(HWND)` + `with_active(false)` suffisent (pas besoin de `WS_EX_NOACTIVATE`). `GetWindow(GW_OWNER)` rend la fenêtre du lecteur ; le premier plan et le focus UI Automation ne bougent pas (`foreground_unchanged_by_show=true`). Avec `C37_ACTIVATE`, la barre prend le premier plan : `with_active(false)` est bien ce qui agit. |
| Arbre UI Automation | **Intact.** La barre est un `Window` sous l'élément de la fenêtre du lecteur, avec ses `Button`, son `Slider` (`RangeValuePattern`), leurs noms ; `Invoke` et `SetValue(120)` fonctionnent sans clavier. |
| Atteignable au clavier | **Oui, par activation programmée** : `SetForegroundWindow(barre)` puis `focus-first()` donnent le focus UI Automation au premier bouton ; `SetForegroundWindow(lecteur)` le rend. Le raccourci de la fenêtre du lecteur devra appeler cette activation (1.7). Non essayé : l'ordre de Tab entre les deux fenêtres, NVDA. |
| Au-dessus de la vidéo (fenêtre et plein écran) | **Oui** avec le moteur logiciel et `femtovg-wgpu` (captures `captures/software/*.png`). |
| Avec **femtovg OpenGL** (le moteur de D1) | **Non : la seconde fenêtre reste blanche** (15 images rendues selon Slint, jamais affichées), que la fenêtre soit possédée ou ordinaire, activée ou non, avec ou sans vidéo, créée tôt ou tard. La fenêtre principale du même processus s'affiche. Cause non établie. |

**Ce que cela change pour D1.** Les critères de C37 sur le focus et UI Automation tiennent. Ce qui ne tient
pas, c'est la combinaison « Slint en femtovg OpenGL » et « seconde fenêtre Slint ». Voies, à décider par
l'utilisateur : (1) moteur **logiciel** de Slint pour toute l'interface (la barre et la fenêtre sont presque
statiques ; coût CPU non mesuré) ; (2) chercher la cause du blanc OpenGL (piste : contexte GL d'une seconde
fenêtre, ou bug de Slint 1.19.1) ; (3) repli (a) de D1, `femtovg-wgpu`, qui affiche la barre mais coûte ce que
S4 a mesuré (+5 points de CPU, +577 ms, +80 Mo). Le sous-lot 1.7 ne devrait pas démarrer la barre avant ce choix.

## Non vérifié

Fluidité du redimensionnement, changement d'écran à densité différente, masquage après inactivité, Échap,
lecteur d'écran réel, comportement avec plusieurs écrans, clic sur la barre (la souris n'a pas été utilisée), et
le coût CPU du moteur logiciel. Les mesures viennent d'un seul poste, partagé.

## Mesure des moteurs et choix (2e passe)

Voir [MESURES-MOTEURS.md](MESURES-MOTEURS.md) : médiane de 5 exécutions en 1080p60 (CPU, mémoire, apparition de la barre, images perdues) pour le moteur logiciel, `femtovg-wgpu` et femtovg OpenGL, recommandation, option mixte (impossible : une boucle winit par processus) et cause du blanc (non établie, mais **non propre à la fenêtre possédée** : la fenêtre du lecteur seule est blanche aussi en femtovg OpenGL sur ce poste, comme le binaire S4 d'origine). La phrase « la fenêtre principale du même processus s'affiche », plus haut, n'est pas vérifiée et est contredite par cette mesure. Outils : `C37_BENCH=1` (`tools/bench.ps1`), `C37_GLTEST=<variante>`, `C37_GL`, `C37_NOHOOK`, `C37_MIXED`.
