//! Sortie audio (cpal / WASAPI) : ouvre un flux stereo f32, mesure rappels, gigue et latence
//! annoncee. Joue du silence par defaut ; `audible` joue un sinus 440 Hz a -30 dBFS.

use cpal::{
    BufferSize, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Stats {
    intervals_ms: Vec<f64>,
    frames: Vec<usize>,
    latency_ms: Vec<f64>,
    last: Option<Instant>,
    errors: usize,
}

pub fn probe(rate: u32, buffer: Option<u32>, seconds: u64, audible: bool) -> Result<String, String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("aucun peripherique de sortie")?;
    let name = device.description().map(|d| d.to_string()).unwrap_or_default();
    let mut report = format!("hote {:?}, peripherique par defaut : {name}\n", host.id());
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    report += &format!("format par defaut : {default:?}\n");
    let configs: Vec<_> = device.supported_output_configs().map_err(|e| e.to_string())?.collect();
    let mut rates: Vec<u32> = configs.iter().flat_map(|c| [c.min_sample_rate(), c.max_sample_rate()]).collect();
    rates.sort_unstable();
    rates.dedup();
    let max_channels = configs.iter().map(|c| c.channels()).max().unwrap_or(0);
    report += &format!(
        "{} configurations ; canaux max {max_channels} ; frequences {rates:?}\n",
        configs.len()
    );
    let config = StreamConfig {
        channels: 2,
        sample_rate: rate,
        buffer_size: buffer.map_or(BufferSize::Default, BufferSize::Fixed),
    };
    let stats = Arc::new(Mutex::new(Stats::default()));
    let (s, e) = (stats.clone(), stats.clone());
    let mut phase = 0.0f32;
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let now = Instant::now();
                let mut st = s.lock().unwrap();
                if let Some(last) = st.last.replace(now) {
                    st.intervals_ms.push(now.duration_since(last).as_secs_f64() * 1e3);
                }
                st.frames.push(data.len() / 2);
                let ts = info.timestamp();
                st.latency_ms.push(ts.playback.duration_since(ts.callback).as_secs_f64() * 1e3);
                for f in data.as_chunks_mut::<2>().0 {
                    let v = if audible {
                        0.03 * (phase * std::f32::consts::TAU).sin()
                    } else {
                        0.0
                    };
                    phase = (phase + 440.0 / rate as f32).fract();
                    f.fill(v);
                }
            },
            move |_err| e.lock().unwrap().errors += 1,
            None,
        )
        .map_err(|e| format!("ouverture {rate} Hz stereo f32 refusee : {e}"))?;
    stream.play().map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_secs(seconds));
    drop(stream);
    let st = stats.lock().unwrap();
    let stat = |v: &[f64]| {
        let mut s = v.to_vec();
        s.sort_by(|a, b| a.total_cmp(b));
        (
            s.first().copied().unwrap_or(0.0),
            s.get(s.len() / 2).copied().unwrap_or(0.0),
            s.last().copied().unwrap_or(0.0),
        )
    };
    report += &format!(
        "flux {rate} Hz stereo f32, tampon {buffer:?} : {} rappels, {} images/rappel (mediane), erreurs {}\n  intervalle ms (min/med/max) {:?}\n  latence annoncee ms (min/med/max) {:?}\n",
        st.frames.len(),
        st.frames.get(st.frames.len() / 2).copied().unwrap_or(0),
        st.errors,
        stat(&st.intervals_ms),
        stat(&st.latency_ms)
    );
    Ok(report)
}
