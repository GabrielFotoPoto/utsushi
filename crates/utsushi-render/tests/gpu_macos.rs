//! Rendu Metal avec de vraies surfaces, fabriquées ici à la place du fils de décodage (sous-lot M.6 de
//! `docs/LOT-MACOS.md` : CM12, CM14). Sans fenêtre : la présentation est essayée par l'exemple `fenetre_nue`.
//!
//! Ces tests exigent un GPU : ils sont ignorés par défaut, `scripts/verify.sh` les lance.

#![cfg(target_os = "macos")]

mod support {
    pub mod macos;
    pub mod pattern;
}

use support::macos::{fill, image, pool};
use support::pattern::{bars_ok, mids_ok, read_number};
use utsushi_ipc::{ColorMatrix, PixelFormat, PoolInit};
use utsushi_render::{
    Capture, ColorSetting, Matrix, MatrixSource, Presented, Release, RenderError, Renderer, RendererConfig,
};

fn renderer(pool: &PoolInit) -> Renderer {
    let mut renderer = Renderer::new(RendererConfig::default(), None).expect("GPU");
    renderer.import_pool(pool).expect("pool");
    renderer
}

fn pixels(capture: &Capture) -> impl Fn(usize, usize) -> [u8; 3] + '_ {
    |x, y| capture.rgb(x as u32, y as u32)
}

fn assert_shows(capture: &Capture, number: u32) {
    let (width, height) = (capture.width as usize, capture.height as usize);
    assert_eq!(read_number(width, height, pixels(capture)), number);
    assert!(bars_ok(width, height, pixels(capture)), "barres de l'image {number}");
    assert!(mids_ok(width, height, pixels(capture)), "couleurs de l'image {number}");
}

/// CM12, en 8 et 10 bits et pour les deux matrices annoncées.
#[test]
#[ignore = "GPU exigé"]
fn les_couleurs_sont_justes_pour_chaque_format_et_chaque_matrice() {
    for format in [PixelFormat::Nv12, PixelFormat::P010] {
        for (announced, matrix) in [(ColorMatrix::Bt601, Matrix::Bt601), (ColorMatrix::Bt709, Matrix::Bt709)] {
            let pool = PoolInit { matrix: announced, ..pool(640, 360, format) };
            let mut renderer = renderer(&pool);
            for number in [1, 0xA5C3] {
                renderer.show(0, number.into(), &image(&pool, matrix, number)).expect("affichage");
                assert_shows(&renderer.capture().expect("relecture"), number);
            }
        }
    }
}

/// Le rendu lit la surface elle-même : une image réécrite sur place change à l'écran sans nouvel envoi.
#[test]
#[ignore = "GPU exigé"]
fn l_image_est_lue_sur_place_sans_copie() {
    let pool = pool(640, 360, PixelFormat::Nv12);
    let mut renderer = renderer(&pool);
    let image = image(&pool, Matrix::Bt709, 1);
    renderer.show(0, 1, &image).expect("affichage");
    fill(&image, Matrix::Bt709, 2);
    renderer.redraw().expect("redessin");
    assert_shows(&renderer.capture().expect("relecture"), 2);
}

#[test]
#[ignore = "GPU exigé"]
fn la_preference_change_la_matrice_a_chaud() {
    let pool = PoolInit { matrix: ColorMatrix::Unknown, ..pool(640, 360, PixelFormat::Nv12) };
    let mut renderer = Renderer::new(RendererConfig::default(), None).expect("GPU");
    assert!(renderer.set_color_setting(ColorSetting::Auto).expect("sans vidéo").is_none());
    let report = renderer.import_pool(&pool).expect("pool");
    assert_eq!((report.matrix.matrix, report.matrix.source), (Matrix::Bt601, MatrixSource::Heuristic));
    renderer.show(0, 1, &image(&pool, Matrix::Bt709, 1)).expect("affichage");
    let (width, height) = (640, 360);
    assert!(!mids_ok(width, height, pixels(&renderer.capture().unwrap())), "la mauvaise matrice doit se voir");
    let applied = renderer.set_color_setting(ColorSetting::Bt709).expect("réglage").expect("matrice");
    assert_eq!((applied.matrix, applied.source), (Matrix::Bt709, MatrixSource::Preference));
    assert_shows(&renderer.capture().unwrap(), 1);
}

/// CM14 : jamais avant d'être remplacée, une seule fois ensuite.
#[test]
#[ignore = "GPU exigé"]
fn une_image_n_est_rendue_qu_une_fois_remplacee() {
    let pool = pool(640, 360, PixelFormat::Nv12);
    let mut renderer = renderer(&pool);
    renderer.show(0, 1, &image(&pool, Matrix::Bt709, 1)).expect("affichage");
    for _ in 0..10 {
        renderer.redraw().expect("pause");
        renderer.resize(300, 200).expect("redimensionnement");
        assert_eq!(renderer.take_releasable().expect("libérations"), []);
    }
    assert_shows(&renderer.capture().unwrap(), 1);
    renderer.show(1, 2, &image(&pool, Matrix::Bt709, 2)).expect("affichage");
    assert_eq!(renderer.take_releasable().expect("libérations"), [Release { slot: 0, fence_val: 1 }]);
    assert_eq!(renderer.take_releasable().expect("libérations"), []);
}

/// Après un saut, le fils peut tout réécrire : plus aucune image tenue, plus aucune libération.
#[test]
#[ignore = "GPU exigé"]
fn un_saut_oublie_les_images_tenues() {
    let pool = pool(640, 360, PixelFormat::Nv12);
    let mut renderer = renderer(&pool);
    for number in 1..=2 {
        renderer.show(number, number.into(), &image(&pool, Matrix::Bt709, number)).expect("affichage");
    }
    renderer.quiesce_for_seek().expect("saut");
    assert_eq!(renderer.take_releasable().expect("libérations"), []);
    assert!(matches!(renderer.capture(), Err(RenderError::NothingToShow)));
    renderer.show(1, 3, &image(&pool, Matrix::Bt709, 3)).expect("affichage");
    assert_shows(&renderer.capture().unwrap(), 3);
}

/// L'image d'un fils remplacé reste à l'écran, même après un saut, et n'est jamais rendue au fils suivant.
#[test]
#[ignore = "GPU exigé"]
fn la_derniere_image_survit_au_remplacement_du_fils() {
    let pool = pool(640, 360, PixelFormat::Nv12);
    let mut renderer = renderer(&pool);
    renderer.show(3, 7, &image(&pool, Matrix::Bt709, 7)).expect("affichage");
    renderer.prepare_recycle().expect("remplacement");
    assert!(matches!(renderer.show(0, 1, &image(&pool, Matrix::Bt709, 1)), Err(RenderError::SlotOutOfPool { .. })));
    // Elle suit encore la préférence de couleur.
    let applied = renderer.set_color_setting(ColorSetting::Bt601).expect("réglage").expect("matrice");
    assert_eq!((applied.matrix, applied.source), (Matrix::Bt601, MatrixSource::Preference));
    assert!(!mids_ok(640, 360, pixels(&renderer.capture().unwrap())), "la mauvaise matrice doit se voir");
    renderer.set_color_setting(ColorSetting::Auto).expect("réglage");
    renderer.import_pool(&pool).expect("pool du nouveau fils");
    renderer.quiesce_for_seek().expect("saut");
    assert_shows(&renderer.capture().unwrap(), 7);

    renderer.show(3, 1, &image(&pool, Matrix::Bt709, 1)).expect("affichage");
    assert_eq!(renderer.take_releasable().expect("libérations"), []);
    assert_shows(&renderer.capture().unwrap(), 1);
    renderer.release_pool().expect("fin");
    assert!(matches!(renderer.capture(), Err(RenderError::NothingToShow)));
}

/// CM13 : une annonce fausse est refusée, la faute est imputée au fils, et le rendu reste utilisable.
#[test]
#[ignore = "GPU exigé"]
fn une_annonce_fausse_est_refusee_et_le_rendu_reste_utilisable() {
    let expected = pool(640, 360, PixelFormat::Nv12);
    let other = pool(320, 180, PixelFormat::Nv12);
    let deep = pool(640, 360, PixelFormat::P010);
    let full = PoolInit { full_range: true, ..expected.clone() };
    let mut renderer = renderer(&expected);
    let refusals = [
        renderer.show(expected.handles.len() as u32, 1, &image(&expected, Matrix::Bt709, 1)).unwrap_err(),
        renderer.show(0, 1, &image(&other, Matrix::Bt709, 1)).unwrap_err(),
        renderer.show(0, 1, &image(&deep, Matrix::Bt709, 1)).unwrap_err(),
        renderer.show(0, 1, &image(&full, Matrix::Bt709, 1)).unwrap_err(),
        renderer.import_pool(&expected).unwrap_err(),
    ];
    assert!(matches!(
        refusals,
        [
            RenderError::SlotOutOfPool { .. },
            RenderError::TextureMismatch { field: "dimensions", .. },
            RenderError::TextureMismatch { field: "format", .. },
            RenderError::TextureMismatch { field: "format", .. },
            RenderError::PoolAlreadyImported
        ]
    ));
    assert!(refusals.iter().all(RenderError::blames_child));
    renderer.release_pool().expect("fin");
    let invalid = PoolInit { width: 0, ..expected.clone() };
    assert!(matches!(renderer.import_pool(&invalid), Err(RenderError::InvalidAnnouncement(_))));

    renderer.import_pool(&expected).expect("pool");
    assert_eq!(renderer.show(0, 2, &image(&expected, Matrix::Bt709, 2)).expect("affichage"), Presented::Yes);
    assert_shows(&renderer.capture().unwrap(), 2);
}

#[test]
#[ignore = "GPU exigé"]
fn un_peripherique_perdu_donne_une_erreur_lisible() {
    let pool = pool(640, 360, PixelFormat::Nv12);
    let mut renderer = renderer(&pool);
    renderer.destroy_device_for_test();
    let error = (0..100).find_map(|_| renderer.take_releasable().err()).expect("perte signalée");
    assert!(matches!(error, RenderError::DeviceLost(_)), "{error:?}");
    assert!(!error.blames_child());
}
