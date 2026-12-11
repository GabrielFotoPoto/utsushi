# Journal des changements

Format inspiré de [Keep a Changelog](https://keepachangelog.com/fr/1.1.0/).

## Non publié

- Sous-lot 1.0 du lot 1 : maquette HTML autonome de la fenêtre du lecteur (`docs/maquette/lecteur.html`), à valider par l'utilisateur avant tout code d'interface : états, trois thèmes, français et anglais, plein écran avec barre en surimpression, préférences, accessibilité mesurée, six choix à valider. Données fictives, aucune ressource externe.
- Cadrage du lot 1 (`docs/LOT-1.md`) : intention, critères GIVEN / WHEN / THEN, sous-lots 1.0 à 1.10 (25 jours, non mesurés), CI à compléter, cinq questions de vie privée. Spike S4 (jetable, `spikes/s4-composition/`) : mesure des deux compositions de la vidéo et de l'interface (moteur wgpu de Slint contre surface wgpu dédiée), recommandation de la surface dédiée ; CI du spike S4.

- Spike S3 (jetable, `spikes/s3-ui/`) : interface Slint 1.19 avec accessibilité, thème TOML et textes Fluent, mesures d'empreinte et verdict sur l'issue #12 (voir `spikes/s3-ui/README.md`).
- Spike S1 (audio sans interface) : `spikes/s1-audio/` (downmix BS.775, sonie EBU R128, limiteur vraie crête, rééchantillonnage, décodeurs multicanal, sortie Windows) et son rapport de mesures ; code jetable.
- Spike S2 (jetable, `spikes/s2-gpu/`) : décodage Media Foundation H.264 et HEVC dans un processus fils, partage GPU zéro-copie (poignées NT + fence) vers wgpu DX12, mesures et rapport ; CI Windows (format, clippy, tests, construction) et audit des dépendances.

- Licence GPL-3.0-or-later : ajout du fichier `LICENSE` et de la mention dans le README.
- Cadrage : quatre décisions prises le 2026-12-10 (licence, ordre des systèmes, codecs à brevets, données par défaut).
- Cadrage : intégration des relectures croisées Fable / Gemini (accords, divergences en attente de décision, angles morts, feuille de route en lots à critère exécutable) et première version du modèle de menace.
- Cadrage : quatre décisions du 2026-12-10 (3 processus, sonie -18 LUFS, lot 1 petit en vidéo seule, interface Slint avec spike S3) et intégration de l'avis Gemini-Carbon (partage GPU, `epoch_id`, cache haché, licence de rav1d-safe) ; modèle de menace à 3 processus et cache haché.
