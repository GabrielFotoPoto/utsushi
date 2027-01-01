//! Lecture et validation des balises de sonie ReplayGain et R128 (#7, PR 4).
//!
//! Exécuté uniquement dans le processus confiné `utsushi-audio --measure` (via Symphonia), lorsque le fichier
//! contient exactement une piste audio (pistes non décodables comprises). Tout doute, incohérence, doublon
//! contradictoire ou valeur hors bornes renvoie `None` et déclenche l'analyse `ebur128`.
//!
//! Note sur la crête : la crête ReplayGain est en général une crête d'échantillon (sample peak), pas une vraie
//! crête (true peak) ; le limiteur couvre l'écart lors de la lecture.
//!
//! Note sur Opus : aucun décodage Opus n'existe aujourd'hui ; tout futur décodeur devra vérifier si
//! `output_gain` (`OpusHead`, RFC 7845) est déjà appliqué avant d'utiliser `R128_TRACK_GAIN`.
#![forbid(unsafe_code)]

use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::Track;
use symphonia::core::meta::{Metadata, MetadataRevision, RawValue, StandardTag, Tag};
use utsushi_ipc::limits::{MAX_TRUE_PEAK_DBTP, MIN_TRUE_PEAK_DBTP};

use crate::measure::revalidate_measure;
use crate::normalize::{LoudnessMeasure, MAX_TARGET_LUFS};

/// Longueur maximale (en octets) d'une valeur texte de balise avant analyse.
pub const MAX_TAG_VALUE_BYTES: usize = 64;
/// Bornes acceptées sur le gain porté par une balise, en dB.
const MIN_TAG_GAIN_DB: f32 = -30.0;
const MAX_TAG_GAIN_DB: f32 = 30.0;
/// Bornes acceptées sur `REPLAYGAIN_REFERENCE_LOUDNESS`, en LUFS ou en dB SPL.
const MIN_REF_LOUDNESS_LUFS: f32 = -30.0;
const MAX_REF_LOUDNESS_LUFS: f32 = -10.0;
const MIN_REF_SPL_DB: f32 = 77.0;
const MAX_REF_SPL_DB: f32 = 97.0;
/// Écart de conversion entre dB SPL et LUFS (-18 LUFS == 89 dB SPL -> `spl - 107.0`).
const SPL_TO_LUFS_OFFSET: f32 = 107.0;
/// Référence ReplayGain par défaut (en LUFS) lorsque `REPLAYGAIN_REFERENCE_LOUDNESS` est absente.
const DEFAULT_REPLAYGAIN_REF_LUFS: f32 = -18.0;
/// Référence fixe R128 (en LUFS) pour `R128_TRACK_GAIN`.
const R128_REF_LUFS: f32 = -23.0;
/// Tolérance maximale (en dB), par écart à la première valeur lue, entre occurrences d'une même balise avant rejet pour ambiguïté.
const DUPLICATE_TOLERANCE_DB: f32 = 0.05;
/// Borne supérieure de la crête linéaire ReplayGain (`]0.0, 10.0]`, soit jusqu'à +20 dBTP).
const MAX_PEAK_LINEAR: f32 = 10.0;

/// Vérifie que le conteneur expose exactement une piste audio, pistes audio non décodables comprises.
/// Si une piste a `codec_params == None`, son type est incertain (elle peut être audio non reconnue par
/// Symphonia) : dans le doute, on renvoie `false` pour forcer l'analyse `ebur128`.
#[must_use]
pub fn has_single_audio_track(tracks: &[Track]) -> bool {
    let mut audio_count = 0usize;
    for track in tracks {
        match track.codec_params {
            Some(CodecParameters::Audio(_)) => audio_count += 1,
            Some(_) => {}
            None => return false,
        }
    }
    audio_count == 1
}

#[derive(Clone, Copy, Debug, Default)]
enum TagSlot {
    #[default]
    Absent,
    Value(f32),
    Invalid,
}

impl TagSlot {
    fn record(&mut self, parsed: Option<f32>) {
        match (*self, parsed) {
            (_, None) => *self = Self::Invalid,
            (Self::Absent, Some(v)) => *self = Self::Value(v),
            (Self::Value(prev), Some(v)) => {
                if (prev - v).abs() > DUPLICATE_TOLERANCE_DB {
                    *self = Self::Invalid;
                }
            }
            (Self::Invalid, _) => {}
        }
    }
}

/// Accumulateur pur de balises ReplayGain / R128 sur une ou plusieurs révisions de métadonnées.
#[derive(Clone, Debug, Default)]
pub struct ReplayGainCollector {
    r128_track_gain: TagSlot,
    rg_track_gain: TagSlot,
    rg_track_peak: TagSlot,
    rg_ref_lufs: TagSlot,
    rejected: bool,
}

impl ReplayGainCollector {
    /// Enregistre une balise standardisée par Symphonia (les balises `ALBUM` sont ignorées).
    pub fn push_std_tag(&mut self, std: &StandardTag) {
        match std {
            StandardTag::ReplayGainTrackGain(v) => self.rg_track_gain.record(parse_gain_db(v)),
            StandardTag::ReplayGainTrackPeak(v) => self.rg_track_peak.record(parse_peak_dbtp(v)),
            StandardTag::ReplayGainReferenceLoudness(v) => self.rg_ref_lufs.record(parse_reference_lufs(v)),
            _ => {}
        }
    }

    /// Enregistre une balise brute `(key, value)` (cas non convertis en `StandardTag` par Symphonia :
    /// `R128_TRACK_GAIN`, `REPLAYGAIN_REFERENCE_LOUDNESS` en APEv2, et clés Matroska après `@`).
    /// Ne traite pas `TXXX` (ID3v2 ReplayGain est déjà converti en `StandardTag` par Symphonia, et
    /// `R128_TRACK_GAIN` ne doit pas être lu depuis `TXXX`).
    pub fn push_raw_tag(&mut self, key: &str, value: Option<&str>, per_track: bool) {
        let (target_name, name) = key.split_once('@').unwrap_or(("", key));
        if name.eq_ignore_ascii_case("R128_TRACK_GAIN") {
            self.r128_track_gain.record(value.and_then(parse_r128_gain_db));
        } else if name.eq_ignore_ascii_case("REPLAYGAIN_TRACK_GAIN") {
            self.rg_track_gain.record(value.and_then(parse_gain_db));
        } else if name.eq_ignore_ascii_case("REPLAYGAIN_TRACK_PEAK") {
            self.rg_track_peak.record(value.and_then(parse_peak_dbtp));
        } else if name.eq_ignore_ascii_case("REPLAYGAIN_REFERENCE_LOUDNESS") {
            self.rg_ref_lufs.record(value.and_then(parse_reference_lufs));
        } else if name.eq_ignore_ascii_case("REPLAYGAIN_GAIN") {
            if is_track_scoped(target_name, per_track) {
                self.rg_track_gain.record(value.and_then(parse_gain_db));
            }
        } else if name.eq_ignore_ascii_case("REPLAYGAIN_PEAK") && is_track_scoped(target_name, per_track) {
            self.rg_track_peak.record(value.and_then(parse_peak_dbtp));
        }
    }

    fn push_tag(&mut self, tag: &Tag, per_track: bool) {
        if let Some(std) = &tag.std {
            self.push_std_tag(std);
            return;
        }
        let val = match &tag.raw.value {
            RawValue::String(s) => Some(s.as_str()),
            _ => None,
        };
        self.push_raw_tag(&tag.raw.key, val, per_track);
    }

    /// Parcourt l'ensemble d'une révision (`media` et `per_track`).
    ///
    /// `per_track` n'est accepté que si `allow_per_track` est vrai (fichier à une seule piste, tous types
    /// confondus). Sinon, toute balise de volume piste dans `per_track` rejette le résultat (retour `None`
    /// vers l'analyse), même si `media` porte une balise valide ; les balises `per_track` sans rapport avec
    /// le volume sont ignorées.
    pub fn push_revision(&mut self, rev: &MetadataRevision, allow_per_track: bool) {
        for tag in &rev.media.tags {
            self.push_tag(tag, false);
        }
        for pt in &rev.per_track {
            for tag in &pt.metadata.tags {
                if allow_per_track {
                    self.push_tag(tag, true);
                } else if is_track_loudness_tag(tag) {
                    self.rejected = true;
                }
            }
        }
    }

    /// Résout la mesure finale selon la priorité `R128_TRACK_GAIN` > `REPLAYGAIN_TRACK_GAIN` et les bornes strictes.
    #[must_use]
    pub fn finish(self) -> Option<LoudnessMeasure> {
        if self.rejected {
            return None;
        }
        match self.r128_track_gain {
            TagSlot::Value(gain_db) => {
                let integrated_lufs = R128_REF_LUFS - gain_db;
                return resolve_without_peak(integrated_lufs);
            }
            TagSlot::Invalid => return None,
            TagSlot::Absent => {}
        }

        let TagSlot::Value(gain_db) = self.rg_track_gain else {
            return None;
        };
        let ref_lufs = match self.rg_ref_lufs {
            TagSlot::Absent => DEFAULT_REPLAYGAIN_REF_LUFS,
            TagSlot::Value(v) => v,
            TagSlot::Invalid => return None,
        };
        let integrated_lufs = ref_lufs - gain_db;

        match self.rg_track_peak {
            TagSlot::Value(peak_dbtp) => revalidate_measure(integrated_lufs, peak_dbtp),
            TagSlot::Absent => resolve_without_peak(integrated_lufs),
            TagSlot::Invalid => None,
        }
    }
}

/// Extrait la mesure de sonie depuis toutes les révisions de `metadata` (de la plus ancienne à la plus récente).
#[must_use]
pub fn parse_loudness_from_metadata(metadata: &mut Metadata<'_>, allow_per_track: bool) -> Option<LoudnessMeasure> {
    let mut collector = ReplayGainCollector::default();
    while let Some(rev) = metadata.pop() {
        collector.push_revision(&rev, allow_per_track);
    }
    if let Some(rev) = metadata.current() {
        collector.push_revision(rev, allow_per_track);
    }
    collector.finish()
}

/// Point d'entrée pur sur une liste d'entrées brutes `(key, value, per_track)` (tests et fuzzing).
#[must_use]
pub fn parse_loudness_from_raw_entries<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Option<LoudnessMeasure> {
    let mut collector = ReplayGainCollector::default();
    for (key, value, per_track) in entries {
        collector.push_raw_tag(key, Some(value), per_track);
    }
    collector.finish()
}

fn is_track_loudness_tag(tag: &Tag) -> bool {
    if let Some(std) = &tag.std {
        return matches!(
            std,
            StandardTag::ReplayGainTrackGain(_)
                | StandardTag::ReplayGainTrackPeak(_)
                | StandardTag::ReplayGainReferenceLoudness(_)
        );
    }
    let (target_name, name) = tag.raw.key.split_once('@').unwrap_or(("", &tag.raw.key));
    name.eq_ignore_ascii_case("R128_TRACK_GAIN")
        || name.eq_ignore_ascii_case("REPLAYGAIN_TRACK_GAIN")
        || name.eq_ignore_ascii_case("REPLAYGAIN_TRACK_PEAK")
        || name.eq_ignore_ascii_case("REPLAYGAIN_REFERENCE_LOUDNESS")
        || ((name.eq_ignore_ascii_case("REPLAYGAIN_GAIN") || name.eq_ignore_ascii_case("REPLAYGAIN_PEAK"))
            && is_track_scoped(target_name, true))
}

fn is_track_scoped(target_name: &str, per_track: bool) -> bool {
    target_name.eq_ignore_ascii_case("TRACK")
        || target_name.eq_ignore_ascii_case("SONG")
        || (target_name.is_empty() && per_track)
}

/// Sans crête valide, la balise n'est acceptée que si `integrated_lufs >= MAX_TARGET_LUFS` (-16 LUFS),
/// avec `true_peak_dbtp = 0.0` (aucune montée de gain possible quelle que soit la cible -23..-16).
fn resolve_without_peak(integrated_lufs: f32) -> Option<LoudnessMeasure> {
    if !integrated_lufs.is_finite() || integrated_lufs < MAX_TARGET_LUFS {
        return None;
    }
    revalidate_measure(integrated_lufs, 0.0)
}

fn strip_ascii_suffix_ignore_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    let tail = s.get(split..)?;
    tail.eq_ignore_ascii_case(suffix).then(|| &s[..split])
}

fn parse_gain_db(raw: &str) -> Option<f32> {
    if raw.len() > MAX_TAG_VALUE_BYTES {
        return None;
    }
    let s = raw.trim();
    let num_str = strip_ascii_suffix_ignore_case(s, "db").map_or(s, str::trim_end);
    let v: f32 = num_str.parse().ok()?;
    (v.is_finite() && (MIN_TAG_GAIN_DB..=MAX_TAG_GAIN_DB).contains(&v)).then_some(v)
}

fn parse_peak_dbtp(raw: &str) -> Option<f32> {
    if raw.len() > MAX_TAG_VALUE_BYTES {
        return None;
    }
    let v: f32 = raw.trim().parse().ok()?;
    if !v.is_finite() || v <= 0.0 || v > MAX_PEAK_LINEAR {
        return None;
    }
    let dbtp = 20.0 * v.log10();
    (dbtp.is_finite() && (MIN_TRUE_PEAK_DBTP..=MAX_TRUE_PEAK_DBTP).contains(&dbtp)).then_some(dbtp)
}

fn parse_reference_lufs(raw: &str) -> Option<f32> {
    if raw.len() > MAX_TAG_VALUE_BYTES {
        return None;
    }
    let s = raw.trim();
    if let Some(prefix) = strip_ascii_suffix_ignore_case(s, "lufs") {
        let v: f32 = prefix.trim_end().parse().ok()?;
        return (v.is_finite() && (MIN_REF_LOUDNESS_LUFS..=MAX_REF_LOUDNESS_LUFS).contains(&v)).then_some(v);
    }
    if let Some(prefix) = strip_ascii_suffix_ignore_case(s, "db spl")
        .or_else(|| strip_ascii_suffix_ignore_case(s, "dbspl"))
        .or_else(|| strip_ascii_suffix_ignore_case(s, "db"))
    {
        let spl: f32 = prefix.trim_end().parse().ok()?;
        return (spl.is_finite() && (MIN_REF_SPL_DB..=MAX_REF_SPL_DB).contains(&spl))
            .then_some(spl - SPL_TO_LUFS_OFFSET);
    }
    let v: f32 = s.parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    if (MIN_REF_LOUDNESS_LUFS..=MAX_REF_LOUDNESS_LUFS).contains(&v) {
        Some(v)
    } else if (MIN_REF_SPL_DB..=MAX_REF_SPL_DB).contains(&v) {
        Some(v - SPL_TO_LUFS_OFFSET)
    } else {
        None
    }
}

fn parse_r128_gain_db(raw: &str) -> Option<f32> {
    if raw.len() > MAX_TAG_VALUE_BYTES {
        return None;
    }
    let q78: i16 = raw.trim().parse().ok()?;
    let gain_db = f32::from(q78) / 256.0;
    (gain_db.is_finite() && (MIN_TAG_GAIN_DB..=MAX_TAG_GAIN_DB).contains(&gain_db)).then_some(gain_db)
}
