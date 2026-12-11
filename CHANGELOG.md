# Journal des changements

Format inspiré de [Keep a Changelog](https://keepachangelog.com/fr/1.1.0/).

## Non publié

- Contrats IPC versionnés (sous-lot 1.2, issue #41) : `utsushi-ipc` définit les huit messages (`Hello`, `Open`, `Probe`, `PoolInit`, `FrameReady`, `FrameRelease`, `Eos`, `Error`) avec `epoch_id`, leur format binaire à longueur préfixée écrit à la main (sans dépendance), un décodage borné (trame de 256 octets au plus, aucune allocation guidée par le message), des erreurs typées (`IpcError`) et l'automate `Session` qui refuse les messages valides mais hors séquence (deux `PoolInit`, `FrameReady` avant `PoolInit`, `FrameReady` après `Eos`, `FrameRelease` venu du fils), les `slot` hors pool, les `fence_val` non croissantes et les messages d'une époque périmée en excès. Aucun message ne porte de chemin. Protocole documenté dans `docs/IPC.md` (Mermaid et BPMN 2.0). Un `Open` de seek rend les emplacements sans `FrameRelease` et `Session::close()` arrête la session après une erreur de décodage. Écarts avec S2 : `epoch` dans `FrameReady`, `FrameRelease` et `Eos` ; un seek est un nouvel `Open`. 67 tests dont des tests à l'aléatoire déterministes (générateur maison). Aucune donnée personnelle : le contrat ne transporte ni chemin, ni nom, ni titre.

- Micro-spike 1.2a (jetable, `spikes/s12a-poignee/`, issue #50) : ouverture Media Foundation par poignée dupliquée (`IStream` sur `HANDLE`), sans chemin, en processus fils, y compris en AppContainer sans capacité ; mesures H.264 et HEVC, seeks et fuite ; verdict et coût pour 1.3 et 1.4 dans son `RAPPORT.md` ; CI du spike.

- Socle du lot 1 (sous-lot 1.1, issue #40) : espace de travail Cargo avec six crates squelettes (`utsushi-ipc`, `-media`, `-analyze`, `-render`, `-ui`, `-app`), `deny.toml` commun (licences compatibles GPL-3.0-or-later, avis, sources), CI Windows (`fmt`, `clippy -D warnings`, tests, construction) et `cargo deny`, `scripts/verify.ps1`. Aucune dépendance, aucune logique. CodeQL et les contrôles propres aux sous-lots suivants (cohérence `windows` / `wgpu-hal`, UI Automation, fuzz) restent à ajouter.

- Cadrage du lot 1 (`docs/LOT-1.md`) : intention, critères GIVEN / WHEN / THEN, sous-lots 1.0 à 1.10 (25 jours, non mesurés), CI à compléter, cinq questions de vie privée. Spike S4 (jetable, `spikes/s4-composition/`) : mesure des deux compositions de la vidéo et de l'interface (moteur wgpu de Slint contre surface wgpu dédiée), recommandation de la surface dédiée ; CI du spike S4.

- Spike S3 (jetable, `spikes/s3-ui/`) : interface Slint 1.19 avec accessibilité, thème TOML et textes Fluent, mesures d'empreinte et verdict sur l'issue #12 (voir `spikes/s3-ui/README.md`).
- Spike S1 (audio sans interface) : `spikes/s1-audio/` (downmix BS.775, sonie EBU R128, limiteur vraie crête, rééchantillonnage, décodeurs multicanal, sortie Windows) et son rapport de mesures ; code jetable.
- Spike S2 (jetable, `spikes/s2-gpu/`) : décodage Media Foundation H.264 et HEVC dans un processus fils, partage GPU zéro-copie (poignées NT + fence) vers wgpu DX12, mesures et rapport ; CI Windows (format, clippy, tests, construction) et audit des dépendances.

- Licence GPL-3.0-or-later : ajout du fichier `LICENSE` et de la mention dans le README.
- Cadrage : quatre décisions prises le 2026-12-10 (licence, ordre des systèmes, codecs à brevets, données par défaut).
- Cadrage : intégration des relectures croisées Fable / Gemini (accords, divergences en attente de décision, angles morts, feuille de route en lots à critère exécutable) et première version du modèle de menace.
- Cadrage : quatre décisions du 2026-12-10 (3 processus, sonie -18 LUFS, lot 1 petit en vidéo seule, interface Slint avec spike S3) et intégration de l'avis Gemini-Carbon (partage GPU, `epoch_id`, cache haché, licence de rav1d-safe) ; modèle de menace à 3 processus et cache haché.
