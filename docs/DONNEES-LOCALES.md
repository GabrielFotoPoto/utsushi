# Données locales : préférences, reprise de lecture, fichiers récents (sous-lot 1.9)

Statut : **sous-lot 1.9 complet** (2026-12-11). Le stockage et sa logique vivent dans la crate `utsushi-store` (PR #85) ; le branchement à la fenêtre du lecteur (panneau des préférences, messages, liste des récents, reprise à l'ouverture et à la fermeture) est dans `utsushi-app` (`data.rs`, `app.rs`) et `utsushi-ui` (`ui/preferences.slint`) : voir « Branchement dans l'interface ». Critères : C25 à C29, C31 à C33, C43 de [LOT-1.md](LOT-1.md) ; menaces 7 et 12 de [MODELE-MENACE.md](MODELE-MENACE.md) ; décision D5.

## Fichiers

Tout est dans `%LOCALAPPDATA%\Utsushi\` (`default_dir()` ; refus si la variable est absente ou relative). Les noms sont fixes : aucun nom de fichier vidéo n'apparaît dans le dossier.

| Fichier | Contenu | Bornes | Écrit quand |
|---|---|---|---|
| `preferences.toml` | langue, thème, matrice de couleur, reprise, récents, volume 0 à 100 % (`volume`, muet non enregistré), mode privé, « toujours au-dessus », plein écran au démarrage, position et taille de la fenêtre (`window_x`, `window_y`, `window_w`, `window_h`, quatre entiers ou aucun, **pas de zoom**), style des sous-titres texte et langue préférée (clés `subtitle_*`, voir plus bas), `version` | 16 Kio ; sous-ensemble strict de TOML (voir plus bas) | l'utilisateur change un réglage ou acquitte le message de première utilisation, hors mode privé ; le volume après 500 ms sans changement ou à la fermeture (s'il a changé, hors mode privé) ; la position et la taille à la fermeture de la fenêtre (si elles ont changé, hors mode privé, une fois le message de première utilisation acquitté) |
| `resume.key` | clé locale : 32 octets aléatoires (CNG `BCryptGenRandom`) | exactement 32 octets | à la première reprise enregistrée |
| `resume.dat` | par fichier : HMAC-SHA256 (64 chiffres hexadécimaux), position en secondes, date | 1 Mio, 1000 entrées, position de 7 jours au plus, 365 jours de conservation | à la fermeture d'un fichier, si la reprise est active |
| `recent.dat` | par fichier : date et **chemin complet** | 64 Kio, 10 entrées, chemin de 1024 caractères au plus | à l'ouverture d'un fichier, si les récents sont actifs |
| `exclusions.dat` | **dossiers exclus de toute trace** (sous-lot 2.7) : en-tête `utsushi-exclusions 1`, puis un chemin canonique **en clair** par ligne | 64 Kio, 64 entrées, 1 024 caractères par chemin ; refusé en entier au-delà (jamais écrasé) | l'utilisateur ajoute ou retire un dossier, hors mode privé |
| `utsushi.log`, `utsushi.log.1` | une ligne `date identifiant` par faute du stockage | 32 Kio chacun, 64 Kio au plus en tout | à une faute (jamais en mode privé) |

Les écritures sont atomiques : fichier `.tmp` du même dossier, `sync_all`, puis renommage par-dessus ; un échec laisse l'ancien contenu et retire le temporaire. Les lectures sont bornées (taille contrôlée avant et pendant la lecture) et un fichier de données illisible est jeté en entier (un cache se reconstruit), signalé par `Store::discarded()`.

## Règles

```mermaid
stateDiagram-v2
    [*] --> Lecture
    Lecture --> PremiereExecution: fichier absent
    Lecture --> Appliquees: valide, version 3 ou plus ancienne migrée en mémoire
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

- **Mode privé** (C26, C31) : `Store::is_private()` ; aucune écriture de réglage, de reprise, de récent ni de journal. Il vaut `true` au démarrage seulement si le fichier a été édité à la main : activer le mode privé dans une session n'écrit rien (sinon la bascule elle-même serait un réglage écrit), donc la session suivante repart hors mode privé. Le volume suit cette règle comme les autres réglages (non personnel) : il vaut pour la session, n'est pas écrit et la prochaine ouverture reprend la valeur du fichier ou 100 %. Sortir du mode privé écrit à nouveau, et écrit alors les réglages en cours.
- **Reprise ou récents désactivés** (C26) : aucun fichier créé ni modifié. Désactiver une fonction **efface ses données** tout de suite, et au démarrage si le fichier traîne encore. La liste « Documents récents » de Windows n'est jamais appelée : la crate n'utilise pas `SHAddToRecentDocs`, et le dialogue d'ouverture (1.7) sera créé avec `FOS_DONTADDTORECENT` (D6).
- **Identifiant de reprise** (C27, D5) : HMAC-SHA256 par CNG (`BCryptHash`, pseudo-handle `BCRYPT_HMAC_SHA256_ALG_HANDLE`) de la clé locale de 32 octets et du **chemin normalisé** (barres obliques en barres inverses, minuscules). Vecteurs de la RFC 4231 testés. Le pseudo-handle remplace `BCRYPT_ALG_HANDLE_HMAC_FLAG` du cadrage : même HMAC en un appel, aucun fournisseur à ouvrir ni à fermer (Windows 10 et suivants).
- **Effacement** : `clear_recents`, `clear_resume` (entrées **et clé**), `erase_playback_data` (les deux), `erase_everything` (tout ce que la crate a écrit, journal et temporaires compris, puis le dossier s'il est vide ; un fichier étranger n'est jamais supprimé).
- **Purge au démarrage** (C28) : reprise de plus de 365 jours (365 jours pile gardés) ou datée de plus d'un jour dans le futur ; récents au-delà de 10. La purge est écrite seulement hors mode privé et si la fonction est active.
- **Journal** (C29) : un événement est un identifiant fixe (`Event`), jamais un texte : un chemin ne peut pas y entrer. Les erreurs (`StoreError`) ne portent que la nature de l'échec d'entrée-sortie.
- **Préférences refusées** (C32, C43) : valeurs par défaut en mémoire, fichier intact, `prefs_fault()` dit pourquoi (message français sans rien du contenu : `Display`, et `code()` stable pour la traduction), et **rien n'est enregistré** (reprise, récents) tant que l'utilisateur n'a pas décidé (`replace_faulty_preferences`) ou réinitialisé : sinon un fichier abîmé réactiverait en silence un historique que l'utilisateur avait coupé.

### Format des préférences

Sous-ensemble strict de TOML, lu à la main (comme l'IPC : aucune dépendance, D4) : une ligne `clé = valeur`, valeur texte `"[a-z0-9_-]{0,32}"`, entier de 10 chiffres au plus ou `true`/`false` ; commentaires `#` en début de ligne ; ni table, ni tableau, ni échappement, ni commentaire en fin de ligne. Ordre des contrôles : taille, UTF-8, **version** (rien d'autre n'est lu si elle est absente, non entière, supérieure à celle du programme ou inférieure à la plus ancienne connue), syntaxe, doublons, migration en mémoire, schéma fermé (une clé inconnue refuse tout ; une clé absente prend sa valeur par défaut). **`version = 3` (lot ST.12)** : style des sous-titres texte et langue préférée, toutes facultatives (une clé absente prend sa valeur par défaut, et le fichier n'écrit une clé que si elle diffère du défaut) : `subtitle_size` (dixièmes de pour cent de la hauteur de l'image, 30 à 100, défaut 50), `subtitle_color` (`white`, `yellow`, `cyan`, `green`), `subtitle_background` (`none`, `translucent`, `opaque`), `subtitle_background_color` (`black`, `navy`, `maroon`, `white`), `subtitle_position` (`top` ou `bottom`), `subtitle_margin` (0 à 30, pour cent de la hauteur), `subtitle_respect_file_style` (booléen), `subtitle_language` (`fra`, `eng`, `jpn`, `deu`, `spa`, `ita`, trois lettres minuscules, jamais un texte libre). **Une valeur de sous-titres invalide** (hors bornes, hors des choix, d'un mauvais type, mal formée comme `#GGGGGG`, `FR`, `fr-FR`, une surcharge BiDi ou 4 000 caractères) **prend la valeur par défaut de sa clé** sans refuser le fichier ni le réécrire, comme le volume ; une clé `subtitle_*` inconnue refuse le fichier comme toute clé inconnue. La langue préférée n'est écrite que par un choix explicite dans le panneau, jamais par le simple choix d'une piste, jamais en mode privé ; elle ne fait que proposer une piste, jamais l'afficher. `version = 2` (sous-lot 2.6) : un entier peut être précédé de `-` (position de fenêtre à gauche ou au-dessus de l'écran principal ; seules `window_x` et `window_y` l'acceptent, bornées à 100 000 en valeur absolue), `window_w` et `window_h` valent de 1 à 100 000, et les quatre clés de fenêtre vont ensemble ou pas du tout ; `volume` (0 à 100, défaut 100), absent des anciens fichiers, y prend sa valeur par défaut ; une valeur de volume hors bornes est ramenée dans 0 à 100 (`-5` -> 0, `250` -> 100) et une valeur corrompue ou d'un mauvais type prend 100 sans refuser le fichier (le muet n'a pas de clé) ; la version 1 est migrée sans perte (une clé absente prend sa valeur par défaut) et un fichier v2 est refusé par un lecteur v1. La table de migrations a deux entrées (v1 vers v2, v2 vers v3, toutes deux sans changement de clé) ; le mécanisme (une fonction par saut de version, en mémoire, fichier réécrit à la sauvegarde voulue) est testé avec une version fictive, de bout en bout par `Store::open_with_schema`.

## Dossiers exclus (sous-lot 2.7, `exclusions.rs`)

Les fichiers d'un dossier de la liste (et de ses sous-dossiers) ne laissent **aucune trace** : `note_opened` et `save_position` rendent `Ok(false)` sans rien écrire, `resume_position` rend `None`, `clear_position` ne fait rien. La liste est dans son **propre fichier** (D12) : `preferences.toml` n'accepte aucun chemin par construction.

- **Forme canonique** : à l'ajout, le dossier est résolu par `std::fs::canonicalize` (liens, jonctions, noms courts 8.3, lettres substituées, casse du disque), le préfixe `\\?\` est retiré, et le résultat est écrit. Refusés : relatif ou sans lecteur (`Relative`), inexistant, qui n'est pas un dossier ou inaccessible (`NotAFolder`), plus de 1 024 caractères (`TooLong`, avant tout accès au disque), vide, avec un caractère de contrôle ou non UTF-8 (`Invalid`), 65e entrée (`Full`). La liste et le fichier restent valides dans tous les cas ; un dossier déjà présent (casse, barre finale ou préfixe étendu ignorés) n'est pas ajouté deux fois.
- **Comparaison** (`is_excluded`) : sans entrée, aucun accès au disque. Sinon le chemin est rendu absolu (`std::path::absolute` : `..`, `.`, barres) et **chacun de ses dossiers parents, lui-même compris, est comparé deux fois** : sous sa forme écrite et résolu par le système ; chaque entrée l'est aussi sous sa forme écrite et résolue maintenant. Cela couvre un fichier atteint par un sous-dossier, `..`, une autre casse, une jonction ou un lien symbolique (vers le dossier exclu, ou dans le dossier exclu vers l'extérieur), un nom court, une lettre substituée dans un sens ou dans l'autre, le préfixe `\\?\`, et `\\localhost\C$`, `\\127.0.0.1\C$`, `\\<cet ordinateur>\C$` (ramenés à `C:\`). La comparaison se fait par composantes : `D2` n'est pas dans `D`, un fichier `D.mp4` non plus. Un chemin que le système ne sait pas rendre absolu, ou dont le fichier ou un dossier parent ne se résout pas (introuvable, inaccessible), est **exclu** (en cas de doute, rien n'est enregistré). Un dossier exclu supprimé ensuite reste exclu par son chemin.
- **Récents** (C95) : `add_exclusion` retire tout de suite les récents du dossier, **du disque aussi** (même en mode privé : effacer n'écrit rien de nouveau, un chemin exclu ne doit pas rester dans le dossier de données) et rend leur nombre. L'ordre est : purge des récents, puis écriture de la liste ; si la purge échoue, rien n'est écrit et l'état d'avant est rétabli, donc un nouvel essai recommence tout (aucun récent exclu ne peut revenir au redémarrage). Le fichier écrit ne dépasse jamais 64 Kio **en octets** (un caractère peut en peser 4) : au-delà, « liste pleine », comme à 64 entrées. La reprise (identifiants hachés) ne se purge pas dossier par dossier : elle n'est plus proposée pour ces fichiers, et `clear_resume` l'efface entièrement (bouton « Effacer la reprise de lecture » après un ajout).
- **Fichier illisible** (C102) : trop gros, pas du texte, en-tête absent ou d'une autre version, ligne vide, chemin relatif, trop long ou avec un caractère de contrôle, plus de 64 entrées, ou qui n'est pas un fichier. `exclusions_fault()` le dit ; **rien n'est enregistré** (récents et reprise, journal compris : `recording_allowed` est faux, comme en mode privé) et le fichier n'est **jamais écrasé** : jeter la liste ferait enregistrer des dossiers que l'utilisateur voulait exclure, contrairement aux caches qu'on jette. `add_exclusion` et `remove_exclusion` rendent `FaultyFile`. L'utilisateur le répare ou le supprime à la main (« Ouvrir le dossier des données »), puis « Réessayer » (`reload_exclusions`). Les réglages restent modifiables.
- **Mode privé** : un dossier ajouté ou retiré vaut pour la session sans être écrit (`NotWritten(PrivateMode)`, message dédié), comme tout réglage (C31).
- **Effacement** (C96) : `erase_everything` supprime `exclusions.dat` (et son temporaire). `erase_playback_data` (« Effacer l'historique ») et `reset_preferences` ne la touchent pas : c'est un réglage de protection, pas un historique.
- **Aucun chemin** hors de ce fichier et des récents : erreurs (`ExclusionError`, sans chemin), `Debug` de `Store` (un compteur), journal (identifiants fixes), messages de l'interface (codes traduits ; la liste est montrée à l'utilisateur lui-même, jamais journalisée).
- **Limites connues** : (1) un partage réseau autre que l'administratif local (`\\serveur\partage` qui désigne un dossier local) n'est pas ramené au disque local ; (2) un fichier réuni par un **lien physique** (hard link) à un fichier d'un dossier exclu n'est pas reconnu (rien ne permet de le dire sans identifiant de fichier) ; (3) les comparaisons passent par `to_lowercase` après `canonicalize`, qui rend la casse du disque : un chemin qui n'existe plus peut différer sur des lettres exotiques ; (4) le **lancement par l'Explorateur** (« Ouvrir avec », double-clic) peut alimenter la liste « Documents récents » de Windows **avant** qu'Utsushi ne voie le chemin : ce n'est pas du ressort du lecteur (le dialogue d'Utsushi, lui, ne l'alimente jamais).

## Sur macOS (sous-lot M.9a)

Mêmes fichiers, mêmes bornes et mêmes règles, avec ces différences :

- **Dossier** : `~/Library/Application Support/Utsushi/`, réservé au compte (dossier `0700`, fichiers `0600`).
- **Chiffrement** : CommonCrypto (`CCRandomGenerateBytes`, `CCHmac`), mêmes vecteurs RFC 4231.
- **Chemin normalisé** : minuscules et lettres accentuées en un seul caractère (macOS ouvre le même fichier que son « é » soit écrit en un ou deux caractères) ; les barres ne changent pas.
- **Dossiers exclus** : en plus de l'écriture et de la résolution, chaque dossier parent est comparé par son **emplacement réel** (volume et numéro de dossier). C'est ce qui reconnaît `/System/Volumes/Data/Users/...`, autre chemin de `/Users/...` sans lien symbolique.
- **Limite** : sur un volume qui distingue la casse, deux fichiers qui n'en diffèrent que par là partagent leur position de reprise, et deux dossiers leur exclusion.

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
| dossiers exclus (2.7) | `exclusions()`, `add_exclusion(dir)` -> `AddedExclusion { outcome, recents_removed }`, `remove_exclusion(rang)`, `is_excluded(path)`, `exclusions_fault()`, `reload_exclusions()`, `data_dir()` |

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
| **Préférences** : langue, thème, matrice, options, volume 0 à 100 % (non personnel, le muet n'est pas conservé), version | retrouver ses réglages | l'utilisateur, en local ; aucun chemin | jusqu'à suppression du dossier ; rien d'écrit en mode privé | `reset_preferences` (C33) ; suppression du dossier |
| **Dossiers exclus** (2.7) : chemins de dossiers **en clair**, 64 au plus | ne laisser aucune trace de certains dossiers | l'utilisateur, en local ; aucun journal ni réseau ; les processus de son compte lisent le dossier (non chiffré, comme les récents) | jusqu'au retrait de la ligne | retrait ligne à ligne ; `erase_everything` ; suppression du dossier ; **jamais effacé par un historique effacé** (protection) |
| **Journal** : date et identifiant de faute, jamais de texte libre ; depuis 2.2, deux événements fixes de l'instance unique : `instance-not-joined` (une instance existe mais n'a pas répondu en 2 s, C54) et `instance-pipe-refused` (le tube est tenu par un autre processus ou refusé, C55) ; depuis 2.10, `smtc-unavailable` (contrôles multimédia système indisponibles, C101) | diagnostiquer un fichier abîmé, un second lancement qui n'a pas pu rejoindre l'instance ou des contrôles système indisponibles | l'utilisateur | 64 Kio au plus (tourne) | `erase_everything` ; suppression du dossier |

Limite connue : la clé locale est dans le même dossier que `resume.dat`. Le HMAC empêche de retrouver des chemins par force brute **sans** la clé (un fichier de reprise copié seul, une sauvegarde partielle) ; quelqu'un qui lit tout le dossier peut vérifier une hypothèse de chemin (« ce fichier a-t-il été lu ? »), mais pas énumérer l'historique. La liste des récents, elle, contient les chemins en clair, par nature.

Autres limites connues (second avis, 2026-12-11) :

- **`resume.key` n'est protégé que par l'héritage des droits du profil** : aucune ACL explicite n'est posée, et la clé n'est pas effacée de la mémoire après usage. C'est cohérent avec DPAPI écarté au lot 1 (un processus du même compte lit le dossier de toute façon).
- **Temporaire d'écriture à nom fixe** (`<fichier>.tmp`) : avec deux instances, le dernier écrivain gagne, sans corruption (chaque renommage est atomique) ; l'instance unique (sous-lot 2.2) réduit ce cas (un second lancement rejoint l'instance ouverte) sans l'exclure (`--new-window`, ou instance qui ne répond pas).
- **Repli de casse** : la normalisation du chemin utilise `to_lowercase` de Rust, qui diffère de la comparaison de Windows (table de majuscules du volume) : la reprise peut être perdue pour quelques chemins exotiques (lettres hors ASCII dont le repli diffère).
- **`Debug` de `Store`** écrit à la main : seuls des états et des compteurs, ni la clé locale, ni les chemins des récents, ni le dossier (test `le_debug_du_store_ne_montre_ni_la_cle_ni_un_chemin`).

## Branchement dans l'interface (1.9, partie interface)

Fait, avec le vrai `utsushi.exe` :

- **Démarrage** : `app::open_data` (`Store::open_default`) puis `app::run(command, data)`. Le thème et la matrice de couleur choisis sont appliqués avant la première fenêtre ; le dossier des données introuvable (`%LOCALAPPDATA%` absent ou relatif) n'empêche pas le démarrage : `Data::from_dir(Err(..))` donne une session **en mode privé** (réglages par défaut en mémoire, rien n'est écrit, le mode privé ne se quitte pas, aucune erreur ni journal) et un message dit que le dossier est introuvable et que rien n'est enregistré (« Compris » le masque pour la session).
- **Volume mémorisé** : `preferences.toml` (`volume`, 0 à 100) est lu au démarrage et restauré dans le modèle, la barre (normale et plein écran), le moteur (`Command::Volume`) et le pipeline audio avant le premier bloc PCM ; un volume différent de 100 affiche son OSD à l'ouverture. Les changements de volume programment une écriture après 500 ms sans changement (`VolumeSaveSchedule`) et la fermeture écrit la dernière valeur ; le muet n'est jamais écrit et le volume restauré n'est jamais coupé. Une valeur absente, corrompue ou hors bornes suit les règles du format ci-dessus ; en mode privé, le volume vaut pour la session seulement. `Data::remember_volume` et `Store::remember_volume` portent l'écriture.
- **Panneau des préférences** (maquette, choix 5) : Ctrl+virgule ou bouton « Préférences » ; il remplace la zone vidéo, la lecture est mise en pause (et le reste à la fermeture), le plein écran est quitté, la fenêtre vidéo est masquée ; Échap le ferme (`close-preferences`). Chaque choix est appliqué à la session puis enregistré si les règles le permettent : le panneau dit « mode privé : ce réglage ne sera pas conservé », « fichier illisible : réglage non enregistré tant que vous ne l'avez pas remplacé » ou « n'a pas pu être enregistré » (codes 1 à 3, jamais un chemin).
- **Thème** à chaud (fenêtre et barre du plein écran) ; **matrice de couleur** à chaud : `Command::SetColor` du moteur, appliquée à l'image affichée et aux fichiers suivants (la maquette disait « à la lecture suivante » : l'application immédiate est un peu plus que le cadrage, sans coût : la zone vidéo est masquée pendant le panneau).
- **Langue** : « langue du système », français ou anglais ; appliquée au démarrage et **à chaud** quand on la change dans le panneau (`app::language_of`, `Language::apply`, sous-lot 1.8) ; le nom des langues s'écrit dans la langue elle-même.
- **Récents** sur l'écran vide (maquette, choix 4) : 4 lignes, « Afficher les autres fichiers » jusqu'à 10, chaque ligne est un bouton (nom du fichier, date locale), « Effacer la liste » (avec confirmation, comme « Effacer l'historique... ») ; « Les fichiers récents sont désactivés » si l'option est coupée ou en mode privé, « Aucun fichier récent » sinon. Un fichier entre dans la liste à sa **première image** : un fichier en échec n'y entre pas.
- **Reprise** (`data::resume_target_us`, `data::on_leave`) : à la première image, la lecture saute à la position gardée si elle est à 5 s au moins du début et à 5 s au moins de la fin (une note « Lecture reprise à mm:ss » le dit) ; en quittant un fichier (autre fichier ouvert, fermeture de la fenêtre) la position est gardée dans la même plage, sinon oubliée ; en fin de flux, oubliée. Un fichier en échec ne touche pas à l'ancienne position. Les écritures qui échouent ne gênent pas la lecture et ne s'affichent pas (aucun chemin dans une erreur).
- **Message de première utilisation** (C25) : « Utsushi se souvient de la position de lecture et des derniers fichiers ouverts, uniquement sur cet ordinateur... », boutons « Préférences » et « Compris » ; « Compris » écrit le fichier de préférences (le message ne revient plus ; en mode privé il se tait pour la session et reviendra). Tout réglage enregistré l'acquitte aussi.
- **Message « préférences illisibles »** (C32, C43) : raison traduisible par un code stable (1 à 10, jamais le contenu du fichier), « Remplacer le fichier » (`replace_faulty_preferences`) ou « Fermer » (le message se tait pour la session, le fichier reste intact et rien n'est enregistré).
- **Effacer l'historique...** (panneau, après confirmation : liste des récents, positions de reprise **et clé locale** ; les réglages restent ; `Data::erase_history` = `erase_playback_data`), **Effacer la liste** (écran vide, avec la liste), **Réinitialiser les réglages** (après confirmation dans le panneau, C33). Le bouton d'historique est un écart de la maquette validée, voulu pour la vie privée.

Tests : `data.rs` (26, sans fenêtre : C25 à C29, C31 à C33, C43, fichiers hostiles, mode privé, fonctions coupées, purge à 365 jours, 10 récents, effacement, échec d'écriture), `tests/donnees.rs` (4, le vrai `utsushi.exe`, `%LOCALAPPDATA%` redirigé, fenêtre fermée par `WM_CLOSE` : reprise retrouvée à la deuxième lecture, fonctions coupées = aucun fichier, mode privé = aucun fichier, préférences illisibles = fichier conservé et journal sans chemin ; `#[ignore]`, `scripts/verify.ps1`), `tests/dialogue_recent.rs` (C26 de bout en bout, voir plus bas).

### La liste « Documents récents » de Windows (C26)

`FOS_DONTADDTORECENT` est posé par le dialogue (test des options). Le test de bout en bout (`tests/dialogue_recent.rs`, `#[ignore]`) pilote sa propre fenêtre de dialogue (messages à une fenêtre du processus, masquée dès qu'elle apparaît), choisit un fichier fictif `ZZ-TEST-c26-*` et compare le dossier `Recent` de l'utilisateur avant et après ; un **témoin** (le même dialogue sans `FOS_DONTADDTORECENT`) doit, lui, y laisser un raccourci (supprimé ensuite), sinon le test ne prouverait rien. **Sur le poste de développement le réglage Windows « Afficher les fichiers récemment utilisés » est coupé** (`Start_TrackDocs = 0`) : le témoin ne peut pas réussir, le test le dit (« NON VÉRIFIÉ ») et sort sans rien prouver. À rejouer sur un poste où ce réglage est actif.

### Reste

- **journal** : seules les fautes du stockage s'écrivent, plus les deux événements de l'instance unique (2.2, `Data::instance_notice`), `operation-failed osd-window` (2.8, C62), `smtc-unavailable` (2.10, `Data::smtc_unavailable`, C101) et `sandbox-repair <issue>` (pré-version V2, `Data::sandbox_repair_event` : identifiant fixe sans chemin ni nom d'utilisateur, jamais écrit en mode privé, effacé avec le journal) ; brancher d'autres fautes du principal sur `Event` si besoin (aucune ne porte de chemin) ;
- **« Tout effacer »** (`erase_everything`, qui supprime aussi le journal et le dossier) n'a pas de bouton : l'historique, la clé et les réglages s'effacent par les trois boutons du panneau, le journal reste (64 Kio, sans chemin) ;
- **test de C26 de bout en bout** sur un poste dont le suivi des documents récents est actif (voir plus haut).
