//! Frontière Direct3D 12 : duplication des poignées du fils, ouverture des ressources partagées, lecture de
//! leur description réelle, attente de fence avec délai, sonde du partage NT. **Tout le code `unsafe` du
//! rendu qui touche à D3D12 est ici** ; chaque bloc dit pourquoi il est sûr.
#![allow(unsafe_code)]

use crate::error::{RenderError, SharedObject};
use crate::validate::ResourceDesc;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;
use utsushi_process::{Child, access};
use windows::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, WaitForSingleObject};
use windows::core::{Interface, PCWSTR};

/// `GENERIC_ALL` : droits demandés pour la poignée de la sonde (elle n'est jamais transmise).
const GENERIC_ALL: u32 = 0x1000_0000;

/// Plus grande valeur de poignée acceptée (même borne que `utsushi-ipc` et `utsushi-process`).
const MAX_HANDLE: u64 = 0xFFFF_FFFE;

/// Processus qui possède les poignées annoncées.
#[derive(Clone, Copy)]
pub enum SourceProcess<'a> {
    /// Le processus courant : tests et exemple, où le producteur de synthèse tourne dans le même processus.
    Current,
    /// Le fils de décodage : la duplication passe par `Child::import_handle` (poignée du processus lancé, accès
    /// explicite, jamais celui de la source).
    Child(&'a Child),
}

/// Copie dans notre processus une poignée du fils, avec **exactement** l'accès `access` : la valeur vient du fils
/// (compromettable) et ne décide pas des droits obtenus (jamais `DUPLICATE_SAME_ACCESS`). La valeur est celle de
/// la table du fils, étendue par zéro depuis 32 bits par le contrat (`docs/IPC.md`) : nulle, hors bornes ou ne
/// désignant rien, elle est refusée.
pub fn duplicate_handle(source: SourceProcess<'_>, raw: u64, access: u32) -> io::Result<OwnedHandle> {
    match source {
        SourceProcess::Child(child) => child.import_handle(raw, access),
        SourceProcess::Current => {
            if raw == 0 || raw > MAX_HANDLE {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let mut out = HANDLE::default();
            // SAFETY : `GetCurrentProcess` renvoie un pseudo-handle toujours valide ; `raw` désigne une poignée de
            // ce processus ou rien (Windows refuse alors, sans effet) ; `out` est local et confié aussitôt à un
            // `OwnedHandle`, seul propriétaire de la copie.
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    HANDLE(raw as usize as *mut _),
                    GetCurrentProcess(),
                    &mut out,
                    access,
                    false,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
                .map_err(io::Error::from)?;
                Ok(OwnedHandle::from_raw_handle(out.0))
            }
        }
    }
}

/// Ouvre une poignée NT comme ressource ou fence D3D12 partagée.
pub fn open_shared<T: Interface>(device: &ID3D12Device, handle: &OwnedHandle) -> windows::core::Result<T> {
    let mut out: Option<T> = None;
    // SAFETY : `handle` est ouverte pendant l'appel ; `OpenSharedHandle` ne prend aucune possession de la
    // poignée et renvoie une erreur si elle ne désigne pas un objet du type demandé.
    unsafe { device.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut out)? };
    out.ok_or_else(windows::core::Error::empty)
}

/// Duplique puis ouvre une fence partagée.
pub fn import_fence(device: &ID3D12Device, source: SourceProcess<'_>, raw: u64) -> Result<ID3D12Fence, RenderError> {
    let reject = |detail: String| RenderError::HandleRejected { object: SharedObject::Fence, detail };
    let handle =
        duplicate_handle(source, raw, access::SHARED_FENCE_READ).map_err(|e| reject(format!("duplication : {e}")))?;
    open_shared::<ID3D12Fence>(device, &handle).map_err(|e| reject(format!("ouverture : {e}")))
}

/// Duplique puis ouvre une texture partagée ; renvoie aussi sa description réelle, lue ici (C16).
pub fn import_texture(
    device: &ID3D12Device,
    source: SourceProcess<'_>,
    slot: usize,
    raw: u64,
) -> Result<(ID3D12Resource, ResourceDesc), RenderError> {
    let reject = |detail: String| RenderError::HandleRejected { object: SharedObject::Texture(slot), detail };
    let handle =
        duplicate_handle(source, raw, access::SHARED_TEXTURE_READ).map_err(|e| reject(format!("duplication : {e}")))?;
    let resource = open_shared::<ID3D12Resource>(device, &handle).map_err(|e| reject(format!("ouverture : {e}")))?;
    let desc = read_desc(device, &resource);
    Ok((resource, desc))
}

/// Description réelle d'une ressource, telle que le pilote la connaît (pas telle que le fils l'annonce).
pub fn read_desc(device: &ID3D12Device, resource: &ID3D12Resource) -> ResourceDesc {
    // SAFETY : `GetDesc` ne fait que lire la description ; `CheckFeatureSupport` écrit dans `info`, dont la
    // taille déclarée est celle de la structure.
    unsafe {
        let d = resource.GetDesc();
        let mut info = D3D12_FEATURE_DATA_FORMAT_INFO { Format: d.Format, PlaneCount: 0 };
        let known = device
            .CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_INFO,
                std::ptr::from_mut(&mut info).cast(),
                size_of::<D3D12_FEATURE_DATA_FORMAT_INFO>() as u32,
            )
            .is_ok();
        ResourceDesc {
            is_texture_2d: d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            dxgi_format: d.Format.0 as u32,
            width: d.Width,
            height: d.Height,
            array_size: d.DepthOrArraySize,
            mip_levels: d.MipLevels,
            sample_count: d.SampleDesc.Count,
            // Format inconnu du pilote : aucun plan, donc zéro sous-ressource et refus à la comparaison.
            plane_count: if known { u32::from(info.PlaneCount) } else { 0 },
        }
    }
}

/// Événement Windows réutilisé pour les attentes de fence lentes.
pub struct Event(OwnedHandle);

impl Event {
    fn new() -> windows::core::Result<Event> {
        // SAFETY : événement anonyme à réinitialisation automatique ; la poignée devient la nôtre.
        unsafe {
            let h = CreateEventW(None, false, false, PCWSTR::null())?;
            Ok(Event(OwnedHandle::from_raw_handle(h.0)))
        }
    }
}

/// Délai en millisecondes pour `WaitForSingleObject`, jamais `INFINITE` (`u32::MAX`) : une durée démesurée est
/// ramenée à `u32::MAX - 1` (environ 49 jours) au lieu de bloquer sans fin.
fn wait_millis(timeout: Duration) -> u32 {
    u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX).min(u32::MAX - 1)
}

/// Retire l'événement d'une attente qui n'a pas abouti, sans fermer sa poignée. `SetEventOnCompletion` reste armée :
/// si la fence atteignait `value` plus tard, elle signalerait cet événement et fausserait l'attente suivante, et
/// D3D12 pourrait le signaler après une fermeture. **Chaque attente avortée fuit donc une poignée** : l'appelant
/// arrête la session (le fils est tué sur `FenceTimeout`), sans quoi la fuite s'accumulerait.
fn abandon_event(event: &mut Option<Event>) {
    if let Some(stale) = event.take() {
        std::mem::forget(stale);
    }
}

/// Dernière valeur atteinte par `fence`, sans attendre (`u64::MAX` : périphérique retiré).
pub fn completed_value(fence: &ID3D12Fence) -> u64 {
    // SAFETY : `fence` est vivante ; lecture seule, sans effet de bord.
    unsafe { fence.GetCompletedValue() }
}

/// Attend que `fence` atteigne `value`, au plus `timeout` (C13). `GetCompletedValue` renvoie `u64::MAX` si
/// le périphérique a été retiré : l'échec se manifeste alors à l'image suivante (perte du périphérique).
pub fn wait_fence(
    fence: &ID3D12Fence,
    value: u64,
    timeout: Duration,
    event: &mut Option<Event>,
) -> Result<(), RenderError> {
    // SAFETY : `fence` est vivante ; la poignée d'événement reste ouverte pendant `WaitForSingleObject`.
    unsafe {
        if fence.GetCompletedValue() >= value {
            return Ok(());
        }
        if event.is_none() {
            *event = Some(Event::new().map_err(|e| RenderError::Gpu(format!("événement : {e}")))?);
        }
        let handle = HANDLE(event.as_ref().map_or(std::ptr::null_mut(), |e| e.0.as_raw_handle()));
        fence.SetEventOnCompletion(value, handle).map_err(|e| RenderError::Gpu(format!("fence : {e}")))?;
        match WaitForSingleObject(handle, wait_millis(timeout)) {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => {
                abandon_event(event);
                Err(RenderError::FenceTimeout { fence_val: value, waited: timeout })
            }
            other => {
                // `WAIT_FAILED` : `SetEventOnCompletion` est restée armée, comme après un délai dépassé.
                abandon_event(event);
                Err(RenderError::Gpu(format!("attente de fence : code {}", other.0)))
            }
        }
    }
}

/// Vérifie que ce périphérique sait créer et exporter par poignée NT une texture NV12 et une fence : ce que le
/// décodeur fait de son côté. Échec = « le GPU ne convient pas » (C12, pas de repli au lot 1).
pub fn probe_nt_sharing(device: &ID3D12Device) -> Result<(), String> {
    probe_format_nt_sharing(device, DXGI_FORMAT_NV12, "NV12")
}

/// Vérifie que ce périphérique sait créer et exporter par poignée NT une texture P010 (lot A, HEVC Main 10).
pub fn probe_p010_nt_sharing(device: &ID3D12Device) -> Result<(), String> {
    probe_format_nt_sharing(device, DXGI_FORMAT_P010, "P010")
}

fn probe_format_nt_sharing(device: &ID3D12Device, format: DXGI_FORMAT, label: &str) -> Result<(), String> {
    // SAFETY : ressources locales créées puis détruites ici ; les poignées exportées sont fermées au retour
    // (`OwnedHandle`) et ne sont jamais transmises.
    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        let mut texture: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut texture,
            )
            .map_err(|e| format!("texture {label} partageable : {e}"))?;
        let texture = texture.ok_or_else(|| format!("texture {label} partageable : aucune ressource"))?;
        let handle = device
            .CreateSharedHandle(&texture, None, GENERIC_ALL, PCWSTR::null())
            .map_err(|e| format!("poignée de texture : {e}"))?;
        drop(OwnedHandle::from_raw_handle(handle.0));
        let fence: ID3D12Fence =
            device.CreateFence(0, D3D12_FENCE_FLAG_SHARED).map_err(|e| format!("fence partageable : {e}"))?;
        let handle = device
            .CreateSharedHandle(&fence, None, GENERIC_ALL, PCWSTR::null())
            .map_err(|e| format!("poignée de fence : {e}"))?;
        drop(OwnedHandle::from_raw_handle(handle.0));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory4};

    #[test]
    fn le_delai_n_est_jamais_infini() {
        assert_eq!(wait_millis(Duration::from_secs(2)), 2000);
        assert_eq!(wait_millis(Duration::ZERO), 0);
        // INFINITE vaut u32::MAX : aucune durée, même démesurée, ne doit y mener.
        for huge in [
            Duration::from_millis(u64::from(u32::MAX)),
            Duration::from_millis(u64::from(u32::MAX) + 1),
            Duration::from_secs(u64::MAX),
            Duration::MAX,
        ] {
            let ms = wait_millis(huge);
            assert_ne!(ms, u32::MAX, "{huge:?}");
            assert_eq!(ms, u32::MAX - 1, "{huge:?}");
        }
    }

    /// La valeur vient du fils : la duplication donne exactement l'accès demandé, jamais celui de la source
    /// (`DUPLICATE_SAME_ACCESS`). Un événement à tous les droits, dupliqué en `SYNCHRONIZE` seul : on peut l'attendre,
    /// on ne peut plus le signaler.
    #[test]
    fn la_duplication_donne_exactement_l_acces_demande() {
        use windows::Win32::System::Threading::SetEvent;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let full = Event::new().unwrap();
        let dup =
            duplicate_handle(SourceProcess::Current, full.0.as_raw_handle() as usize as u64, SYNCHRONIZE).unwrap();
        let h = HANDLE(dup.as_raw_handle());
        // SAFETY : poignées locales valides pendant les appels.
        unsafe {
            assert_eq!(WaitForSingleObject(h, 0), WAIT_TIMEOUT, "attente permise (SYNCHRONIZE)");
            assert!(SetEvent(h).is_err(), "signal refusé : l'accès de la source n'a pas été repris");
        }
        assert!(duplicate_handle(SourceProcess::Current, 0, SYNCHRONIZE).is_err(), "valeur nulle refusée");
        assert!(duplicate_handle(SourceProcess::Current, 0x1_0000_0000, SYNCHRONIZE).is_err(), "hors des bornes");
    }

    #[test]
    fn abandonner_l_evenement_le_retire_sans_fermer_sa_poignee() {
        let mut event = Some(Event::new().unwrap());
        abandon_event(&mut event);
        assert!(event.is_none());
        abandon_event(&mut event);
        assert!(event.is_none());
    }

    /// Une attente en échec (`WAIT_FAILED`) laisse l'événement armé comme un délai dépassé : il doit être
    /// abandonné aussi. Échec provoqué par une poignée sans le droit SYNCHRONIZE.
    #[test]
    fn une_attente_en_echec_abandonne_aussi_l_evenement() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY : adaptateur WARP vivant pendant l'appel ; fence et poignées locales.
        let (fence, event) = unsafe {
            let adapter = CreateDXGIFactory1::<IDXGIFactory4>()
                .unwrap()
                .EnumWarpAdapter::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()
                .unwrap();
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let fence: ID3D12Fence = device.unwrap().CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let full = Event::new().unwrap();
            let mut limited = HANDLE::default();
            // EVENT_MODIFY_STATE seul : `SetEventOnCompletion` l'accepte, `WaitForSingleObject` non.
            DuplicateHandle(
                GetCurrentProcess(),
                HANDLE(full.0.as_raw_handle()),
                GetCurrentProcess(),
                &mut limited,
                0x0002,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
            .unwrap();
            (fence, Event(OwnedHandle::from_raw_handle(limited.0)))
        };
        let mut event = Some(event);
        let err = wait_fence(&fence, 1, Duration::from_millis(100), &mut event).unwrap_err();
        assert!(matches!(err, RenderError::Gpu(_)), "{err}");
        assert!(event.is_none(), "l'événement armé doit être retiré après une attente en échec");
    }
}
