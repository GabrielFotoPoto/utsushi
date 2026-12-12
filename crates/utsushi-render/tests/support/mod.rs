//! Producteur de synthèse : joue le fils de décodage dans le processus de test. Il crée un périphérique D3D11 sur
//! l'adaptateur demandé (LUID), un pool de textures NV12 partageables par poignée NT et une fence partagée, y
//! dessine une image de test connue (barres de couleur + numéro d'image) et signale la fence, exactement comme
//! `spikes/s2-gpu/src/decode.rs`. Utilisé par les tests et par l'exemple `fenetre_nue`.
//!
//! Le producteur peut aussi mentir (texture d'une autre taille ou d'un autre format que l'annonce), pour les
//! tests de la frontière (C16).
#![allow(dead_code, unsafe_code)]

pub mod pattern;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use utsushi_ipc::{ColorMatrix, PoolInit};
use utsushi_render::matrix::Matrix;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// Ce que le producteur annonce, et les mensonges qu'il peut y ajouter.
#[derive(Clone)]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    pub slots: usize,
    /// Matrice avec laquelle les images sont codées.
    pub encoded_with: Matrix,
    /// Matrice annoncée (`Unknown` : le principal applique son heuristique).
    pub announced: ColorMatrix,
    pub full_range: bool,
    /// Taille réelle des textures, si elle diffère de l'annonce.
    pub lie_size: Option<(u32, u32)>,
    /// Format réel des textures, s'il diffère du NV12 annoncé.
    pub lie_format: Option<DXGI_FORMAT>,
}

impl Default for Spec {
    fn default() -> Self {
        Spec {
            width: 640,
            height: 360,
            slots: 5,
            encoded_with: Matrix::Bt709,
            announced: ColorMatrix::Bt709,
            full_range: false,
            lie_size: None,
            lie_format: None,
        }
    }
}

pub struct Producer {
    context: ID3D11DeviceContext,
    context4: ID3D11DeviceContext4,
    textures: Vec<ID3D11Texture2D>,
    fence: ID3D11Fence,
    /// Poignées NT tenues ouvertes tant que le producteur vit (le principal les duplique).
    pub handles: Vec<OwnedHandle>,
    pub fence_handle: OwnedHandle,
    next_value: u64,
    background: Vec<u8>,
    spec: Spec,
    // Gardé pour que le périphérique vive aussi longtemps que ses ressources.
    _device: ID3D11Device5,
}

fn owned(handle: windows::Win32::Foundation::HANDLE) -> OwnedHandle {
    // SAFETY : la poignée vient d'être créée par `CreateSharedHandle` pour nous.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

impl Producer {
    pub fn new(luid: u64, spec: Spec) -> windows::core::Result<Producer> {
        // SAFETY : COM / D3D11 ; chaque pointeur vient d'un appel qui vient de réussir.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter1 =
                factory.EnumAdapterByLuid(LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 })?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device5 = device.ok_or_else(windows::core::Error::empty)?.cast()?;
            let context = context.ok_or_else(windows::core::Error::empty)?;

            let (tw, th) = spec.lie_size.unwrap_or((spec.width, spec.height));
            let desc = D3D11_TEXTURE2D_DESC {
                Width: tw,
                Height: th,
                MipLevels: 1,
                ArraySize: 1,
                Format: spec.lie_format.unwrap_or(DXGI_FORMAT_NV12),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
            };
            let (mut textures, mut handles) = (Vec::new(), Vec::new());
            for _ in 0..spec.slots {
                let mut texture = None;
                device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.ok_or_else(windows::core::Error::empty)?;
                let handle =
                    texture.cast::<IDXGIResource1>()?.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None)?;
                handles.push(owned(handle));
                textures.push(texture);
            }
            let mut fence: Option<ID3D11Fence> = None;
            device.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)?;
            let fence = fence.ok_or_else(windows::core::Error::empty)?;
            let fence_handle = owned(fence.CreateSharedHandle(None, 0x1000_0000 /* GENERIC_ALL */, None)?);
            let background = pattern::background(spec.width as usize, spec.height as usize, spec.encoded_with);
            Ok(Producer {
                context4: context.cast()?,
                context,
                textures,
                fence,
                handles,
                fence_handle,
                next_value: 0,
                background,
                spec,
                _device: device,
            })
        }
    }

    /// L'annonce que le fils enverrait (`PoolInit`).
    pub fn pool_init(&self, luid: u64) -> PoolInit {
        PoolInit {
            epoch: 1,
            luid,
            width: self.spec.width,
            height: self.spec.height,
            matrix: self.spec.announced,
            full_range: self.spec.full_range,
            pixel_format: utsushi_ipc::PixelFormat::Nv12,
            sar: None,
            rotation: utsushi_ipc::Rotation::Deg0,
            handles: self.handles.iter().map(|h| h.as_raw_handle() as usize as u64).collect(),
            fence: self.fence_handle.as_raw_handle() as usize as u64,
            decoder: "Producteur de synthese".into(),
        }
    }

    /// Dessine l'image `number` dans l'emplacement `slot` et prépare la valeur de fence ; ne signale pas.
    pub fn fill(&mut self, slot: usize, number: u32) -> u64 {
        let (w, h) = (self.spec.width as usize, self.spec.height as usize);
        let mut frame = self.background.clone();
        pattern::stamp(&mut frame, w, h, number);
        if self.spec.lie_size.is_none() && self.spec.lie_format.is_none() {
            // SAFETY : `frame` contient les deux plans NV12 jointifs (pas de ligne : `w` octets) et dure
            // plus longtemps que l'appel ; la texture est à nous.
            unsafe {
                self.context.UpdateSubresource(
                    &self.textures[slot],
                    0,
                    None,
                    frame.as_ptr().cast(),
                    self.spec.width,
                    self.spec.width * self.spec.height,
                );
            }
        }
        self.next_value += 1;
        self.next_value
    }

    /// Signale la fence à `value` après les copies déjà soumises, comme le décodeur.
    pub fn signal(&mut self, value: u64) {
        // SAFETY : `fence` est à nous ; `Signal` s'enfile après les commandes précédentes du contexte.
        unsafe {
            self.context4.Signal(&self.fence, value).expect("Signal");
            self.context.Flush();
        }
    }

    /// Image complète : dessin, signal. Renvoie la valeur de fence.
    pub fn produce(&mut self, slot: usize, number: u32) -> u64 {
        let value = self.fill(slot, number);
        self.signal(value);
        value
    }

    /// Valeur de fence que le producteur donnera à la prochaine image, sans l'avoir signalée : une fence
    /// « jamais signalée » pour les tests de délai.
    pub fn never_signalled_value(&mut self) -> u64 {
        self.next_value += 1;
        self.next_value
    }
}

/// Fenêtre de premier niveau jamais affichée : parent des fenêtres filles des tests (aucun focus, aucun
/// clignotement sur le bureau de l'utilisateur).
pub struct HiddenWindow(windows::Win32::Foundation::HWND);

pub fn hidden_top_level_window() -> HiddenWindow {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
    use windows::core::w;
    // SAFETY : classe système `STATIC`, fenêtre jamais montrée, détruite par `Drop` sur ce même fil.
    let hwnd = unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_POPUP, 0, 0, 1280, 720, None, None, None, None)
    }
    .expect("fenêtre cachée");
    HiddenWindow(hwnd)
}

impl HiddenWindow {
    pub fn hwnd(&self) -> isize {
        self.0.0 as isize
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY : fenêtre à nous, créée sur ce fil.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}
