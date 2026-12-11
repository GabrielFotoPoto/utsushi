//! Capture d'UNE fenetre par Windows.Graphics.Capture (jamais le bureau, jamais un ecran) : ce que DWM a compose pour
//! cette fenetre seule, alpha par pixel compris. Sert a savoir si DWM prend en compte la transparence de la
//! superposition, sans capturer ce qui est derriere. A lancer sur un fil a part (COM multi-thread).
#![allow(unsafe_code)]

use crate::win::Img;
use std::time::{Duration, Instant};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::core::Interface;

type R<T> = Result<T, String>;

fn e(what: &'static str) -> impl FnOnce(windows::core::Error) -> String {
    move |err| format!("{what} : {err}")
}

/// Une session de capture sur une fenetre, lue image par image.
pub struct Grabber {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    d3d: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
}

impl Grabber {
    pub fn new(hwnd: isize) -> R<Grabber> {
        // SAFETY : ressources COM locales a l'objet.
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            let (mut device, mut context): (Option<ID3D11Device>, Option<ID3D11DeviceContext>) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(e("D3D11CreateDevice"))?;
            let (device, context) = (device.ok_or("pas de peripherique")?, context.ok_or("pas de contexte")?);
            let dxgi: IDXGIDevice = device.cast().map_err(e("IDXGIDevice"))?;
            let d3d: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .map_err(e("CreateDirect3D11DeviceFromDXGIDevice"))?
                .cast()
                .map_err(e("IDirect3DDevice"))?;
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(e("fabrique d'interop"))?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(HWND(hwnd as *mut _)).map_err(e("CreateForWindow"))?;
            let pool_size = item.Size().map_err(e("taille"))?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, pool_size)
                .map_err(e("CreateFreeThreaded"))?;
            let session = pool.CreateCaptureSession(&item).map_err(e("CreateCaptureSession"))?;
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(false);
            session.StartCapture().map_err(e("StartCapture"))?;
            Ok(Grabber { device, context, d3d, pool, session, pool_size })
        }
    }

    /// Prochaine image disponible (pixels BGRA, alpha de DWM), ou `None` s'il n'y en a pas encore.
    pub fn next(&mut self) -> R<Option<Img>> {
        // SAFETY : copie GPU vers une texture de lecture locale, lue puis liberee.
        unsafe {
            let Ok(frame) = self.pool.TryGetNextFrame() else { return Ok(None) };
            let content = frame.ContentSize().map_err(e("ContentSize"))?;
            if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
                self.pool_size = content;
                self.pool.Recreate(&self.d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, content).map_err(e("Recreate"))?;
            }
            let surface = frame.Surface().map_err(e("Surface"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(e("IDirect3DDxgiInterfaceAccess"))?;
            let texture: ID3D11Texture2D = access.GetInterface().map_err(e("texture"))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            let mut staging = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut staging)).map_err(e("staging"))?;
            let staging = staging.ok_or("pas de texture de lecture")?;
            self.context.CopyResource(&staging, &texture);
            let mut mapped = Default::default();
            self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(e("Map"))?;
            let (w, h) = (content.Width.min(desc.Width as i32), content.Height.min(desc.Height as i32));
            let mut px = Vec::with_capacity((w * h) as usize);
            for y in 0..h {
                let row = core::slice::from_raw_parts((mapped.pData as *const u8).add(y as usize * mapped.RowPitch as usize) as *const u32, w as usize);
                px.extend_from_slice(row);
            }
            self.context.Unmap(&staging, 0);
            Ok(Some(Img { w, h, px }))
        }
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Une image de la fenetre (la premiere que DWM livre).
pub fn capture_window(hwnd: isize) -> R<Img> {
    let mut grabber = Grabber::new(hwnd)?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        if let Some(img) = grabber.next()? {
            return Ok(img);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err("aucune image recue en 3 s".to_owned())
}

/// Resultat d'une surveillance : DWM compose-t-il toujours le centre de la superposition en transparent ?
#[derive(Default, Debug)]
pub struct Watch {
    pub frames: u32,
    /// Images dont un des trois points de controle (zone du milieu, qui ne porte aucun texte) n'a pas alpha 0.
    pub non_transparent_frames: u32,
    /// Images dont un bord a un alpha non nul (bord noir ou blanc).
    pub edge_frames: u32,
    pub sizes: std::collections::BTreeSet<(i32, i32)>,
    pub first_bad: Option<String>,
}

/// Lit toutes les images que DWM compose pour la fenetre pendant `duration`.
pub fn watch_window(hwnd: isize, duration: Duration) -> R<Watch> {
    let mut grabber = Grabber::new(hwnd)?;
    let mut stats = Watch::default();
    let started = Instant::now();
    while started.elapsed() < duration {
        let Some(img) = grabber.next()? else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        stats.frames += 1;
        stats.sizes.insert((img.w, img.h));
        let middle = [(img.w / 2, img.h / 2), (img.w / 4, img.h / 2), (3 * img.w / 4, img.h / 2)];
        if middle.iter().any(|&(x, y)| img.alpha(x, y) != 0) {
            stats.non_transparent_frames += 1;
            if stats.first_bad.is_none() {
                stats.first_bad = Some(format!("image {} taille {}x{} centre={:08x}", stats.frames, img.w, img.h, img.at(img.w / 2, img.h / 2)));
            }
        }
        if [(0, img.h / 2), (img.w - 1, img.h / 2), (img.w / 2, 0)].iter().any(|&(x, y)| img.alpha(x, y) != 0) {
            stats.edge_frames += 1;
        }
    }
    Ok(stats)
}
