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

Réponse : un octet, `1` (prise en charge) ou `0`. Un tube en mode message : une écriture, un message ; la lecture se fait dans un tampon de `65 544 + 1` octets, donc un message plus grand est refusé sans jamais être lu en entier (`ERROR_MORE_DATA`). Le décodage ne tient aucun compte d'un en-tête avant d'avoir vérifié la taille réelle (aucune allocation selon l'en-tête). Le client rend le chemin absolu (le répertoire courant du second processus n'a pas de sens pour l'instance).

## Bornes de temps

| Étape | Borne |
|---|---|
| Second lancement, du début à la fin | 2 s (C50, C54) : au-delà il démarre normalement |
| Lecture du message par l'instance | 500 ms |
| **Prise** de la commande par l'interface | 1,2 s ; au-delà la commande est **abandonnée** (l'interface ne l'exécutera plus) et refusée. Une commande **prise** est acquittée aussitôt et **ne se refuse ni ne s'abandonne plus, quelle que soit la durée de son exécution** (sauvegarde disque synchrone comprise) |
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
    E -- réponse 1 en moins de 2 s --> X[sortie, code 0]
    E -- pas de réponse, refus --> Z3[démarre seul, journal instance-not-joined]
```

Côté instance, la commande est confiée au fil de l'interface (`App::open_from_instance`) : le fil de l'interface la **prend** (c'est l'acquittement), puis restauration et premier plan de la fenêtre, puis `open_path`, **le même chemin que le clavier** (C56 : `checked_path`, message d'erreur identique, l'instance reste utilisable). Un second lancement sans fichier ne fait que remonter la fenêtre.

## Écarts et choix du sous-lot

1. **Second lancement sans argument** : le cadrage ne le précise pas ; il remonte la fenêtre de l'instance au lieu d'ouvrir une seconde fenêtre vide (`--new-window` reste possible pour une instance indépendante).
2. **Diagramme BPMN 2.0** : seul le Mermaid ci-dessus est fourni (comme pour le moteur au lot 1) ; le `.drawio` reste à faire.
3. **Étiquette de test `UTSUSHI_TEST_PIPE_TAG`** : variable d'environnement lue **seulement** dans les versions de développement (`debug_assertions`), alphanumérique, 32 caractères au plus. Sans elle, les tests de bout en bout auraient joint le lecteur de l'utilisateur. Absente de la version livrée (aucun contrôle du tube par l'environnement).
4. **Corrections voisines** (dans le même fichier, nécessaires à C50 avec `--fullscreen`) : un fichier en échec ne laisse plus le plein écran demandé pour l'ouverture suivante ; une ouverture en plein écran ne sort pas d'un plein écran déjà actif.
5. **Pas de journal pour un message rejeté** (C53) : un processus local pourrait remplir le journal (rotation à 32 Kio) ; seuls les deux événements du second lancement sont écrits (C54, C55).
6. **Une seule issue par commande, acquittée à la prise et non à l'exécution** (`single::handoff`) : un seul geste atomique décide, soit l'interface **prend** la commande (`Taker::take`), soit le serveur l'**abandonne** (délai de 1,2 s, fermeture), jamais les deux. Le serveur répond « prise en charge » dès la prise, **avant** l'ouverture : la durée de `open_from_instance` (sauvegarde disque synchrone, disque lent) n'entre plus dans aucun délai. Conséquences : (a) commande prise = le fichier s'ouvre dans l'instance et le second lancement sort sans l'ouvrir ; (b) commande non prise à temps = abandonnée, jamais exécutée après coup, le second lancement démarre seul et ouvre le fichier ; le fichier s'ouvre donc **exactement une fois**, quels que soient les délais. (c) Si la fenêtre se ferme entre la prise et l'ouverture (l'utilisateur quitte le lecteur), la commande reste acquittée et le fichier ne s'ouvre nulle part : **au plus une ouverture**, jamais deux ; c'est le comportement retenu, plutôt que de laisser le second lancement ouvrir un fichier dans un lecteur qui se ferme. L'interface ne peut plus refuser une commande prise (le canal ne transporte toujours que « ouvrir », D13). À la fermeture de la fenêtre, un drapeau libère le serveur en une vingtaine de millisecondes (il n'attend plus l'interface) avant que `Server::drop` n'attende son fil : pas d'attente mutuelle.
7. **Noms de tube typés** (`PipeName`) : le nom passé à Windows est de type garanti terminé par un zéro et sans zéro intérieur ; un nom invalide est refusé à la construction (les API publiques sûres ne peuvent plus lire au-delà d'un tampon).
8. **Limites connues (déni de service, sans gain de privilège)** : un processus d'un **autre compte** qui réserve le nom du tube d'avance fait démarrer le lecteur seul (`instance-pipe-refused`), et un processus **du même compte et de même niveau** peut occuper le tube quelques centaines de millisecondes par connexion (lecture à 0,5 s) : même pouvoir que de tuer le lecteur ou de lancer `utsushi.exe fichier`.

## Vie privée (cinq questions)

Quelle donnée : le chemin du fichier du second lancement, en transit. Pourquoi : ouvrir ce fichier dans l'instance. Qui la voit : l'instance destinataire, jamais un journal. Combien de temps : le temps du message (aucun stockage ; l'instance applique ensuite ses règles ordinaires de récents et de reprise). Comment l'effacer : sans objet pour le canal ; événements du journal sans chemin, effaçables avec lui.

## Non vérifié

- **Un client d'un autre compte** : le refus repose sur la DACL (relue sur le tube réel : une seule entrée d'autorisation, le SID du compte courant, aucune entrée pour Tout le monde, Utilisateurs authentifiés ou Utilisateurs) ; aucun second compte n'a servi.
- **Un client ou un serveur d'une autre session du même compte** : le refus repose sur la comparaison de numéros de session (testée sur des valeurs) ; non éprouvé avec deux vraies sessions. Le niveau d'intégrité, lui, est éprouvé avec de vrais processus de niveau Bas.
- **Le premier plan réel** : `AllowSetForegroundWindow` puis `SetForegroundWindow` ; le test de bout en bout vérifie l'ouverture du fichier, pas que la fenêtre passe devant (Windows peut refuser selon l'activité de l'utilisateur).
- **Un lancement par association de fichier** (#80, lot 4) : hors périmètre.
