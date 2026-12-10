# Spike S1 : audio sans interface (code jetable)

Réponses mesurées aux questions audio de la piste 0 du [cadrage](../../docs/CADRAGE.md) : downmix 5.1/7.1 vers stéréo (BS.775 maison, option « voix claires »), sonie EBU R128, limiteur -1 dBTP, rééchantillonnage, décodeurs multicanal, sortie Windows. Résultats et verdict : [RAPPORT.md](RAPPORT.md). Ce code est jetable : il sert à décider, pas à être repris tel quel (le lot 2 recréera `utsushi-audio`).

Aucun fichier de test n'est versionné : tout est généré par le code (voix synthétique, bruit rose, sinus). ffmpeg n'intervient que pour fabriquer des fichiers encodés de test et leur décodage de référence (`scripts/make-codecs.ps1`) ; ce n'est pas une dépendance.

## Reproduire (Windows, Rust 1.95 ou plus)

```powershell
cd spikes/s1-audio
cargo test --release                    # 11 critères GIVEN / WHEN / THEN (tests/criteres.rs)
cargo clippy --release --all-targets -- -D warnings ; cargo deny check
cargo run --release -- report           # voix/effets, sonie par scène, estimation précoce, cibles
cargo run --release -- gen out 20       # WAV 5.1 de synthèse dans out/
powershell -File scripts/make-codecs.ps1 out    # encode et décode de référence (ffmpeg requis)
cargo run --release -- codecs out       # décodeurs Utsushi contre la référence
cargo run --release -- bench out/ac3-51.ac3     # CPU par étage
cargo run --release -- play 48000       # sortie cpal (silence ; --audible pour un sinus à -30 dBFS)
cargo run --release -- render out/ac3-51.ac3 sortie.wav --target -18 --voices 3 --compress
```

## Contenu

| Fichier | Rôle |
|---|---|
| `src/downmix.rs` | BS.775 (5.1, 7.1), gain du centre, LFE optionnel avec passe-haut, compresseur lié |
| `src/limiter.rs` | limiteur à anticipation, vraie crête par sur-échantillonnage x4, flux par blocs |
| `src/chain.rs` | chaîne complète et mesure `ebur128` |
| `src/resample.rs` | `rubato` (FFT) |
| `src/decode.rs`, `src/ac3.rs` | Symphonia (WAV, FLAC, Vorbis, démultiplexage MP4/MKV) et `oxideav-ac3` |
| `src/play.rs` | sonde de sortie `cpal` (rappels, gigue, latence annoncée) |
| `src/synth.rs`, `src/dsp.rs` | signaux de test et filtres |

Données : aucune donnée personnelle, aucun réseau ; les fichiers temporaires des tests sont créés dans le dossier temporaire et supprimés.
