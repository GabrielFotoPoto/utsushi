//! Coût de la superposition des retours à l'écran (sous-lot 2.8), mesuré comme dans le spike S73 (`RAPPORT.md`, section 3) :
//! CPU et mémoire du **processus du lecteur** pendant la lecture d'une vidéo de synthèse **1080p60**, avec le vrai moteur
//! (fils de décodage et rendu GPU), la vraie fenêtre fille de la vidéo et la vraie superposition (`Overlay`). Le CPU des
//! **fils de décodage** (autres processus) n'est pas dans la mesure : il est le même avec et sans superposition.
//!
//! Phases de 5 s : témoin sans superposition, superposition créée puis cachée, visible et immobile, texte changé toutes
//! les 500 ms, texte changé à chaque tour de 16 ms (pire cas), puis de nouveau le témoin (dérive du poste). Le plein écran
//! est mesuré 3 s sans, puis 3 s avec une superposition visible. À lancer plusieurs fois et à lire en médiane : un écart
//! de moins de 3 points d'un cœur n'est pas interprétable sur un poste partagé (spike).
//!
//! Test `#[ignore]` : il exige un GPU et les fils construits, et il affiche le lecteur une cinquantaine de secondes (dont
//! deux fois 3 s en plein écran) sur l'écran de l'utilisateur. Il ne vérifie rien : il **imprime** un tableau
//! (`--nocapture`). Ce n'est pas une étape de `scripts/verify.ps1`.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};
use utsushi_app::app::{hwnd_of, rect_of};
use utsushi_app::engine::{Command, Engine, EngineConfig, VideoTarget};
use utsushi_app::factory;
use utsushi_app::osd::Overlay;
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::Timeouts;
use utsushi_render::{ColorSetting, PhysicalRect, VideoWindow};
use utsushi_ui::MainWindow;
use utsushi_ui::osd::OsdMessage;
use utsushi_ui::theme::{Theme, ThemeId};
use windows::Win32::Foundation::{FILETIME, HWND};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};

const PHASE: Duration = Duration::from_secs(5);
const FULLSCREEN_PHASE: Duration = Duration::from_secs(3);
/// 1080p60, 50 s : assez pour tout le banc sans reboucler.
const FILM: Spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 3000);

fn filetime(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// Temps noyau et utilisateur du processus, en dixièmes de microseconde.
fn cpu_time() -> u64 {
    let (mut created, mut exited, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY : processus courant, pointeurs locaux.
    let _ = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    filetime(kernel) + filetime(user)
}

/// Mémoire résidente et privée du processus, en Mo.
fn memory_mb() -> (f64, f64) {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY : processus courant ; la structure étendue commence par celle de base, `cb` donne sa taille.
    let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::from_mut(&mut counters).cast(), counters.cb) };
    let mb = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    (mb(counters.WorkingSetSize), mb(counters.PrivateUsage))
}

struct Bench {
    main: MainWindow,
    video: VideoWindow,
    engine: Engine,
    _events: mpsc::Receiver<utsushi_app::engine::Event>,
    overlay: Rc<RefCell<Option<Overlay>>>,
    theme: Theme,
}

impl Bench {
    /// La fenêtre fille couvre tout le client de la fenêtre du lecteur (rien d'autre n'est mesuré : pas de barre).
    fn fit_video(&self) {
        let size = self.main.window().size();
        let _ = self.video.place(PhysicalRect { x: 0, y: 0, width: size.width, height: size.height });
        self.engine.send(Command::Resize { width: size.width, height: size.height });
        if let Some(overlay) = self.overlay.borrow().as_ref() {
            overlay.place(rect_of(HWND(self.video.hwnd() as *mut _)), overlay.is_visible_wanted());
        }
    }

    fn video_rect(&self) -> (i32, i32, u32, u32) {
        rect_of(HWND(self.video.hwnd() as *mut _))
    }

    /// Laisse tourner la boucle `duration` ; `tick` est appelé toutes les 16 ms (le même minuteur dans chaque phase, pour
    /// que son propre coût soit dans le témoin). Rend le CPU en points d'un cœur et la mémoire en fin de phase.
    fn phase(&self, name: &str, duration: Duration, tick: impl FnMut(u32) + 'static) {
        let count = Rc::new(Cell::new(0u32));
        let tick = Rc::new(RefCell::new(tick));
        let timer = Timer::default();
        {
            let (count, tick) = (count.clone(), tick.clone());
            timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
                count.set(count.get() + 1);
                (tick.borrow_mut())(count.get());
            });
        }
        Timer::single_shot(duration, || {
            let _ = slint::quit_event_loop();
        });
        let (cpu0, t0) = (cpu_time(), Instant::now());
        slint::run_event_loop().expect("boucle d'événements");
        let (cpu1, elapsed) = (cpu_time(), t0.elapsed());
        timer.stop();
        let (resident, private) = memory_mb();
        let cpu = (cpu1 - cpu0) as f64 / 10_000_000.0 / elapsed.as_secs_f64() * 100.0;
        println!("{name:<44} CPU {cpu:5.1} % d'un coeur   résidente {resident:6.1} Mo   privée {private:6.1} Mo");
    }

    fn create_overlay(&self) {
        let overlay =
            Overlay::create(hwnd_of(self.main.window()).expect("fenêtre du lecteur"), self.video_rect(), &self.theme)
                .expect("superposition");
        overlay.set_message(OsdMessage::skip(5_000_000));
        overlay.place(self.video_rect(), false);
        *self.overlay.borrow_mut() = Some(overlay);
        self.phase("(attente de la fenêtre système)", Duration::from_millis(300), |_| {});
        self.overlay.borrow().as_ref().expect("superposition").settle();
    }

    fn with_overlay(&self, f: impl FnOnce(&Overlay)) {
        f(self.overlay.borrow().as_ref().expect("superposition"));
    }
}

#[test]
#[ignore = "mesure : exige un GPU et les fils construits, affiche le lecteur une cinquantaine de secondes (--nocapture)"]
fn measure_the_cost_of_the_overlay_while_a_1080p60_video_plays() {
    // La vidéo se génère d'abord : Media Foundation initialise COM en MTA, ce que winit (STA) refuserait ensuite sur ce fil.
    let film = commun::video(FILM);
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(factory::window_attributes)
        .select()
        .expect("moteur logiciel");
    let theme = Theme::builtin(ThemeId::Dark).unwrap();
    let main = MainWindow::new().expect("fenêtre du lecteur");
    main.window().set_size(slint::PhysicalSize::new(1416, 939));
    main.show().expect("affichage");
    Timer::single_shot(Duration::from_millis(400), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop().expect("boucle d'événements");
    let owner = hwnd_of(main.window()).expect("fenêtre système");
    let video = VideoWindow::create(owner.0 as isize).expect("fenêtre de la vidéo");
    // SAFETY : fenêtre fille créée à l'instant sur ce fil.
    let _ = unsafe { ShowWindow(HWND(video.hwnd() as *mut _), SW_SHOWNOACTIVATE) };
    let size = main.window().size();
    let (sink, events) = mpsc::channel();
    let engine = Engine::start(
        EngineConfig {
            decode_exe: commun::child_exe("utsushi-decode"),
            analyze_exe: commun::child_exe("utsushi-analyze-child"),
            audio_exe: commun::child_exe("utsushi-audio"),
            timeouts: Timeouts::default(),
            color: ColorSetting::Auto,
            window: Some(VideoTarget { hwnd: video.hwnd(), width: size.width, height: size.height }),
        },
        move |event| {
            let _ = sink.send(event);
        },
    )
    .expect("moteur");
    let bench = Bench { main, video, engine, _events: events, overlay: Rc::default(), theme };
    bench.fit_video();
    bench.engine.send(Command::Open { path: film, serial: 1, resume_secs: None, intro_secs: None });

    println!(
        "\n=== Coût de la superposition (1080p60 de synthèse, processus du lecteur, sans les fils de décodage) ==="
    );
    bench.phase("mise en route de la lecture", Duration::from_secs(3), |_| {});

    // Plein écran sans superposition (mémoire).
    bench.main.window().set_fullscreen(true);
    bench.phase("(plein écran, mise en place)", Duration::from_millis(800), |_| {});
    bench.fit_video();
    bench.phase("plein écran, aucune superposition", FULLSCREEN_PHASE, |_| {});
    bench.main.window().set_fullscreen(false);
    bench.phase("(retour en fenêtre)", Duration::from_millis(800), |_| {});
    bench.fit_video();

    bench.phase("fenêtre, aucune superposition (témoin)", PHASE, |_| {});
    bench.create_overlay();
    bench.phase("fenêtre, superposition créée puis cachée", PHASE, |_| {});

    bench.with_overlay(|overlay| {
        overlay.set_message(OsdMessage::skip(5_000_000));
        overlay.place(rect_of(HWND(bench.video.hwnd() as *mut _)), true);
    });
    bench.phase("fenêtre, visible et immobile", PHASE, |_| {});

    // Le texte alterne entre « +5 s » et « -5 s » : le retour est remplacé, jamais empilé.
    let flip = |every_ticks: u32| {
        let overlay = bench.overlay.clone();
        move |tick: u32| {
            if tick.is_multiple_of(every_ticks) {
                let seconds = if (tick / every_ticks).is_multiple_of(2) { 5_000_000 } else { -5_000_000 };
                if let Some(overlay) = overlay.borrow().as_ref() {
                    overlay.set_message(OsdMessage::skip(seconds));
                }
            }
        }
    };
    bench.phase("fenêtre, texte changé toutes les 500 ms", PHASE, flip(31));
    bench.phase("fenêtre, texte changé à chaque tour (16 ms)", PHASE, flip(1));

    bench.main.window().set_fullscreen(true);
    bench.phase("(plein écran, mise en place)", Duration::from_millis(800), |_| {});
    bench.fit_video();
    bench.with_overlay(|overlay| {
        overlay.set_message(OsdMessage::skip(5_000_000));
        overlay.place(rect_of(HWND(bench.video.hwnd() as *mut _)), true);
    });
    bench.phase("plein écran, superposition visible et immobile", FULLSCREEN_PHASE, |_| {});
    bench.main.window().set_fullscreen(false);
    bench.phase("(retour en fenêtre)", Duration::from_millis(800), |_| {});
    bench.fit_video();

    bench.overlay.borrow_mut().take();
    bench.phase("(superposition détruite)", Duration::from_millis(500), |_| {});
    bench.phase("fenêtre, de nouveau sans superposition (dérive)", PHASE, |_| {});
    bench.engine.send(Command::Close);
}
