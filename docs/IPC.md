# Protocole IPC d'Utsushi (version 1)

Contrat entre le processus principal et ses deux fils (analyse, décodage). Code : `crates/utsushi-ipc` (sous-lot 1.2 du [lot 1](LOT-1.md), issue #41). Le contrat ne connaît ni tube, ni processus, ni GPU : il définit des messages, leurs bornes et la séquence permise. Il est écrit à la main, sans dépendance (D4), et chaque fils est considéré comme **compromettable** ([modèle de menace](MODELE-MENACE.md), menaces 2, 8 et 13).

## Trame

```
[longueur u32][étiquette u8][charge]      entiers petit-boutiens
```

La longueur compte l'étiquette et la charge, pas son propre préfixe. Elle est contrôlée **avant** de lire la charge : nulle ou supérieure à `MAX_FRAME_LEN` (256 octets), la trame est refusée sans lire plus. La charge est lue dans un tampon fixe : aucune allocation ne dépend d'une valeur du message. Chaque type a une charge de forme fixe (sauf `PoolInit`, dont le nombre de poignées et la longueur du nom sont bornés avant d'être lus) ; des octets en trop ou manquants sont une erreur.

## Messages

| Étiquette | Message | Sens | Charge (après l'étiquette) | Trame |
|---|---|---|---|---|
| 1 | `Hello { role }` | les deux | marqueur `UTSU` (4), version u16, rôle u8 (1 principal, 2 analyse, 3 décodage) | 12 |
| 2 | `Open { epoch, file_handle, start_us }` | principal vers fils | u32, u64, i64 | 25 |
| 3 | `Probe(ProbeInfo)` | analyse vers principal | durée ms u64, largeur u32, hauteur u32, codec u8, pistes u8 | 23 |
| 4 | `PoolInit(PoolInit)` | décodage vers principal | époque u32, LUID u64, largeur u32, hauteur u32, matrice u8, plage u8 (0 ou 1), nombre n u8, n poignées u64, fence u64, longueur du nom u8, nom | 46 à 229 |
| 5 | `FrameReady { epoch, slot, fence_val, pts_us }` | décodage vers principal | u32, u32, u64, i64 | 29 |
| 6 | `FrameRelease { epoch, slot, fence_val }` | principal vers décodage | u32, u32, u64 | 21 |
| 7 | `Eos { epoch }` | décodage vers principal | u32 | 9 |
| 8 | `Error { code }` | fils vers principal | code u8 | 6 |

Écarts avec le protocole de S2 (`spikes/s2-gpu/src/ipc.rs`) : `epoch` ajouté à `FrameReady` (29 octets au lieu de 25), `FrameRelease` et `Eos` (menace 13) ; `Eos` ne porte plus les compteurs de mesure de S2 (poignées, VRAM) ; étiquettes renumérotées (le format change de toute façon, il est maintenant versionné).

**Aucun chemin** (C14) : `Open` porte la valeur numérique d'une poignée déjà dupliquée dans le fils (1.2a : `DuplicateHandle` après le lancement). Le seul texte du contrat est le nom du décodeur, de 1 à 64 octets parmi lettres ASCII, chiffres, espace et `. _ - ( ) +` : ni `\`, ni `/`, ni `:`. `Error` ne porte qu'un code (`OpenFailed`, `UnsupportedFormat`, `CorruptMedia`, `GpuMismatch`, `GpuSharingUnsupported`, `LimitExceeded`, `Internal`) : le texte lisible est choisi par le principal.

## Bornes (`utsushi_ipc::limits`)

| Champ | Borne |
|---|---|
| Trame | 1 à 256 octets |
| Poignée (`file_handle`, textures, fence) | 1 à 4 294 967 294 : une poignée Windows tient sur 32 bits, étendue **par zéro** (pas par signe) par le fils ; 4 294 967 295 est refusé car c'est INVALID_HANDLE_VALUE (-1) tronqué ; poignées d'un pool toutes distinctes |
| Pool | 1 à 16 poignées, dimensions de 1 à 16 384 |
| `slot` | inférieur à 16, puis inférieur à la taille du pool annoncé (automate) |
| `fence_val` | non nul, puis strictement croissant (automate) ; `u64::MAX` est accepté une fois, après quoi plus aucune image ne peut passer et le fils est arrêté |
| `start_us`, `pts_us` | 0 à 7 jours, ou -7 jours à 7 jours pour `pts_us` |
| Sonde | durée au plus 7 jours, dimensions au plus 16 384 (toutes deux nulles ou toutes deux non nulles), au plus 64 pistes |
| Énumérations | toute valeur inconnue est refusée (rôle, codec, matrice, code d'erreur, plage) |

Les mêmes contrôles (`Message::validate`) s'appliquent à l'encodage (on n'émet pas de message invalide), au décodage et à l'entrée de l'automate. Le principal **revalide** donc la sonde (C19) et les champs de `PoolInit` et `FrameReady` avant tout usage (C16, côté contrat).

## Version

La version (u16, aujourd'hui 1) n'est portée que par `Hello`, premier message de chaque sens. Une autre valeur donne `UnsupportedVersion(v)`, un marqueur faux `BadMagic` ; il n'y a pas de négociation : le principal et ses fils sont livrés ensemble. Un changement de format incompatible incrémente la version.

## Automate de session (C15)

Le principal tient une `Session` par fils et y fait passer chaque message envoyé (`send`) et reçu (`receive`). Un message valide mais interdit dans l'état courant est refusé :

- à la **réception**, la session passe à `Closed` : le principal arrête le fils (le principal reste vivant) ;
- à l'**envoi**, l'erreur est une faute du principal : rien n'est émis, l'état ne change pas.

Un message `Error` du fils est livré puis ferme la session (un fils en échec est relancé, pas réutilisé). Un `Error` reçu avant la poignée de main est livré aussi (un fils qui échoue à démarrer peut le dire).

**Toute erreur de décodage arrête le fils (C15, à appliquer en 1.3).** Une erreur de `read_message` (longueur, étiquette inconnue, version, troncature, rupture du tube) n'est pas vue par la `Session`, qui ne reçoit que des messages décodés. L'appelant doit alors appeler `Session::close()` et tuer le fils, comme après un refus de `receive`.

```mermaid
stateDiagram-v2
    [*] --> AwaitMainHello
    AwaitMainHello --> AwaitPeerHello: envoi Hello
    AwaitPeerHello --> Idle: reçu Hello (rôle attendu)
    Idle --> AwaitProbe: envoi Open (analyse)
    Idle --> AwaitPoolInit: envoi Open (décodage)
    AwaitProbe --> Done: reçu Probe
    AwaitPoolInit --> Streaming: reçu PoolInit (époque de l'Open)
    Streaming --> Streaming: reçu FrameReady, envoi FrameRelease, envoi Open (seek)
    Streaming --> EndOfStream: reçu Eos
    EndOfStream --> EndOfStream: envoi FrameRelease
    EndOfStream --> Streaming: envoi Open (seek)
    AwaitMainHello --> Closed: erreur du fils ou violation
    AwaitPeerHello --> Closed: erreur du fils ou violation
    Idle --> Closed: erreur du fils ou violation
    AwaitProbe --> Closed: erreur du fils ou violation
    Done --> Closed: erreur du fils ou violation
    AwaitPoolInit --> Closed: erreur du fils ou violation
    Streaming --> Closed: erreur du fils ou violation
    EndOfStream --> Closed: erreur du fils ou violation
    Closed --> [*]
```

Version BPMN 2.0 de la séquence nominale : [`diagrammes/ipc-session.drawio`](diagrammes/ipc-session.drawio) (un diagramme d'états se double d'un BPMN ; le BPMN décrit la séquence et le refus, le tableau ci-dessus et le Mermaid décrivent les états exacts).

### Règles

- **Sens** : le fils n'envoie jamais `Open` ni `FrameRelease`, le principal n'envoie jamais `Probe`, `PoolInit`, `FrameReady`, `Eos` ni `Error` (`WrongDirection`).
- **Un seul `PoolInit`** par session (le pool survit aux seeks) ; `FrameReady` et `Eos` avant `PoolInit`, ou `FrameReady` après `Eos` de la même époque, sont hors séquence.
- **Époques** : le premier `Open` fixe l'époque ; `PoolInit` doit la porter. Un seek est un nouvel `Open` avec **la même poignée de fichier** et une époque **strictement supérieure** ; il rend tous les emplacements au fils. Après lui, un `FrameReady` ou un `Eos` d'une époque antérieure (déjà en route) est jeté (`Verdict::Stale`) sans effet, au plus 64 fois par `Open` (`StaleFlood` au-delà) ; une époque postérieure à la courante est refusée.
- **Seek et textures tenues** : `Open` (seek) rend tous les emplacements **sans `FrameRelease`**. Avant de l'émettre, le principal doit avoir cessé de lire les textures qu'il tient (rendu en cours terminé ou abandonné), car le fils peut les réécrire dès qu'il traite l'`Open`. À reporter dans le sous-lot 1.6 (rendu).
- **Moment du `PoolInit`** : le décodeur l'envoie après avoir lu la première image du lecteur (sa taille d'affichage et sa matrice n'étant définitives qu'alors), pas juste après l'`Open`. Le délai d'image du principal (`NoFrame`, armé à l'`Open`) couvre ce décodage complet (voir `PROCESSUS.md`).
- **Pool** : `slot` inférieur à la taille annoncée (`SlotOutOfPool`), emplacement pas déjà tenu (`SlotBusy`), `fence_val` strictement supérieure à la précédente, toutes époques confondues (`FenceRegression`). `FrameRelease` rend un emplacement tenu avec la fence de son image (`SlotNotHeld`, `FenceMismatch`).
- **Analyse** : une seule sonde, puis `Done` ; tout autre message est hors séquence.

## Ce que le contrat ne fait pas

- Pas de tube, de délai ni de file : les délais (C13) et la file bornée relèvent de 1.3. L'automate compte seulement les messages périmés.
- La comparaison de la description réelle d'une texture ouverte à l'annonce (C16, seconde moitié) relève de 1.6.
- Pas d'automate côté fils : seul le principal, qui est la cible de l'attaque, impose la séquence.
- Pas de Seek dédié : un seek réutilise `Open`. Si le décodage de 1.4 préfère un message `Seek`, c'est une version 2 du contrat.
- Aucune réponse du fils n'est signée ni chiffrée : un fils compromis peut mentir sur le contenu des images ; le contrat limite seulement ce que le principal accepte d'utiliser.

## Tests

`cargo test -p utsushi-ipc` : allers-retours, trames tronquées à chaque octet, surdimensionnées, version et marqueur inconnus, bornes champ par champ, table des transitions de l'automate (chaque message, chaque sens, chaque état), scénarios de C15 et C16, et des tests à l'aléatoire déterministes (générateur SplitMix64 maison, graine fixe, 10 000 cas par famille, automate comparé à un modèle). Un échec se rejoue à l'identique.
