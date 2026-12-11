# Données locales : préférences, reprise de lecture, fichiers récents (sous-lot 1.9)

Statut : **partie stockage et logique du sous-lot 1.9**, sans interface (2026-12-11). Elle vit dans la crate `utsushi-store`. Le branchement à la fenêtre du lecteur (panneau des préférences, message de première utilisation, liste des récents, câblage de l'ouverture et de la fermeture d'un fichier) vient après la fusion du sous-lot 1.7 : voir « Reste à brancher ». Critères : C25 à C29, C31 à C33, C43 de [LOT-1.md](LOT-1.md) ; menaces 7 et 12 de [MODELE-MENACE.md](MODELE-MENACE.md) ; décision D5.

## Fichiers

Tout est dans `%LOCALAPPDATA%\Utsushi\` (`default_dir()` ; refus si la variable est absente ou relative). Les noms sont fixes : aucun nom de fichier vidéo n'apparaît dans le dossier.

| Fichier | Contenu | Bornes | Écrit quand |
|---|---|---|---|
| `preferences.toml` | langue, thème, matrice de couleur, reprise, récents, mode privé, `version` | 16 Kio ; sous-ensemble strict de TOML (voir plus bas) | l'utilisateur change un réglage ou acquitte le message de première utilisation, hors mode privé |
| `resume.key` | clé locale : 32 octets aléatoires (CNG `BCryptGenRandom`) | exactement 32 octets | à la première reprise enregistrée |
| `resume.dat` | par fichier : HMAC-SHA256 (64 chiffres hexadécimaux), position en secondes, date | 1 Mio, 1000 entrées, position de 7 jours au plus, 365 jours de conservation | à la fermeture d'un fichier, si la reprise est active |
| `recent.dat` | par fichier : date et **chemin complet** | 64 Kio, 10 entrées, chemin de 1024 caractères au plus | à l'ouverture d'un fichier, si les récents sont actifs |
| `utsushi.log`, `utsushi.log.1` | une ligne `date identifiant` par faute du stockage | 32 Kio chacun, 64 Kio au plus en tout | à une faute (jamais en mode privé) |

Les écritures sont atomiques : fichier `.tmp` du même dossier, `sync_all`, puis renommage par-dessus ; un échec laisse l'ancien contenu et retire le temporaire. Les lectures sont bornées (taille contrôlée avant et pendant la lecture) et un fichier de données illisible est jeté en entier (un cache se reconstruit), signalé par `Store::discarded()`.

## Règles

```mermaid
stateDiagram-v2
    [*] --> Lecture
    Lecture --> PremiereExecution: fichier absent
    Lecture --> Appliquees: valide, version 1 ou plus ancienne migrée en mémoire
    Lecture --> Refusees: trop gros, mal formé, clé inconnue, hors bornes, version absente ou autre
    PremiereExecution --> Appliquees: acquittement du message (écrit le fichier)
    Appliquees --> Appliquees: réglage changé (écrit, sauf mode privé)
    Refusees --> Appliquees: l'utilisateur remplace le fichier
    Refusees --> PremiereExecution: Réinitialiser les réglages (fichier supprimé)
    Appliquees --> PremiereExecution: Réinitialiser les réglages (fichier supprimé)
    note right of Refusees
        valeurs par défaut en mémoire
        fichier jamais écrasé
        rien n'est enregistré (reprise, récents, journal exceptés)
    end note
```

Version BPMN 2.0 de l'ouverture du stockage : [`diagrammes/stockage-ouverture.drawio`](diagrammes/stockage-ouverture.drawio) (le diagramme d'états ci-dessus dit ce qui est permis, le BPMN dit l'ordre des étapes).

- **Mode privé** (C26, C31) : `Store::is_private()` ; aucune écriture de réglage, de reprise, de récent ni de journal. Il vaut `true` au démarrage seulement si le fichier a été édité à la main : activer le mode privé dans une session n'écrit rien (sinon la bascule elle-même serait un réglage écrit), donc la session suivante repart hors mode privé. Sortir du mode privé écrit à nouveau, et écrit alors les réglages en cours.
- **Reprise ou récents désactivés** (C26) : aucun fichier créé ni modifié. Désactiver une fonction **efface ses données** tout de suite, et au démarrage si le fichier traîne encore. La liste « Documents récents » de Windows n'est jamais appelée : la crate n'utilise pas `SHAddToRecentDocs`, et le dialogue d'ouverture (1.7) sera créé avec `FOS_DONTADDTORECENT` (D6).
- **Identifiant de reprise** (C27, D5) : HMAC-SHA256 par CNG (`BCryptHash`, pseudo-handle `BCRYPT_HMAC_SHA256_ALG_HANDLE`) de la clé locale de 32 octets et du **chemin normalisé** (barres obliques en barres inverses, minuscules). Vecteurs de la RFC 4231 testés. Le pseudo-handle remplace `BCRYPT_ALG_HANDLE_HMAC_FLAG` du cadrage : même HMAC en un appel, aucun fournisseur à ouvrir ni à fermer (Windows 10 et suivants).
- **Effacement** : `clear_recents`, `clear_resume` (entrées **et clé**), `erase_playback_data` (les deux), `erase_everything` (tout ce que la crate a écrit, journal et temporaires compris, puis le dossier s'il est vide ; un fichier étranger n'est jamais supprimé).
- **Purge au démarrage** (C28) : reprise de plus de 365 jours (365 jours pile gardés) ou datée de plus d'un jour dans le futur ; récents au-delà de 10. La purge est écrite seulement hors mode privé et si la fonction est active.
- **Journal** (C29) : un événement est un identifiant fixe (`Event`), jamais un texte : un chemin ne peut pas y entrer. Les erreurs (`StoreError`) ne portent que la nature de l'échec d'entrée-sortie.
- **Préférences refusées** (C32, C43) : valeurs par défaut en mémoire, fichier intact, `prefs_fault()` dit pourquoi (message français sans rien du contenu : `Display`, et `code()` stable pour la traduction), et **rien n'est enregistré** (reprise, récents) tant que l'utilisateur n'a pas décidé (`replace_faulty_preferences`) ou réinitialisé : sinon un fichier abîmé réactiverait en silence un historique que l'utilisateur avait coupé.

### Format des préférences

Sous-ensemble strict de TOML, lu à la main (comme l'IPC : aucune dépendance, D4) : une ligne `clé = valeur`, valeur texte `"[a-z0-9_-]{0,32}"`, entier de 10 chiffres au plus ou `true`/`false` ; commentaires `#` en début de ligne ; ni table, ni tableau, ni échappement, ni commentaire en fin de ligne. Ordre des contrôles : taille, UTF-8, **version** (rien d'autre n'est lu si elle est absente, non entière, supérieure à celle du programme ou inférieure à la plus ancienne connue), syntaxe, doublons, migration en mémoire, schéma fermé (une clé inconnue refuse tout ; une clé absente prend sa valeur par défaut). `version = 1`. La table de migrations est vide au lot 1 ; le mécanisme (une fonction par saut de version, en mémoire, fichier réécrit à la sauvegarde voulue) est testé avec une version fictive, de bout en bout par `Store::open_with_schema`.

## Interface publique (`utsushi_store::Store`)

| Besoin de l'interface | Appel |
|---|---|
| ouvrir au démarrage | `Store::open_default(now)` (ou `open(dir, now)`) ; ne renvoie pas d'erreur |
| réglages à appliquer | `preferences()` |
| message « préférences refusées » (C32, C43) | `prefs_fault()` : `Option<PrefsFault>` (`Display` français, `code()`) ; décision : `replace_faulty_preferences(now)` ; sinon ne rien faire |
| message de première utilisation (C25) | `first_use_pending()` ; acquittement : `acknowledge_first_use()` |
| panneau des préférences | `set_preferences(prefs)` -> `Written` ou `NotWritten(PrivateMode / FaultyFileKept)` ; `reset_preferences(now)` après confirmation (C33) |
| mode privé | `is_private()` ; badge « rien n'est enregistré » |
| liste des récents sur l'écran vide | `recents()` (vide si désactivés, en mode privé ou préférences refusées) |
| ouverture d'un fichier | `note_opened(path, now)` ; `resume_position(path)` pour proposer la reprise |
| fermeture ou fin d'un fichier | `save_position(path, secs, now)` ; `clear_position(path)` à la fin du flux |
| boutons d'effacement | `clear_recents()`, `clear_resume()`, `erase_playback_data()`, `erase_everything()` |
| caches jetés à l'ouverture | `discarded()` |

## Décisions de ce sous-lot (à valider)

1. **Identité d'un fichier = son chemin** (pas son contenu) : question ouverte de #32. Déplacer ou renommer un fichier fait perdre sa reprise ; lire le contenu coûterait une lecture à chaque ouverture. L'appelant (1.7) passe le chemin absolu résolu.
2. **Sous-ensemble de TOML écrit à la main**, parce que `serde` et `toml` ne sont pas des dépendances de l'espace de travail (aucune dépendance nouvelle sans accord). Si l'utilisateur préfère `serde` + `toml` (le thème de S3 les utilise), c'est une dépendance à approuver.
3. **Le mode privé n'est jamais écrit à `true`** (voir ci-dessus).
4. **Préférences refusées : rien n'est enregistré** jusqu'à la décision. C32 dit que « les valeurs par défaut s'appliquent » (reprise et récents activés) ; l'enregistrement suspendu est une garde de plus, pas une contradiction.
5. **Bornes ajoutées** (absentes du cadrage) : 1000 entrées de reprise, chemin de 1024 caractères au plus pour les récents (un chemin plus long, non UTF-8 ou avec un caractère de contrôle n'est pas enregistré), fichiers de 1 Mio et 64 Kio.
6. **Journal** : le cadrage demande des journaux sans chemin et bornés (C29) mais aucun n'existait : un journal minimal d'événements fixes est créé ici (il ne s'écrit qu'en cas de faute).

## Les cinq questions de vie privée

| Donnée | Pourquoi | Qui la voit | Combien de temps | Comment l'effacer |
|---|---|---|---|---|
| **Fichiers récents** : chemin complet, date d'ouverture, 10 au plus | rouvrir un fichier en un clic | l'utilisateur ; les processus de son compte Windows (non chiffré, DPAPI écarté au lot 1) | 10 entrées, la plus ancienne remplacée ; effacé au démarrage si désactivé | `clear_recents` ; désactivation (effacement immédiat) ; mode privé (rien n'est écrit) ; suppression du dossier |
| **Reprise de lecture** : HMAC-SHA256 du chemin, position en secondes, date ; clé locale de 32 octets | reprendre où l'on s'était arrêté | l'utilisateur, en local ; ni chemin ni nom en clair | 365 jours, purge au démarrage | `clear_resume` (entrées et clé) ; désactivation ; mode privé ; suppression du dossier |
| **Préférences** : langue, thème, matrice, trois options, version | retrouver ses réglages | l'utilisateur, en local ; aucun chemin | jusqu'à suppression du dossier ; rien d'écrit en mode privé | `reset_preferences` (C33) ; suppression du dossier |
| **Journal** : date et identifiant de faute, jamais de texte libre | diagnostiquer un fichier abîmé | l'utilisateur | 64 Kio au plus (tourne) | `erase_everything` ; suppression du dossier |

Limite connue : la clé locale est dans le même dossier que `resume.dat`. Le HMAC empêche de retrouver des chemins par force brute **sans** la clé (un fichier de reprise copié seul, une sauvegarde partielle) ; quelqu'un qui lit tout le dossier peut vérifier une hypothèse de chemin (« ce fichier a-t-il été lu ? »), mais pas énumérer l'historique. La liste des récents, elle, contient les chemins en clair, par nature.

Autres limites connues (second avis, 2026-12-11) :

- **`resume.key` n'est protégé que par l'héritage des droits du profil** : aucune ACL explicite n'est posée, et la clé n'est pas effacée de la mémoire après usage. C'est cohérent avec DPAPI écarté au lot 1 (un processus du même compte lit le dossier de toute façon).
- **Temporaire d'écriture à nom fixe** (`<fichier>.tmp`) : avec deux instances, le dernier écrivain gagne, sans corruption (chaque renommage est atomique) ; l'instance unique est reportée au lot 2.
- **Repli de casse** : la normalisation du chemin utilise `to_lowercase` de Rust, qui diffère de la comparaison de Windows (table de majuscules du volume) : la reprise peut être perdue pour quelques chemins exotiques (lettres hors ASCII dont le repli diffère).
- **`Debug` de `Store`** écrit à la main : seuls des états et des compteurs, ni la clé locale, ni les chemins des récents, ni le dossier (test `le_debug_du_store_ne_montre_ni_la_cle_ni_un_chemin`).

## Reste à brancher après la fusion de 1.7

- ouverture du stockage au démarrage de `utsushi.exe` (`Store::open_default`) et application de la langue, du thème et de la matrice de couleur (C5, C22, C23) ;
- **message de première utilisation à l'écran** (C25) : annonce de la reprise et des récents avec le moyen de les désactiver, puis `acknowledge_first_use` ;
- **message « préférences illisibles » à l'écran** (C32, C43) avec le choix de remplacer le fichier ;
- **panneau des préférences** (pause automatique, F11 et Ctrl+, de la maquette) branché sur `set_preferences`, `reset_preferences` (avec confirmation) et les boutons d'effacement ;
- **liste des récents** sur l'écran vide (4 visibles, 10 au plus, chaque ligne est un bouton) ;
- appels à `note_opened`, `resume_position`, `save_position` et `clear_position` aux bons moments de la lecture (ouverture, fermeture du fichier ou de la fenêtre, fin du flux) ;
- dialogue d'ouverture avec `FOS_DONTADDTORECENT` (D6) et le test « le dossier `Recent` de Windows est identique avant et après » **de bout en bout** (le test actuel ne contrôle que la crate) ;
- journal : brancher les fautes du principal sur `Event` si besoin (aujourd'hui seul le stockage écrit).
