//! The pictures of a window: hands them to the compositor of Windows, one per refresh of the monitor.
use super::painter::{Painter, Processor};
use eframe::egui::{ClippedPrimitive, Color32, TexturesDelta};
use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, HWND};
use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_PRESENT_TEST, DXGI_RGBA,
    DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice1, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::{Interface, Result};

pub struct Screen {
    painter: Painter,
    factory: IDXGIFactory2,
    chain: IDXGISwapChain1,
    /// `None` while the size changes.
    target: Option<ID3D11RenderTargetView>,
    size: [u32; 2],
    around: Option<Color32>,
}

/// One picture.
pub struct Picture<'a> {
    /// In pixels.
    pub size: [u32; 2],
    pub pixels_per_point: f32,
    pub background: Color32,
    /// Shown for a moment where a growing window is not painted yet.
    pub around: Color32,
    pub primitives: &'a [ClippedPrimitive],
}

impl Screen {
    pub fn new(painter: Painter, window: HWND, size: [u32; 2]) -> Result<Self> {
        let about = DXGI_SWAP_CHAIN_DESC1 {
            Width: size[0].max(1),
            Height: size[1].max(1),
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            // Never stretched: until the next picture the old one stays where it is.
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        // SAFETY: the device is alive, the description valid for the call. A window that is gone only makes the calls fail.
        let (factory, chain) = unsafe {
            let device: IDXGIDevice1 = painter.device.cast()?;
            // Input is answered by the next picture, not by the one after two that wait already.
            device.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = device.GetAdapter()?.GetParent()?;
            let chain =
                factory.CreateSwapChainForHwnd(&painter.device, window, &about, None, None)?;
            // Alt+Enter belongs to the program.
            let hands_off = DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES;
            factory.MakeWindowAssociation(window, hands_off)?;
            (factory, chain)
        };
        Ok(Self {
            painter,
            factory,
            chain,
            target: None,
            size,
            around: None,
        })
    }

    pub fn is_drawn_by(&self, processor: Processor) -> bool {
        self.painter.processor == processor
    }

    /// Draws without the graphics card, although one may have appeared since.
    pub fn is_outdated(&self) -> bool {
        // SAFETY: no preconditions.
        self.is_drawn_by(Processor::Software) && !unsafe { self.factory.IsCurrent() }.as_bool()
    }

    /// Paints and shows a picture; waits if the previous one is not on the monitor yet. `false` = nothing of the window can be
    /// seen at the moment (locked, monitor off), and the picture is lost. After an error everything has to be created anew.
    pub fn show(&mut self, picture: &Picture, changes: &mut TexturesDelta) -> Result<bool> {
        if picture.size.contains(&0) {
            return Ok(true);
        }
        if self.size != picture.size {
            self.target = None;
            self.painter.release_target();
            let [width, height] = picture.size;
            // SAFETY: nothing refers to the buffers any more. Zero and "unknown" keep their number and format.
            unsafe {
                self.chain.ResizeBuffers(
                    0,
                    width,
                    height,
                    Default::default(),
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
            }
            self.size = picture.size;
        }
        if self.around != Some(picture.around) {
            let [r, g, b, a] = picture.around.to_normalized_gamma_f32();
            // SAFETY: the colour lives until the call returns.
            unsafe { self.chain.SetBackgroundColor(&DXGI_RGBA { r, g, b, a })? };
            self.around = Some(picture.around);
        }
        // A new size does not wait for the monitor: Windows holds the edge of the window back until it is answered.
        let interval = u32::from(self.target.is_some());
        let target = match &self.target {
            Some(target) => target,
            None => self.target.insert(self.new_target()?),
        };
        self.painter.paint(
            target,
            picture.size,
            picture.pixels_per_point,
            picture.background,
            picture.primitives,
            changes,
        )?;
        self.present(interval, DXGI_PRESENT(0))
    }

    /// Would a picture be seen now? Asked only after one was lost.
    pub fn can_be_seen(&self) -> Result<bool> {
        self.present(0, DXGI_PRESENT_TEST)
    }

    fn present(&self, interval: u32, flags: DXGI_PRESENT) -> Result<bool> {
        // SAFETY: no preconditions.
        let result = unsafe { self.chain.Present(interval, flags) };
        result.ok()?;
        Ok(result != DXGI_STATUS_OCCLUDED)
    }

    fn new_target(&self) -> Result<ID3D11RenderTargetView> {
        let mut view = None;
        // SAFETY: buffer 0 always exists and is a texture of this device; the pointer is valid for the call.
        unsafe {
            let buffer: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            self.painter
                .device
                .CreateRenderTargetView(&buffer, None, Some(&mut view))?;
        }
        view.ok_or_else(windows::core::Error::empty)
    }
}
