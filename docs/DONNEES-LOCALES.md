# Données locales : préférences, reprise de lecture, fichiers récents (sous-lot 1.9)

Statut : **sous-lot 1.9 complet** (2026-12-11). Le stockage et sa logique vivent dans la crate `utsushi-store` (PR #85) ; le branchement à la fenêtre du lecteur (panneau des préférences, messages, liste des récents, reprise à l'ouverture et à la fermeture) est dans `utsushi-app` (`data.rs`, `app.rs`) et `utsushi-ui` (`ui/preferences.slint`) : voir « Branchement dans l'interface ». Critères : C25 à C29, C31 à C33, C43 de [LOT-1.md](LOT-1.md) ; menaces 7 et 12 de [MODELE-MENACE.md](MODELE-MENACE.md) ; décision D5.

## Fichiers

Tout est dans `%LOCALAPPDATA%\Utsushi\` (`default_dir()` ; refus si la variable est absente ou relative). Les noms sont fixes : aucun nom de fichier vidéo n'apparaît dans le dossier.

| Fichier | Contenu | Bornes | Écrit quand |
|---|---|---|---|
| `preferences.toml` | langue, thème, matrice de couleur, reprise, récents, mode privé, « toujours au-dessus », plein écran au démarrage, position et taille de la fenêtre (`window_x`, `window_y`, `window_w`, `window_h`, quatre entiers ou aucun, **pas de zoom**), `version` | 16 Kio ; sous-ensemble strict de TOML (voir plus bas) | l'utilisateur change un réglage ou acquitte le message de première utilisation, hors mode privé ; la position et la taille à la fermeture de la fenêtre (si elles ont changé, hors mode privé, une fois le message de première utilisation acquitté) |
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

Sous-ensemble strict de TOML, lu à la main (comme l'IPC : aucune dépendance, D4) : une ligne `clé = valeur`, valeur texte `"[a-z0-9_-]{0,32}"`, entier de 10 chiffres au plus ou `true`/`false` ; commentaires `#` en début de ligne ; ni table, ni tableau, ni échappement, ni commentaire en fin de ligne. Ordre des contrôles : taille, UTF-8, **version** (rien d'autre n'est lu si elle est absente, non entière, supérieure à celle du programme ou inférieure à la plus ancienne connue), syntaxe, doublons, migration en mémoire, schéma fermé (une clé inconnue refuse tout ; une clé absente prend sa valeur par défaut). `version = 2` (sous-lot 2.6) : un entier peut être précédé de `-` (position de fenêtre à gauche ou au-dessus de l'écran principal ; seules `window_x` et `window_y` l'acceptent, bornées à 100 000 en valeur absolue), `window_w` et `window_h` valent de 1 à 100 000, et les quatre clés de fenêtre vont ensemble ou pas du tout ; la version 1 est migrée sans perte (une clé absente prend sa valeur par défaut) et un fichier v2 est refusé par un lecteur v1. La table de migrations a une entrée (v1 vers v2) ; le mécanisme (une fonction par saut de version, en mémoire, fichier réécrit à la sauvegarde voulue) est testé avec une version fictive, de bout en bout par `Store::open_with_schema`.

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

## Branchement dans l'interface (1.9, partie interface)

Fait, avec le vrai `utsushi.exe` :

- **Démarrage** : `app::open_data` (`Store::open_default`) puis `app::run(command, data)`. Le thème et la matrice de couleur choisis sont appliqués avant la première fenêtre ; le dossier des données introuvable (`%LOCALAPPDATA%` absent ou relatif) n'empêche pas le démarrage : `Data::from_dir(Err(..))` donne une session **en mode privé** (réglages par défaut en mémoire, rien n'est écrit, le mode privé ne se quitte pas, aucune erreur ni journal) et un message dit que le dossier est introuvable et que rien n'est enregistré (« Compris » le masque pour la session).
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

- **journal** : seules les fautes du stockage s'écrivent ; brancher celles du principal sur `Event` si besoin (aucune ne porte de chemin) ;
- **« Tout effacer »** (`erase_everything`, qui supprime aussi le journal et le dossier) n'a pas de bouton : l'historique, la clé et les réglages s'effacent par les trois boutons du panneau, le journal reste (64 Kio, sans chemin) ;
- **test de C26 de bout en bout** sur un poste dont le suivi des documents récents est actif (voir plus haut).
