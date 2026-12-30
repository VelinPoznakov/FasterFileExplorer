//! Draws the output of egui with Direct3D 11, pixel by pixel like the OpenGL painter of egui.
use eframe::egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Primitive, Vertex};
use eframe::egui::{
    Color32, Rect, TextureFilter, TextureId, TextureOptions, TextureWrapMode, TexturesDelta,
};
use std::collections::HashMap;
use std::mem::{offset_of, size_of, size_of_val};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Error, HRESULT, PCSTR, Result, s, w};

/// Edge of the largest texture that every device accepted here can hold.
pub const MAX_TEXTURE_SIDE: usize = 8192;

const VERTEX_SHADER: &[u8] = include_bytes!("vertex.dxbc");
const PIXEL_SHADER: &[u8] = include_bytes!("pixel.dxbc");

/// What does the drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Processor {
    Graphics,
    /// The main processor (WARP, a part of Windows).
    Software,
}

/// Contents of the constant buffer; its size has to be a multiple of 16.
#[repr(C)]
struct Screen {
    size_in_points: [f32; 2],
    height_in_pixels: f32,
    unused: f32,
}

struct Texture {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    size: [usize; 2],
    options: TextureOptions,
}

/// A buffer that is filled anew for every picture and grows when needed.
struct Stream {
    buffer: ID3D11Buffer,
    capacity: usize,
    bind: D3D11_BIND_FLAG,
}

pub struct Painter {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    pub processor: Processor,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    blend: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    screen: ID3D11Buffer,
    vertices: Stream,
    indices: Stream,
    samplers: HashMap<TextureOptions, ID3D11SamplerState>,
    textures: HashMap<TextureId, Texture>,
}

/// What a successful call has written.
fn made<T>(value: Option<T>) -> Result<T> {
    value.ok_or_else(Error::empty)
}

fn open_device(kind: D3D_DRIVER_TYPE) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    type Create = unsafe extern "system" fn(
        *mut core::ffi::c_void,
        D3D_DRIVER_TYPE,
        HMODULE,
        D3D11_CREATE_DEVICE_FLAG,
        *const D3D_FEATURE_LEVEL,
        u32,
        u32,
        *mut Option<ID3D11Device>,
        *mut D3D_FEATURE_LEVEL,
        *mut Option<ID3D11DeviceContext>,
    ) -> HRESULT;
    let levels = [
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let (mut device, mut context) = (None, None);
    // Not linked to the program: its helper processes never draw, and this library brings several others along.
    // SAFETY: the library comes from the system folder and is never unloaded; the function has the signature given above
    // (d3d11.h); all pointers are valid for the call, and it writes either null or an interface with a reference for us.
    unsafe {
        let library = LoadLibraryExW(w!("d3d11.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let create =
            GetProcAddress(library, s!("D3D11CreateDevice")).ok_or_else(Error::from_thread)?;
        let create = std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create);
        create(
            std::ptr::null_mut(),
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            levels.as_ptr(),
            levels.len() as u32,
            D3D11_SDK_VERSION,
            &raw mut device,
            std::ptr::null_mut(),
            &raw mut context,
        )
        .ok()?;
    }
    Ok((made(device)?, made(context)?))
}

impl Stream {
    fn new(device: &ID3D11Device, bind: D3D11_BIND_FLAG, capacity: usize) -> Result<Self> {
        let about = D3D11_BUFFER_DESC {
            ByteWidth: u32::try_from(capacity).map_err(|_| Error::empty())?,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut buffer = None;
        // SAFETY: both pointers are valid for the call.
        unsafe { device.CreateBuffer(&about, None, Some(&mut buffer))? };
        Ok(Self {
            buffer: made(buffer)?,
            capacity,
            bind,
        })
    }

    /// Replaces the contents by these parts, one after the other.
    fn fill<'a, T: Copy + 'a>(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        parts: impl Iterator<Item = &'a [T]> + Clone,
    ) -> Result<()> {
        let needed: usize = parts.clone().map(size_of_val).sum();
        if needed > self.capacity {
            *self = Self::new(device, self.bind, needed.next_power_of_two())?;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the buffer is dynamic and can be written; the memory is ours until `Unmap`, at least `capacity` bytes long
        // and not read. The parts together are not longer, and they cannot overlap with it.
        unsafe {
            context.Map(
                &self.buffer,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped),
            )?;
            let mut to = mapped.pData.cast::<u8>();
            for part in parts {
                std::ptr::copy_nonoverlapping(part.as_ptr().cast(), to, size_of_val(part));
                to = to.add(size_of_val(part));
            }
            context.Unmap(&self.buffer, 0);
        }
        Ok(())
    }
}

impl Painter {
    /// Takes some 80 ms, nearly all of it in the driver.
    pub fn new(processor: Processor) -> Result<Self> {
        let (device, context) = open_device(match processor {
            Processor::Graphics => D3D_DRIVER_TYPE_HARDWARE,
            Processor::Software => D3D_DRIVER_TYPE_WARP,
        })?;
        let element = |name: PCSTR, format, offset: usize| D3D11_INPUT_ELEMENT_DESC {
            SemanticName: name,
            Format: format,
            AlignedByteOffset: offset as u32,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            ..Default::default()
        };
        let elements = [
            element(
                s!("POSITION"),
                DXGI_FORMAT_R32G32_FLOAT,
                offset_of!(Vertex, pos),
            ),
            element(
                s!("TEXCOORD"),
                DXGI_FORMAT_R32G32_FLOAT,
                offset_of!(Vertex, uv),
            ),
            element(
                s!("COLOR"),
                DXGI_FORMAT_R8G8B8A8_UNORM,
                offset_of!(Vertex, color),
            ),
        ];
        let mut blend = D3D11_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            // Colours are already multiplied by their alpha.
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_INV_DEST_ALPHA,
            DestBlendAlpha: D3D11_BLEND_ONE,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let rasterizer = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            // Shapes come in both directions.
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            ScissorEnable: true.into(),
            ..Default::default()
        };
        let screen = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Screen>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut objects = (None, None, None, None, None, None);
        // SAFETY: descriptions, shader code and results are valid for each call; the names are static strings.
        unsafe {
            device.CreateVertexShader(VERTEX_SHADER, None, Some(&mut objects.0))?;
            device.CreatePixelShader(PIXEL_SHADER, None, Some(&mut objects.1))?;
            device.CreateInputLayout(&elements, VERTEX_SHADER, Some(&mut objects.2))?;
            device.CreateBlendState(&blend, Some(&mut objects.3))?;
            device.CreateRasterizerState(&rasterizer, Some(&mut objects.4))?;
            device.CreateBuffer(&screen, None, Some(&mut objects.5))?;
        }
        Ok(Self {
            vertex_shader: made(objects.0)?,
            pixel_shader: made(objects.1)?,
            layout: made(objects.2)?,
            blend: made(objects.3)?,
            rasterizer: made(objects.4)?,
            screen: made(objects.5)?,
            vertices: Stream::new(&device, D3D11_BIND_VERTEX_BUFFER, 256 << 10)?,
            indices: Stream::new(&device, D3D11_BIND_INDEX_BUFFER, 128 << 10)?,
            samplers: HashMap::new(),
            textures: HashMap::new(),
            processor,
            device,
            context,
        })
    }

    /// Paints the whole of `target`. The changes of textures are taken out of `changes`.
    pub fn paint(
        &mut self,
        target: &ID3D11RenderTargetView,
        size: [u32; 2],
        pixels_per_point: f32,
        background: Color32,
        primitives: &[ClippedPrimitive],
        changes: &mut TexturesDelta,
    ) -> Result<()> {
        for (id, deltas) in changes.set.drain() {
            for delta in deltas {
                self.set_texture(id, &delta)?;
            }
        }
        self.begin(target, size, pixels_per_point, background);
        self.draw(size, pixels_per_point, primitives)?;
        for id in changes.free.drain() {
            self.textures.remove(&id);
        }
        Ok(())
    }

    /// Lets go of the target, which has to happen before its size can change.
    pub fn release_target(&self) {
        // SAFETY: no preconditions.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }

    fn begin(
        &self,
        target: &ID3D11RenderTargetView,
        [width, height]: [u32; 2],
        pixels_per_point: f32,
        background: Color32,
    ) {
        let (width, height) = (width as f32, height as f32);
        let screen = Screen {
            size_in_points: [width / pixels_per_point, height / pixels_per_point],
            height_in_pixels: height,
            unused: 0.0,
        };
        let viewport = D3D11_VIEWPORT {
            Width: width,
            Height: height,
            MaxDepth: 1.0,
            ..Default::default()
        };
        let context = &self.context;
        // SAFETY: all objects belong to this device; the constant buffer is as large as `Screen`; the arrays have the lengths
        // given with them.
        unsafe {
            context.UpdateSubresource(&self.screen, 0, None, (&raw const screen).cast(), 0, 0);
            // Presenting takes the target away, so it is set for every picture.
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.ClearRenderTargetView(target, &background.to_normalized_gamma_f32());
            context.OMSetBlendState(&self.blend, None, u32::MAX);
            context.RSSetState(&self.rasterizer);
            context.RSSetViewports(Some(&[viewport]));
            context.IASetInputLayout(&self.layout);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex_shader, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.screen.clone())]));
            context.PSSetShader(&self.pixel_shader, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.screen.clone())]));
        }
    }

    fn draw(
        &mut self,
        size: [u32; 2],
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
    ) -> Result<()> {
        let meshes = primitives.iter().filter_map(|p| match &p.primitive {
            Primitive::Mesh(mesh) => Some((p.clip_rect, mesh)),
            // Nothing in this program uses the other kinds.
            _ => None,
        });
        let (device, context) = (&self.device, &self.context);
        let vertices = meshes.clone().map(|(_, m)| m.vertices.as_slice());
        self.vertices.fill(device, context, vertices)?;
        let indices = meshes.clone().map(|(_, m)| m.indices.as_slice());
        self.indices.fill(device, context, indices)?;
        let stride = size_of::<Vertex>() as u32;
        let buffer = Some(self.vertices.buffer.clone());
        // SAFETY: one buffer, one stride and one offset, as announced; they are copied by the call.
        unsafe {
            context.IASetVertexBuffers(0, 1, Some(&buffer), Some(&stride), Some(&0));
            context.IASetIndexBuffer(&self.indices.buffer, DXGI_FORMAT_R32_UINT, 0);
        }
        let (mut first_vertex, mut first_index, mut bound) = (0, 0, None);
        for (clip, mesh) in meshes {
            let count = mesh.indices.len() as u32;
            let visible = scissors(clip, size, pixels_per_point);
            if let (Some(texture), Some(visible)) = (self.textures.get(&mesh.texture_id), visible) {
                // SAFETY: the indices of a mesh refer to its own vertices, and both were copied to the buffers above.
                unsafe {
                    if bound != Some(mesh.texture_id) {
                        let sampler = self.samplers.get(&texture.options).cloned();
                        context.PSSetShaderResources(0, Some(&[Some(texture.view.clone())]));
                        context.PSSetSamplers(0, Some(&[sampler]));
                        bound = Some(mesh.texture_id);
                    }
                    context.RSSetScissorRects(Some(&[visible]));
                    context.DrawIndexed(count, first_index, first_vertex);
                }
            }
            first_index += count;
            first_vertex += mesh.vertices.len() as i32;
        }
        Ok(())
    }

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) -> Result<()> {
        let ImageData::Color(image) = &delta.image;
        let [width, height] = image.resolution();
        let [x, y] = delta.pos.unwrap_or_default();
        self.sampler(delta.options)?;
        let known = self.textures.get(&id).is_some_and(|t| match delta.pos {
            Some(_) => x + width <= t.size[0] && y + height <= t.size[1],
            None => t.size == [width, height],
        });
        if width == 0 || height == 0 || (delta.pos.is_some() && !known) {
            return Ok(());
        }
        if !known {
            let texture = self.create_texture([width, height], delta.options)?;
            self.textures.insert(id, texture);
        }
        let Some(texture) = self.textures.get_mut(&id) else {
            return Ok(());
        };
        texture.options = delta.options;
        let place = D3D11_BOX {
            left: x as u32,
            top: y as u32,
            front: 0,
            right: (x + width) as u32,
            bottom: (y + height) as u32,
            back: 1,
        };
        let pixels = image.pixels();
        assert_eq!(pixels.len(), width * height);
        // SAFETY: the place lies within the texture (see `known`), and the source has a row of `width` pixels of 4 bytes for
        // each of its `height` rows.
        unsafe {
            self.context.UpdateSubresource(
                &texture.texture,
                0,
                Some(&place),
                pixels.as_ptr().cast(),
                (width * size_of::<Color32>()) as u32,
                0,
            );
        }
        Ok(())
    }

    fn create_texture(
        &self,
        [width, height]: [usize; 2],
        options: TextureOptions,
    ) -> Result<Texture> {
        let about = D3D11_TEXTURE2D_DESC {
            Width: width as u32,
            Height: height as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let (mut texture, mut view) = (None, None);
        // SAFETY: all pointers are valid for the calls.
        unsafe {
            self.device
                .CreateTexture2D(&about, None, Some(&mut texture))?;
            let texture = made(texture)?;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))?;
            Ok(Texture {
                texture,
                view: made(view)?,
                size: [width, height],
                options,
            })
        }
    }

    fn sampler(&mut self, options: TextureOptions) -> Result<()> {
        if self.samplers.contains_key(&options) {
            return Ok(());
        }
        let linear = |filter, bit: D3D11_FILTER| match filter {
            TextureFilter::Linear => bit.0,
            TextureFilter::Nearest => 0,
        };
        let wrap = match options.wrap_mode {
            TextureWrapMode::ClampToEdge => D3D11_TEXTURE_ADDRESS_CLAMP,
            TextureWrapMode::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
            TextureWrapMode::MirroredRepeat => D3D11_TEXTURE_ADDRESS_MIRROR,
        };
        let about = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER(
                linear(options.minification, D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT)
                    | linear(
                        options.magnification,
                        D3D11_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT,
                    ),
            ),
            AddressU: wrap,
            AddressV: wrap,
            AddressW: wrap,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        // SAFETY: both pointers are valid for the call.
        unsafe { self.device.CreateSamplerState(&about, Some(&mut sampler))? };
        self.samplers.insert(options, made(sampler)?);
        Ok(())
    }
}

/// The part of the target that may be painted, or `None` if that is nothing.
fn scissors(clip: Rect, [width, height]: [u32; 2], pixels_per_point: f32) -> Option<RECT> {
    let pixel = |v: f32, end: u32| ((v * pixels_per_point).round() as i32).clamp(0, end as i32);
    let rect = RECT {
        left: pixel(clip.min.x, width),
        top: pixel(clip.min.y, height),
        right: pixel(clip.max.x, width),
        bottom: pixel(clip.max.y, height),
    };
    (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compiles `shader.hlsl` with the compiler that is part of Windows.
    fn compile(entry: PCSTR, target: PCSTR) -> Vec<u8> {
        use windows::Win32::Graphics::Direct3D::Fxc::{
            D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCOMPILER_STRIP_DEBUG_INFO,
            D3DCOMPILER_STRIP_REFLECTION_DATA, D3DCompile, D3DStripShader,
        };
        let source = include_bytes!("shader.hlsl");
        let (mut code, mut errors) = (None, None);
        let strip = D3DCOMPILER_STRIP_REFLECTION_DATA.0 | D3DCOMPILER_STRIP_DEBUG_INFO.0;
        // SAFETY: source and results are passed with their sizes and live until the calls return.
        unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                None,
                None,
                None,
                entry,
                target,
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code,
                Some(&mut errors),
            )
            .unwrap();
            let code = code.unwrap();
            let code = D3DStripShader(code.GetBufferPointer(), code.GetBufferSize(), strip as u32)
                .unwrap();
            std::slice::from_raw_parts(code.GetBufferPointer().cast(), code.GetBufferSize())
                .to_vec()
        }
    }

    /// After a change of the source: run it once with `FX_WRITE_SHADERS=1`.
    #[test]
    fn the_embedded_shaders_match_their_source() {
        let vertex = compile(s!("vertex_main"), s!("vs_4_0"));
        let pixel = compile(s!("pixel_main"), s!("ps_4_0"));
        if std::env::var_os("FX_WRITE_SHADERS").is_some() {
            let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/src/window/");
            std::fs::write(format!("{folder}vertex.dxbc"), vertex).unwrap();
            std::fs::write(format!("{folder}pixel.dxbc"), pixel).unwrap();
            return;
        }
        assert!(vertex == VERTEX_SHADER && pixel == PIXEL_SHADER);
    }
}
