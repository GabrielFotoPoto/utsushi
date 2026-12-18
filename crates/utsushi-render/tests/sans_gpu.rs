//! Tests qui ne demandent aucun GPU matériel : ils tournent aussi sur le runner de la CI (WARP seulement).
//! Ils couvrent le refus d'un adaptateur logiciel (C12, « GPU sans partage NT ») et l'attente de fence avec
//! délai (C13), sur un vrai périphérique D3D12 logiciel.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use utsushi_render::d3d::wait_fence;
use utsushi_render::{AdapterChoice, RenderError, Renderer, RendererConfig};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, D3D12CreateDevice, ID3D12Device, ID3D12Fence};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory4,
};
use windows::core::Interface;

/// Un seul test à la fois sur WARP. Sur le runner de la CI, un périphérique WARP est retiré (`GetCompletedValue`
/// rend `u64::MAX`, raison `DXGI_ERROR_DEVICE_RESET`) quand un autre test du même processus ouvre et abandonne
/// WARP en parallèle : la fence « jamais signalée » se lisait alors comme terminée. Chaque test prend donc ce verrou
/// (un verrou empoisonné par un test en échec ne doit pas faire échouer les autres).
static WARP_SEUL: Mutex<()> = Mutex::new(());

fn seul_sur_warp() -> MutexGuard<'static, ()> {
    WARP_SEUL.lock().unwrap_or_else(|e| e.into_inner())
}

fn warp() -> IDXGIAdapter {
    // SAFETY : COM ; `EnumWarpAdapter` rend l'adaptateur logiciel de Windows, présent sur tout poste.
    unsafe { CreateDXGIFactory1::<IDXGIFactory4>().unwrap().EnumWarpAdapter().unwrap() }
}

fn luid_of(adapter: &IDXGIAdapter) -> u64 {
    // SAFETY : lecture de la description d'un adaptateur vivant.
    let d = unsafe { adapter.GetDesc().unwrap() };
    (u64::from(d.AdapterLuid.HighPart as u32) << 32) | u64::from(d.AdapterLuid.LowPart)
}

fn has_hardware_adapter() -> bool {
    // SAFETY : COM ; énumération de lecture seule.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        (0..)
            .map_while(|i| factory.EnumAdapters1(i).ok())
            .any(|a: IDXGIAdapter1| a.GetDesc1().is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0))
    }
}

#[test]
fn un_adaptateur_logiciel_est_refuse_avec_une_erreur_lisible() {
    let _seul = seul_sur_warp();
    let luid = luid_of(&warp());
    let config = RendererConfig { adapter: AdapterChoice::Luid(luid), ..Default::default() };
    let err = Renderer::new(config, None).err().expect("WARP doit être refusé");
    let RenderError::GpuSharingUnsupported(ref why) = err else { panic!("autre erreur : {err}") };
    // Le motif dit lequel c'est, sans valeur brute ; le message complet se lit seul.
    assert!(!why.is_empty());
    let text = err.to_string();
    assert!(text.starts_with("Ce GPU ne convient pas"), "{text}");
    assert!(!err.blames_child(), "ce n'est pas la faute du décodeur");
    println!("message : {text}");
}

#[test]
fn sans_gpu_materiel_le_choix_automatique_est_refuse_de_meme() {
    let _seul = seul_sur_warp();
    if has_hardware_adapter() {
        eprintln!("poste avec GPU matériel : cas couvert par le test précédent");
        return;
    }
    let err = Renderer::new(RendererConfig::default(), None).err().expect("aucun GPU matériel");
    assert!(matches!(err, RenderError::GpuSharingUnsupported(_)), "{err}");
}

fn software_device() -> ID3D12Device {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY : l'adaptateur WARP est vivant pendant l'appel ; `device` est local.
    unsafe { D3D12CreateDevice(&warp(), D3D_FEATURE_LEVEL_11_0, &mut device).unwrap() };
    device.expect("périphérique WARP")
}

/// Rend la fence avec son périphérique, qui doit rester vivant tout le test (une fence dont le périphérique est
/// libéré n'a plus de sens).
fn fence() -> (ID3D12Device, ID3D12Fence) {
    let device = software_device();
    // SAFETY : périphérique vivant ; fence locale.
    let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };
    (device, fence)
}

#[test]
fn une_fence_deja_signalee_ne_fait_pas_attendre() {
    let _seul = seul_sur_warp();
    let (_device, fence) = fence();
    // SAFETY : `Signal` côté CPU sur une fence à nous.
    unsafe { fence.Signal(5).unwrap() };
    let mut event = None;
    let started = Instant::now();
    for value in [1, 5] {
        wait_fence(&fence, value, Duration::from_secs(2), &mut event).unwrap();
    }
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[test]
fn une_fence_jamais_signalee_expire_apres_le_delai() {
    let _seul = seul_sur_warp();
    let (_device, fence) = fence();
    let mut event = None;
    // SAFETY : lecture d'une fence vivante. Précondition : sans elle, un `Ok` plus bas serait inexplicable.
    let done = unsafe { fence.GetCompletedValue() };
    assert_eq!(done, 0, "une fence neuve doit être à 0, pas « terminée » (périphérique libéré ?)");
    let started = Instant::now();
    let err = wait_fence(&fence, 1, Duration::from_millis(250), &mut event).unwrap_err();
    let waited = started.elapsed();
    assert!(matches!(err, RenderError::FenceTimeout { fence_val: 1, .. }), "{err}");
    assert!(err.blames_child());
    assert!(waited >= Duration::from_millis(200) && waited < Duration::from_secs(2), "{waited:?}");
    // Une valeur supérieure à celle atteinte n'est jamais « déjà signalée ».
    // SAFETY : `Signal` côté CPU sur une fence à nous.
    unsafe { fence.Signal(1).unwrap() };
    assert!(wait_fence(&fence, 2, Duration::from_millis(100), &mut event).is_err());
}

#[test]
fn une_fence_signalee_pendant_l_attente_la_termine() {
    let _seul = seul_sur_warp();
    let (_device, fence) = fence();
    let signaller = fence.clone();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY : `Signal` côté CPU sur une fence partagée entre fils (les fences D3D12 sont libres de fil).
        unsafe { signaller.Signal(3).unwrap() };
    });
    let mut event = None;
    let started = Instant::now();
    wait_fence(&fence, 3, Duration::from_secs(2), &mut event).expect("signalée avant le délai");
    assert!(started.elapsed() < Duration::from_secs(1));
    thread.join().unwrap();
    let _ = fence.cast::<ID3D12Fence>();
}
