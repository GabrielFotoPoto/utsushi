# Journal des changements

Format inspiré de [Keep a Changelog](https://keepachangelog.com/fr/1.1.0/).

## Non publié

- Spike S3 (jetable, `spikes/s3-ui/`) : interface Slint 1.19 avec accessibilité, thème TOML et textes Fluent, mesures d'empreinte et verdict sur l'issue #12 (voir `spikes/s3-ui/README.md`).
- Spike S1 (audio sans interface) : `spikes/s1-audio/` (downmix BS.775, sonie EBU R128, limiteur vraie crête, rééchantillonnage, décodeurs multicanal, sortie Windows) et son rapport de mesures ; code jetable.
- Spike S2 (jetable, `spikes/s2-gpu/`) : décodage Media Foundation H.264 et HEVC dans un processus fils, partage GPU zéro-copie (poignées NT + fence) vers wgpu DX12, mesures et rapport ; CI Windows (format, clippy, tests, construction) et audit des dépendances.

- Licence GPL-3.0-or-later : ajout du fichier `LICENSE` et de la mention dans le README.
- Cadrage : quatre décisions prises le 2026-12-10 (licence, ordre des systèmes, codecs à brevets, données par défaut).
- Cadrage : intégration des relectures croisées Fable / Gemini (accords, divergences en attente de décision, angles morts, feuille de route en lots à critère exécutable) et première version du modèle de menace.
- Cadrage : quatre décisions du 2026-12-10 (3 processus, sonie -18 LUFS, lot 1 petit en vidéo seule, interface Slint avec spike S3) et intégration de l'avis Gemini-Carbon (partage GPU, `epoch_id`, cache haché, licence de rav1d-safe) ; modèle de menace à 3 processus et cache haché.
