//! Choix de l'adaptateur et création du périphérique wgpu (DX12 seulement). Un adaptateur logiciel (WARP, pilote
//! d'affichage de base, bureau à distance) est refusé : il ne partage pas ses textures avec le décodeur (C12,
//! D2 : pas de repli au lot 1).
#![allow(unsafe_code)]

use crate::d3d;
use crate::error::RenderError;
use std::sync::{Arc, Mutex};
use wgpu::hal::api::Dx12;
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Device5, ID3D12Resource};
use windows::core::Interface;

/// Quel adaptateur utiliser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdapterChoice {
    /// Le GPU matériel discret s'il existe, sinon le premier matériel.
    #[default]
    Auto,
    /// Un adaptateur précis (LUID, comme l'annonce le décodeur) : tests et réglage futur.
    Luid(u64),
}

/// Message du premier événement grave du périphérique (perte, erreur de validation non rattrapée).
#[derive(Clone, Default)]
pub struct Faults(Arc<Mutex<Faults_>>);

#[derive(Default)]
struct Faults_ {
    lost: Option<String>,
    error: Option<String>,
}

impl Faults {
    pub fn lost(&self) -> Option<String> {
        self.0.lock().ok().and_then(|f| f.lost.clone())
    }
    /// Prend (et efface) la première erreur non rattrapée.
    pub fn take_error(&self) -> Option<String> {
        self.0.lock().ok().and_then(|mut f| f.error.take())
    }
    fn set_lost(&self, why: String) {
        if let Ok(mut f) = self.0.lock() {
            f.lost.get_or_insert(why);
        }
    }
    fn set_error(&self, why: String) {
        if let Ok(mut f) = self.0.lock() {
            f.error.get_or_insert(why);
        }
    }
}

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub luid: u64,
    pub name: String,
    pub faults: Faults,
    pub p010_supported: bool,
}

/// LUID de l'adaptateur DXGI sous-jacent. Une description illisible est une erreur, jamais un LUID de repli : 0
/// serait pris pour un identifiant valide par une comparaison avec une annonce du fils.
pub fn luid_of(adapter: &wgpu::Adapter) -> Result<u64, RenderError> {
    // SAFETY : `as_hal` rend la référence DX12 de l'adaptateur, valide tant que `adapter` l'est ; lecture seule.
    let desc = unsafe {
        adapter
            .as_hal::<Dx12>()
            .ok_or_else(|| RenderError::Gpu("pas d'adaptateur DX12".into()))?
            .raw_adapter()
            .GetDesc()
            .map_err(|e| RenderError::Gpu(format!("description de l'adaptateur : {e}")))?
    };
    let luid = (u64::from(desc.AdapterLuid.HighPart as u32) << 32) | u64::from(desc.AdapterLuid.LowPart);
    if luid == 0 {
        return Err(RenderError::Gpu("l'adaptateur n'a pas d'identifiant".into()));
    }
    Ok(luid)
}

fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::task::Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

pub fn new_instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    })
}

/// Liste les adaptateurs DX12 matériels (nom, LUID) disponibles sur la machine.
pub fn hardware_adapters() -> Vec<(String, u64)> {
    let instance = new_instance();
    block_on(instance.enumerate_adapters(wgpu::Backends::DX12))
        .into_iter()
        .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
        .filter_map(|a| {
            let name = a.get_info().name;
            luid_of(&a).ok().map(|luid| (name, luid))
        })
        .collect()
}

impl Gpu {
    /// Ouvre le périphérique. `luid` de l'adaptateur retenu : à comparer à celui du décodeur (C12).
    pub fn open(instance: wgpu::Instance, choice: AdapterChoice) -> Result<Gpu, RenderError> {
        let mut adapters = block_on(instance.enumerate_adapters(wgpu::Backends::DX12));
        let hardware = |a: &wgpu::Adapter| a.get_info().device_type != wgpu::DeviceType::Cpu;
        let pick = match choice {
            AdapterChoice::Luid(luid) => adapters.iter().position(|a| luid_of(a).is_ok_and(|l| l == luid)),
            AdapterChoice::Auto => adapters
                .iter()
                .position(|a| a.get_info().device_type == wgpu::DeviceType::DiscreteGpu)
                .or_else(|| adapters.iter().position(hardware)),
        };
        let Some(pick) = pick else {
            let why = match choice {
                AdapterChoice::Auto => {
                    "aucun GPU matériel, seul un adaptateur logiciel est disponible (WARP, bureau à distance)"
                }
                AdapterChoice::Luid(_) => "adaptateur demandé introuvable",
            };
            return Err(RenderError::GpuSharingUnsupported(why.into()));
        };
        let adapter = adapters.swap_remove(pick);
        let info = adapter.get_info();
        if !hardware(&adapter) {
            return Err(RenderError::GpuSharingUnsupported(format!(
                "{} est un adaptateur logiciel, pas de partage de textures NV12 avec le décodeur",
                info.name
            )));
        }
        if !adapter.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
            return Err(RenderError::GpuSharingUnsupported(format!("{} n'expose pas le format NV12", info.name)));
        }
        let p010_features = adapter
            .features()
            .contains(wgpu::Features::TEXTURE_FORMAT_P010 | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
        let required_features = if p010_features {
            wgpu::Features::TEXTURE_FORMAT_NV12
                | wgpu::Features::TEXTURE_FORMAT_P010
                | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
        } else {
            wgpu::Features::TEXTURE_FORMAT_NV12
        };
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("utsushi-render"),
            required_features,
            ..Default::default()
        }))
        .map_err(|e| RenderError::Gpu(format!("périphérique : {e}")))?;

        let faults = Faults::default();
        let on_lost = faults.clone();
        device.set_device_lost_callback(move |reason, message| on_lost.set_lost(format!("{reason:?} : {message}")));
        let on_error = faults.clone();
        // Sans gestionnaire, wgpu panique sur une erreur de validation : un fils hostile ne doit pas y arriver.
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| on_error.set_error(e.to_string())));

        // SAFETY : `as_hal` donne le périphérique D3D12 réel de wgpu, valide tant que `device` l'est.
        let (sharing, p010_sharing) = unsafe {
            let hal = device.as_hal::<Dx12>().ok_or_else(|| RenderError::Gpu("pas de périphérique DX12".into()))?;
            let raw = hal.raw_device();
            (d3d::probe_nt_sharing(raw), p010_features && d3d::probe_p010_nt_sharing(raw).is_ok())
        };
        sharing.map_err(|why| RenderError::GpuSharingUnsupported(format!("{} : {why}", info.name)))?;

        let luid = luid_of(&adapter)?;
        Ok(Gpu { instance, adapter, device, queue, luid, name: info.name, faults, p010_supported: p010_sharing })
    }
}

impl Gpu {
    /// Donne le périphérique D3D12 réel de wgpu à `f` (ouverture des poignées partagées).
    pub fn with_raw_device<R>(&self, f: impl FnOnce(&ID3D12Device) -> R) -> Option<R> {
        // SAFETY : `as_hal` rend le périphérique D3D12 réel de wgpu, valide tant que `self.device` l'est et
        // pendant tout l'appel de `f`, qui n'en garde pas la référence.
        unsafe { self.device.as_hal::<Dx12>().map(|hal| f(hal.raw_device())) }
    }

    /// Cause de la perte du périphérique, s'il est perdu. D3D12 est interrogé aussi : wgpu ne l'annonce qu'à la
    /// soumission suivante, donc trop tard en pause ou quand le décodeur, privé du même GPU, échoue le premier.
    pub fn lost(&self) -> Option<String> {
        self.faults.lost().or_else(|| {
            // SAFETY : `raw` est vivant pendant l'appel ; lecture seule.
            let state = self.with_raw_device(|raw| unsafe { raw.GetDeviceRemovedReason() })?;
            state.err().map(|e| format!("périphérique retiré, code {:#010x}", e.code().0))
        })
    }

    pub(crate) fn remove_for_test(&self) {
        self.with_raw_device(|raw| {
            let device = raw.cast::<ID3D12Device5>().expect("ID3D12Device5");
            // SAFETY : `device` est vivant ; D3D12 prévoit cet appel pour simuler une perte dans ce processus.
            unsafe { device.RemoveDevice() }
        });
    }

    /// Confie à wgpu une ressource D3D12 NV12 ouverte par poignée. `desc` doit décrire cette ressource
    /// (c'est ce que `validate::check_texture` a vérifié juste avant).
    pub fn texture_from_shared(&self, resource: ID3D12Resource, desc: &wgpu::TextureDescriptor<'_>) -> wgpu::Texture {
        // SAFETY : `resource` est une texture D3D12 NV12 dont la description réelle a été comparée à `desc` ;
        // wgpu en devient propriétaire. Les états initiaux sont inconnus (UNINITIALIZED) : la texture n'est
        // qu'échantillonnée, après l'attente de la fence du décodeur.
        unsafe {
            let hal = wgpu::hal::dx12::Device::texture_from_raw(
                resource,
                desc.format,
                desc.dimension,
                desc.size,
                desc.mip_level_count,
                desc.sample_count,
            );
            self.device.create_texture_from_hal::<Dx12>(hal, desc, wgpu::wgt::TextureUses::UNINITIALIZED)
        }
    }
}
