# Instance unique (sous-lot 2.2, issue #64)

Un second `utsushi.exe fichier` transmet sa commande à l'instance déjà ouverte, puis se ferme. Cadrage : `docs/LOT-2.md`, section 2.2 (C50 à C56), décision D13. Menace 14 de `docs/MODELE-MENACE.md`.

## Ce que le canal transporte, et rien d'autre (D13)

La `Command` de C42 : un chemin absolu facultatif et le drapeau plein écran. Le drapeau « nouvelle fenêtre » **ne voyage jamais** : un lancement `--new-window` n'utilise pas le canal et ne le prend pas (C51). Aucune commande de lecture, de volume ou de fermeture : le type de la fonction qui reçoit (`Fn(Command) -> bool`) ne peut rien exprimer d'autre, et un octet de drapeau inconnu est refusé.

## Qui peut se connecter (frontière de confiance)

| Qui | Ce que le système ou le code décide |
|---|---|
| Autre compte, ou processus de réseau | refusé : DACL protégée qui n'accorde la lecture et l'écriture qu'au SID du compte courant ; `PIPE_REJECT_REMOTE_CLIENTS` |
| Processus bridé du même compte (niveau d'intégrité inférieur) | refusé : étiquette obligatoire de niveau moyen, « ni lecture ni écriture depuis un niveau inférieur » (éprouvé avec un jeton de niveau Bas, en lecture seule comme en lecture et écriture : une connexion en lecture seule n'occupe donc pas l'unique instance du tube) |
| Processus du même compte, même niveau | accepté : il peut envoyer une commande **valide** (ouvrir un fichier). Même pouvoir que de lancer `utsushi.exe fichier`. Ce n'est pas une élévation de privilège |
| Autre session du même compte | un tube par compte **et par session** (le nom porte le SID et le numéro de session). Le nom ne suffit pas : **le serveur vérifie** que le processus client (`GetNamedPipeClientProcessId`) est de sa session et de niveau au moins moyen, sinon il coupe sans rien lire ; **le client vérifie** la même chose du processus qui tient le tube |
| Processus qui a créé le nom d'avance (squatting) | `FILE_FLAG_FIRST_PIPE_INSTANCE` : la création échoue, l'instance démarre sans canal et journalise `instance-pipe-refused` (C55). Côté client : avant d'envoyer, le SID du processus qui tient le tube (`GetNamedPipeServerProcessId`) doit être celui du client ; sinon rien n'est envoyé. Le client vérifie aussi la session et le niveau d'intégrité (au moins moyen) de ce processus : un tube précréé par le même compte depuis une autre session, ou depuis un processus bridé, ne reçoit rien (éprouvé avec un vrai processus de niveau Bas). Le client ouvre au niveau d'identification (`SECURITY_IDENTIFICATION`) : le serveur ne peut pas agir sous son identité |

## Le message

```text
octets 0..4   "UTSI"
octet  4      version du format (1)
octet  5      drapeaux : bit 0 = plein écran ; tout autre bit est refusé
octets 6..10  nombre d'unités UTF-16 du chemin, 32 bits petit-boutiste (0 = aucun fichier, 32 767 au plus)
octets 10..   chemin UTF-16 petit-boutiste, absolu, sans unité nulle
```

Réponse : **un octet de décision**, écrit par le fil du tube du serveur (jamais par l'interface), `1` (**prise** : le serveur ouvrira le fichier, **après** avoir écrit cette réponse avec succès) ou `0` (**abandonnée** ou invalide : le serveur ne l'ouvrira jamais). Deux valeurs fixes, aucune autre commande ni réponse (D13). Un tube en mode message : une écriture, un message ; la lecture se fait dans un tampon de `65 544 + 1` octets, donc un message plus grand est refusé sans jamais être lu en entier (`ERROR_MORE_DATA`). Le décodage ne tient aucun compte d'un en-tête avant d'avoir vérifié la taille réelle (aucune allocation selon l'en-tête). Le client rend le chemin absolu (le répertoire courant du second processus n'a pas de sens pour l'instance).

## Bornes de temps

| Étape | Borne |
|---|---|
| Second lancement, **connexion et envoi** de la commande | 2 s (C50, C54) : si la connexion échoue ou si l'envoi a échoué **de façon certaine** (résultat final lu après l'annulation à l'échéance), il démarre normalement ; un envoi qui aboutit à l'échéance compte comme envoyé |
| Second lancement, **attente de la décision** une fois la commande envoyée | aucun délai ordinaire : il attend l'octet du serveur (en pratique moins de 2 s). Il n'ouvre seul **que sur `0`**. **Garde de sécurité de 30 s** sans décision (ou tube rompu avant la décision) : il **n'ouvre rien**, affiche un message et sort avec le code 3 (écart n° 9) |
| Lecture du message par l'instance | 500 ms |
| **Prise** de la commande par l'interface | 1,2 s ; au-delà la commande est **abandonnée** (l'interface ne l'exécutera plus) et refusée. Une commande **prise** est acquittée aussitôt par le fil du serveur et **ne s'abandonne plus que si l'écriture de la réponse échoue** (client parti) ; la durée de l'ouverture (sauvegarde disque synchrone comprise) n'entre dans aucun délai |
| Réponse et raccrochage | 300 ms chacun |

Les entrées-sorties sont recouvrantes (`OVERLAPPED`) et annulées à l'échéance : rien ne bloque sans limite, et fermer l'instance arrête le fil du serveur. Un client lent, muet ou qui raccroche n'empêche pas le suivant (une seule connexion est traitée à la fois, le suivant patiente avec `WaitNamedPipe` dans ses 2 s).

## Décision d'un lancement

```mermaid
flowchart TD
    A[utsushi.exe, ligne de commande valide] --> B{--new-window ?}
    B -- oui --> Z1[démarre seul, canal ni utilisé ni pris]
    B -- non --> C[client : ouvrir le tube du compte et de la session]
    C -- tube absent --> D[créer le tube, FIRST_PIPE_INSTANCE]
    D -- créé --> P[devient l'instance : tube servi quand la fenêtre est prête]
    D -- nom déjà pris --> C
    C -- accès refusé, ou créateur d'un autre compte --> Z2[démarre seul, journal instance-pipe-refused]
    C -- ouvert, créateur du même compte --> E[envoyer la commande, attendre la réponse]
    E -- décision « prise » --> X[sortie, code 0]
    E -- décision « abandonnée » --> Z3[démarre seul, journal instance-not-joined]
    E -- connexion ou envoi échoué de façon certaine --> Z3
    E -- aucune décision en 30 s, ou tube rompu --> Z4[n'ouvre rien : message, code 3]
```

Côté instance, la commande est confiée au fil de l'interface (`App::open_from_instance`) : le fil de l'interface la **prend** (elle prouve qu'elle répond), le fil du tube écrit « prise » et, **seulement si cette écriture réussit**, demande à l'interface d'ouvrir : restauration et premier plan de la fenêtre, puis `open_path`, **le même chemin que le clavier** (C56 : `checked_path`, message d'erreur identique, l'instance reste utilisable). Un second lancement sans fichier ne fait que remonter la fenêtre.

## Écarts et choix du sous-lot

1. **Second lancement sans argument** : le cadrage ne le précise pas ; il remonte la fenêtre de l'instance au lieu d'ouvrir une seconde fenêtre vide (`--new-window` reste possible pour une instance indépendante).
2. **Diagramme BPMN 2.0** : seul le Mermaid ci-dessus est fourni (comme pour le moteur au lot 1) ; le `.drawio` reste à faire.
3. **Étiquette de test `UTSUSHI_TEST_PIPE_TAG`** : variable d'environnement lue **seulement** dans les versions de développement (`debug_assertions`), alphanumérique, 32 caractères au plus. Sans elle, les tests de bout en bout auraient joint le lecteur de l'utilisateur. Absente de la version livrée (aucun contrôle du tube par l'environnement).
4. **Corrections voisines** (dans le même fichier, nécessaires à C50 avec `--fullscreen`) : un fichier en échec ne laisse plus le plein écran demandé pour l'ouverture suivante ; une ouverture en plein écran ne sort pas d'un plein écran déjà actif.
5. **Pas de journal pour un message rejeté** (C53) : un processus local pourrait remplir le journal (rotation à 32 Kio) ; seuls les deux événements du second lancement sont écrits (C54, C55).
6. **Une seule issue par commande, en deux temps** (`single::handoff`, `Listener::serve_commit`) : (1) un geste atomique décide, soit l'interface **prend** la commande (`Taker::take`), soit le serveur l'**abandonne** (délai de 1,2 s, fermeture), jamais les deux ; la prise ne fait **rien d'autre** que prouver que l'interface répond. (2) Le fil du serveur écrit « prise » dans le tube ; **si l'écriture réussit**, il demande à l'interface d'ouvrir le fichier (`open_from_instance`, si longue soit l'ouverture : sauvegarde disque synchrone, disque lent) ; si elle échoue (client parti, serveur figé puis repris), la commande est abandonnée et rien ne s'ouvre. Conséquences : (a) commande prise et réponse écrite = le fichier s'ouvre dans l'instance et le second lancement sort sans l'ouvrir ; (b) commande non prise à temps = abandonnée, jamais exécutée après coup, réponse « abandonnée », le second lancement démarre seul et ouvre le fichier ; (c) le fichier ne s'ouvre jamais dans l'instance **sans** que le second lancement ait pu lire « prise », et ne s'ouvre jamais seul dans le second lancement si l'instance a pu l'ouvrir : **au plus une ouverture**. Si la fenêtre se ferme entre l'écriture et l'ouverture, le fichier ne s'ouvre nulle part (jamais deux). À la fermeture de la fenêtre, un drapeau libère le serveur en une vingtaine de millisecondes avant que `Server::drop` n'attende son fil : pas d'attente mutuelle.
7. **Noms de tube typés** (`PipeName`) : le nom passé à Windows est de type garanti terminé par un zéro et sans zéro intérieur ; un nom invalide est refusé à la construction (les API publiques sûres ne peuvent plus lire au-delà d'un tampon).
8. **Limites connues (déni de service, sans gain de privilège)** : un processus d'un **autre compte** qui réserve le nom du tube d'avance fait démarrer le lecteur seul (`instance-pipe-refused`), et un processus **du même compte et de même niveau** peut occuper le tube quelques centaines de millisecondes par connexion (lecture à 0,5 s) : même pouvoir que de tuer le lecteur ou de lancer `utsushi.exe fichier`.
9. **Seul le serveur décide, et sans décision on n'ouvre rien (revue T2, double ouverture)** : le fil du tube du serveur écrit toujours une décision explicite d'un octet, « prise » dès que `Taker::take` réussit ou « abandonnée » quand l'abandon de 1,2 s gagne (ou message invalide), sans attendre l'interface ni le disque. **L'interface n'ouvre qu'après l'écriture réussie de « prise »**. Le second lancement, une fois sa commande envoyée, **n'ouvre jamais seul sur un délai** : il n'ouvre seul que si la connexion échoue, si l'envoi a échoué de façon certaine (le résultat final de l'écriture est lu après l'annulation à l'échéance : un envoi qui a abouti à 2 s compte comme envoyé), ou sur la décision « abandonnée ». **Sans décision** (garde de sécurité de 30 s, `client::DECISION_DEADLINE`, ou tube rompu avant la décision), il affiche « Utsushi : une instance d'Utsushi est ouverte mais ne répond pas. Le fichier n'a peut-être pas été ouvert : réessayez dans un instant. » (le second lancement ignore si l'instance l'a ouvert : le message n'affirme pas le contraire) et sort avec le code 3, **sans ouvrir** : l'instance a pu ou pourra l'ouvrir. Un serveur figé plus de 30 s qui reprend ensuite ne peut plus rien ouvrir : son écriture échoue (client parti) et la commande est abandonnée ; il vérifie en outre avant la prise que le client n'a pas raccroché (`PeekNamedPipe`, `ERROR_BROKEN_PIPE`). **Écart de C54** (aligné dans `docs/LOT-2.md`) : 2 s pour la connexion et l'envoi, 30 s pour un serveur entièrement figé, qui ne fait **pas** démarrer le second lancement seul mais le fait sortir avec un message. Le canal reste celui de D13 : une seule commande « ouvrir », deux octets de réponse fixes.
10. **Compromis assumé** : un tube rompu avant toute décision (serveur mort, ou réponse perdue parce que le serveur a déconnecté avant que le client ne lise) n'ouvre rien non plus : le lecteur n'a pas la certitude que l'instance n'ouvre pas, et préfère qu'un lancement échoue (l'utilisateur relance) plutôt que d'ouvrir deux fois. Il n'existe plus de fenêtre de double ouverture connue ; la seule perte possible est « le fichier ne s'ouvre nulle part ».

## Vie privée (cinq questions)

Quelle donnée : le chemin du fichier du second lancement, en transit. Pourquoi : ouvrir ce fichier dans l'instance. Qui la voit : l'instance destinataire, jamais un journal. Combien de temps : le temps du message (aucun stockage ; l'instance applique ensuite ses règles ordinaires de récents et de reprise). Comment l'effacer : sans objet pour le canal ; événements du journal sans chemin, effaçables avec lui.

## Non vérifié

- **La garde de 30 s avec un vrai processus figé** : testée avec une garde raccourcie (1 s à 1,5 s) sur un tube que personne ne sert, sur un gestionnaire bloqué, sur un fil de serveur retardé (tube réel) et avec deux vrais processus (`UTSUSHI_TEST_DECISION_GUARD_MS`, développement seulement) ; non éprouvée avec un processus réellement suspendu 30 s.
- **L'envoi qui aboutit pendant l'annulation à l'échéance** : la décision (`settle`) est testée sur des résultats donnés ; cette course ne se reproduit pas à volonté, elle n'a pas été observée.
- **L'abandon de bout en bout avec deux vrais processus** (interface qui ne prend pas en 1,2 s) : testé sur un tube réel avec une interface simulée, pas avec deux processus.
- **Un client d'un autre compte** : le refus repose sur la DACL (relue sur le tube réel : une seule entrée d'autorisation, le SID du compte courant, aucune entrée pour Tout le monde, Utilisateurs authentifiés ou Utilisateurs) ; aucun second compte n'a servi.
- **Un client ou un serveur d'une autre session du même compte** : le refus repose sur la comparaison de numéros de session (testée sur des valeurs) ; non éprouvé avec deux vraies sessions. Le niveau d'intégrité, lui, est éprouvé avec de vrais processus de niveau Bas.
- **Le premier plan réel** : `AllowSetForegroundWindow` puis `SetForegroundWindow` ; le test de bout en bout vérifie l'ouverture du fichier, pas que la fenêtre passe devant (Windows peut refuser selon l'activité de l'utilisateur).
- **Un lancement par association de fichier** (#80, lot 4) : hors périmètre.
