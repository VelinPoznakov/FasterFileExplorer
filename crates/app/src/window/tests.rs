//! Pictures are painted into a texture and read back; the main processor draws, so that no graphics card is needed.
use super::create_beside;
use super::painter::{MAX_TEXTURE_SIDE, Painter, Processor};
use super::runner::Successor;
use super::screen::{Picture, Screen};
use crate::App;
use eframe::egui::epaint::{ClippedPrimitive, ImageDelta, Primitive, Vertex};
use eframe::egui::{
    self, Color32, ColorImage, Context, Mesh, Pos2, RawInput, Rect, TextureId, TextureOptions,
    TexturesDelta, ViewportId, pos2, vec2,
};
use fx_core::settings::{Settings, ThemeChoice};
use std::path::Path;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

const BLACK: Color32 = Color32::BLACK;
const WHITE: Color32 = Color32::WHITE;
const RED: Color32 = Color32::from_rgb(255, 0, 0);
const GREEN: Color32 = Color32::from_rgb(0, 255, 0);
const BLUE: Color32 = Color32::from_rgb(0, 0, 255);

struct Canvas {
    painter: Painter,
    size: [u32; 2],
    texture: ID3D11Texture2D,
    target: ID3D11RenderTargetView,
}

impl Canvas {
    fn new(processor: Processor, size: [u32; 2]) -> Self {
        let painter = Painter::new(processor).unwrap();
        let texture = texture(
            &painter.device,
            size,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        );
        let mut target = None;
        // SAFETY: the texture was made for this; the pointer is valid for the call.
        unsafe {
            painter
                .device
                .CreateRenderTargetView(&texture, None, Some(&mut target))
                .unwrap();
        }
        Self {
            painter,
            size,
            texture,
            target: target.unwrap(),
        }
    }

    fn paint(&mut self, scale: f32, shapes: &[ClippedPrimitive], changes: &mut TexturesDelta) {
        self.painter
            .paint(&self.target, self.size, scale, BLACK, shapes, changes)
            .unwrap();
        assert!(changes.is_empty());
    }

    fn read(&self) -> ColorImage {
        let read = D3D11_CPU_ACCESS_READ.0 as u32;
        let device = &self.painter.device;
        let copy = texture(device, self.size, D3D11_USAGE_STAGING, 0, read);
        let [w, h] = self.size.map(|v| v as usize);
        let mut pixels = Vec::with_capacity(w * h);
        // SAFETY: the copy can be read and has the size of the original; each row has at least `w` pixels of 4 bytes.
        unsafe {
            let context = device.GetImmediateContext().unwrap();
            context.CopyResource(&copy, &self.texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            for y in 0..h {
                let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(row.cast::<Color32>(), w));
            }
            context.Unmap(&copy, 0);
        }
        ColorImage::new([w, h], pixels)
    }
}

fn texture(
    device: &ID3D11Device,
    [width, height]: [u32; 2],
    usage: D3D11_USAGE,
    bind: u32,
    access: u32,
) -> ID3D11Texture2D {
    let about = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: access,
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: both pointers are valid for the call.
    unsafe {
        device
            .CreateTexture2D(&about, None, Some(&mut texture))
            .unwrap();
    }
    texture.unwrap()
}

fn mesh(clip: Rect, mesh: Mesh) -> ClippedPrimitive {
    ClippedPrimitive {
        clip_rect: clip,
        primitive: Primitive::Mesh(mesh),
    }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

const ID: TextureId = TextureId::Managed(7);
const ALL: Rect = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));

fn quad(place: Rect, uv: Rect, color: Color32) -> Mesh {
    let mut mesh = Mesh::with_texture(ID);
    mesh.add_rect_with_uv(place, uv, color);
    mesh
}

fn whole(size: [usize; 2], pixels: Vec<Color32>, options: TextureOptions) -> TexturesDelta {
    let mut changes = TexturesDelta::default();
    let image = ColorImage::new(size, pixels);
    changes.push(ID, ImageDelta::full(image, options));
    changes
}

#[test]
fn a_part_of_a_texture_can_change() {
    let mut canvas = Canvas::new(Processor::Software, [4, 4]);
    let shapes = [mesh(
        rect(0.0, 0.0, 4.0, 4.0),
        quad(rect(0.0, 0.0, 4.0, 4.0), ALL, WHITE),
    )];
    canvas.paint(
        1.0,
        &shapes,
        &mut whole([4, 4], vec![RED; 16], TextureOptions::NEAREST),
    );
    assert!(canvas.read().pixels().iter().all(|p| *p == RED));

    let mut changes = TexturesDelta::default();
    let part = ColorImage::new([2, 1], vec![GREEN, BLUE]);
    changes.push(
        ID,
        ImageDelta::partial([1, 2], part, TextureOptions::NEAREST),
    );
    canvas.paint(1.0, &shapes, &mut changes);
    let mut expected = vec![RED; 16];
    (expected[2 * 4 + 1], expected[2 * 4 + 2]) = (GREEN, BLUE);
    assert_eq!(canvas.read().pixels(), expected);

    // Another size under the same number.
    canvas.paint(
        1.0,
        &shapes,
        &mut whole([1, 1], vec![BLUE], TextureOptions::NEAREST),
    );
    assert!(canvas.read().pixels().iter().all(|p| *p == BLUE));

    // Freed after the picture that still shows it; what is painted with it later is left out.
    let mut changes = TexturesDelta::default();
    changes.free.insert(ID);
    canvas.paint(1.0, &shapes, &mut changes);
    assert!(canvas.read().pixels().iter().all(|p| *p == BLUE));
    canvas.paint(1.0, &shapes, &mut TexturesDelta::default());
    assert!(canvas.read().pixels().iter().all(|p| *p == BLACK));
}

#[test]
fn nothing_is_painted_outside_the_clip_rectangle() {
    let mut canvas = Canvas::new(Processor::Software, [16, 12]);
    let big = rect(-50.0, -50.0, 200.0, 200.0);
    let shapes = [
        mesh(rect(1.0, 1.5, 2.0, 2.0), quad(big, ALL, RED)),
        // Reaches over the edge, is empty, and is turned inside out.
        mesh(rect(6.0, 4.0, 100.0, 100.0), quad(big, ALL, GREEN)),
        mesh(rect(5.0, 0.0, 0.0, 6.0), quad(big, ALL, BLUE)),
        mesh(Rect::NOTHING, quad(big, ALL, BLUE)),
    ];
    // Two pixels per point.
    canvas.paint(
        2.0,
        &shapes,
        &mut whole([1, 1], vec![WHITE], TextureOptions::LINEAR),
    );
    let image = canvas.read();
    for y in 0..12 {
        for x in 0..16 {
            let expected = match (x, y) {
                (2..6, 3..7) => RED,
                (12.., 8..) => GREEN,
                _ => BLACK,
            };
            assert_eq!(image.pixels()[y * 16 + x], expected, "{x} {y}");
        }
    }
}

#[test]
fn colours_are_multiplied_already() {
    let mut canvas = Canvas::new(Processor::Software, [2, 1]);
    let half = Color32::from_rgba_premultiplied(100, 0, 0, 128);
    let left = rect(0.0, 0.0, 1.0, 1.0);
    let shapes = [
        mesh(Rect::EVERYTHING, quad(rect(0.0, 0.0, 2.0, 1.0), ALL, BLUE)),
        mesh(left, quad(left, ALL, half)),
    ];
    canvas.paint(
        1.0,
        &shapes,
        &mut whole([1, 1], vec![WHITE], TextureOptions::LINEAR),
    );
    let [r, g, b, a] = canvas.read().pixels()[0].to_array();
    assert!(
        r == 100 && g == 0 && b.abs_diff(127) <= 1 && a == 255,
        "{r} {g} {b} {a}"
    );
}

#[test]
fn textures_are_filtered_and_repeated_as_asked() {
    use egui::{TextureFilter, TextureWrapMode};
    let mut canvas = Canvas::new(Processor::Software, [8, 1]);
    let place = rect(0.0, 0.0, 8.0, 1.0);
    let line = |canvas: &mut Canvas, wrap_mode, filter| {
        let options = TextureOptions {
            magnification: filter,
            minification: filter,
            wrap_mode,
            mipmap_mode: None,
        };
        // Two copies of a texture of two pixels.
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(2.0, 1.0));
        let shapes = [mesh(Rect::EVERYTHING, quad(place, uv, WHITE))];
        canvas.paint(1.0, &shapes, &mut whole([2, 1], vec![BLACK, RED], options));
        canvas
            .read()
            .pixels()
            .iter()
            .map(|p| p.r())
            .collect::<Vec<_>>()
    };
    let sharp = TextureFilter::Nearest;
    let clamp = line(&mut canvas, TextureWrapMode::ClampToEdge, sharp);
    assert_eq!(clamp, [0, 0, 255, 255, 255, 255, 255, 255]);
    let repeat = line(&mut canvas, TextureWrapMode::Repeat, sharp);
    assert_eq!(repeat, [0, 0, 255, 255, 0, 0, 255, 255]);
    let mirror = line(&mut canvas, TextureWrapMode::MirroredRepeat, sharp);
    assert_eq!(mirror, [0, 0, 255, 255, 255, 255, 0, 0]);
    let soft = line(
        &mut canvas,
        TextureWrapMode::ClampToEdge,
        TextureFilter::Linear,
    );
    assert!(
        soft.is_sorted() && soft[1] > 20 && soft[1] < 120,
        "{soft:?}"
    );
}

#[test]
fn the_buffers_grow() {
    let mut canvas = Canvas::new(Processor::Software, [64, 64]);
    let mut changes = whole([1, 1], vec![WHITE], TextureOptions::LINEAR);
    for count in [1, 30_000, 2] {
        let mut many = Mesh::with_texture(ID);
        for i in 0..count {
            let at = i % 4096;
            let at = rect((at % 64) as f32, (at / 64) as f32, 1.0, 1.0);
            many.add_rect_with_uv(at, ALL, GREEN);
        }
        assert!(count < 30_000 || many.vertices.len() * size_of::<Vertex>() > 1 << 20);
        let last = rect(63.0, 63.0, 1.0, 1.0);
        let shapes = [
            mesh(Rect::EVERYTHING, many),
            mesh(Rect::EVERYTHING, quad(last, ALL, RED)),
        ];
        canvas.paint(1.0, &shapes, &mut changes);
        let image = canvas.read();
        assert_eq!(image.pixels()[0], GREEN);
        assert_eq!(image.pixels()[4095], RED);
        let green = image.pixels().iter().filter(|p| **p == GREEN).count();
        assert_eq!(green, count.min(4095));
    }
}

#[test]
fn nothing_to_paint_is_fine() {
    let mut canvas = Canvas::new(Processor::Software, [3, 3]);
    canvas.paint(1.0, &[], &mut TexturesDelta::default());
    assert!(canvas.read().pixels().iter().all(|p| *p == BLACK));
}

/// The complete program without a window.
struct Program {
    ctx: Context,
    app: App,
    input: RawInput,
    changes: TexturesDelta,
}

impl Program {
    fn new(size: [f32; 2], scale: f32, theme: ThemeChoice, folder: &Path) -> Self {
        let ctx = Context::default();
        let settings = Settings {
            window: Some((0.0, 0.0, size[0], size[1], false)),
            theme,
            ..Default::default()
        };
        let app = App::new(&ctx, settings, None, 0, vec![folder.into()]);
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size.into())),
            max_texture_side: Some(MAX_TEXTURE_SIDE),
            focused: true,
            ..Default::default()
        };
        let root = input.viewports.entry(ViewportId::ROOT).or_default();
        root.native_pixels_per_point = Some(scale);
        Self {
            ctx,
            app,
            input,
            changes: TexturesDelta::default(),
        }
    }

    fn frame(&mut self) -> Vec<ClippedPrimitive> {
        let app = &mut self.app;
        let output = self.ctx.run_ui(self.input.clone(), |ui| app.frame(ui));
        self.changes.append(output.textures_delta);
        self.ctx.tessellate(output.shapes, output.pixels_per_point)
    }

    /// Until the folder and its icons are there and nothing moves any more.
    fn settle(&mut self) -> Vec<ClippedPrimitive> {
        for _ in 0..40 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        self.frame()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.changes.clear();
    }
}

fn folder() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for name in ["Notes.txt", "Photo.png", "Übersicht.pdf", "song.mp3"] {
        std::fs::write(folder.path().join(name), "x").unwrap();
    }
    std::fs::create_dir(folder.path().join("Folder")).unwrap();
    folder
}

/// Largest difference of a colour, and how many pixels differ by more than 2.
fn difference(a: &ColorImage, b: &ColorImage) -> (u8, usize) {
    assert_eq!(a.resolution(), b.resolution());
    let each = a.pixels().iter().zip(b.pixels()).map(|(a, b)| {
        let (a, b) = (a.to_array(), b.to_array());
        (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap()
    });
    let far = each.clone().filter(|d| *d > 2).count();
    (each.max().unwrap(), far)
}

#[test]
fn everything_is_back_after_the_device_was_lost() {
    let folder = folder();
    let size = [900, 600];
    let mut program = Program::new([900.0, 600.0], 1.0, ThemeChoice::Dark, folder.path());
    let shapes = program.settle();
    let mut before = Canvas::new(Processor::Software, size);
    before.paint(1.0, &shapes, &mut program.changes);
    let before = before.read();

    // The same as `Open::lose_screen`.
    program.app.images.forget_textures();
    program.input.max_texture_side = Some(MAX_TEXTURE_SIDE - 1);
    let shapes = program.settle();
    let mut after = Canvas::new(Processor::Software, size);
    after.paint(1.0, &shapes, &mut program.changes);
    let after = after.read();
    assert_eq!(difference(&before, &after), (0, 0));
    let colours: std::collections::HashSet<_> = before.pixels().iter().collect();
    assert!(colours.len() > 200, "no text or icons: {}", colours.len());
}

/// A window that is never shown.
fn hidden_window() -> windows::Win32::Foundation::HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;
    // SAFETY: the class is part of Windows. The window ends with the thread of the test.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("test"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            300,
            200,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    }
}

#[test]
fn a_window_can_have_any_size() {
    let painter = Painter::new(Processor::Software).unwrap();
    let mut screen = Screen::new(painter, hidden_window(), [0, 0]).unwrap();
    let mut changes = whole([1, 1], vec![WHITE], TextureOptions::LINEAR);
    for size in [
        [0, 0],
        [300, 0],
        [1, 1],
        [640, 480],
        [640, 480],
        [0, 0],
        [5000, 20],
    ] {
        let shapes = [mesh(
            Rect::EVERYTHING,
            quad(rect(0.0, 0.0, 9.0, 9.0), ALL, RED),
        )];
        let picture = Picture {
            size,
            pixels_per_point: 1.0,
            background: BLACK,
            around: WHITE,
            primitives: &shapes,
        };
        screen.show(&picture, &mut changes).unwrap();
        // Without a place to paint, the textures wait for the next picture.
        let waits = size == [0, 0] || size == [300, 0];
        assert!(changes.is_empty() || waits, "{size:?}");
    }
    screen.can_be_seen().unwrap();
}

/// The graphics card takes over with everything that was changed and removed until then.
#[test]
fn the_second_painter_goes_on_where_the_first_one_was() {
    const OTHER: TextureId = TextureId::Managed(8);
    let start = || create_beside(Processor::Software);
    let mut successor = Successor::new();
    let mut first = Canvas::new(Processor::Software, [2, 1]);
    let pixel = |color| ColorImage::new([1, 1], vec![color]);
    let part = |x, color| ImageDelta::partial([x, 0], pixel(color), TextureOptions::NEAREST);
    let shapes = [mesh(
        ALL.scale_from_center(9.0),
        quad(rect(0.0, 0.0, 2.0, 1.0), ALL, WHITE),
    )];

    let mut changes = whole([2, 1], vec![RED, RED], TextureOptions::NEAREST);
    changes.push(OTHER, ImageDelta::full(pixel(RED), TextureOptions::NEAREST));
    successor.note(&changes);
    first.paint(1.0, &shapes, &mut changes);
    changes.push(ID, part(0, GREEN));
    changes.free(OTHER);
    successor.note(&changes);
    first.paint(1.0, &shapes, &mut changes);

    successor.begin(start());
    let (_, mut textures) = successor.finish().unwrap();
    assert!(!textures.set.contains_key(&OTHER));
    let mut second = Canvas::new(Processor::Software, [2, 1]);
    let mut changes = TexturesDelta::default();
    changes.push(ID, part(1, BLUE));
    textures.append(changes.clone());
    first.paint(1.0, &shapes, &mut changes);
    second.paint(1.0, &shapes, &mut textures);
    assert_eq!(first.read().pixels(), [GREEN, BLUE]);
    assert_eq!(second.read().pixels(), [GREEN, BLUE]);

    // Without a usable card everything stays as it is, and one that is not wanted any more is waited for.
    let fails = std::thread::spawn(|| Err(windows::core::Error::empty()));
    let mut successor = Successor::new();
    successor.begin(Some(fails));
    assert!(successor.finish().is_none());
    let mut unused = Successor::new();
    unused.begin(start());
    let mut changes = whole([1, 1], vec![RED], TextureOptions::NEAREST);
    unused.note(&changes);
    changes.clear();
    drop(unused);
}

#[test]
fn a_window_can_change_its_painter() {
    let window = hidden_window();
    for _ in 0..3 {
        let painter = Painter::new(Processor::Software).unwrap();
        let mut screen = Screen::new(painter, window, [300, 200]).unwrap();
        let picture = Picture {
            size: [300, 200],
            pixels_per_point: 1.0,
            background: BLACK,
            around: WHITE,
            primitives: &[],
        };
        for _ in 0..2 {
            screen
                .show(&picture, &mut TexturesDelta::default())
                .unwrap();
        }
    }
}

/// OpenGL without eframe, for a comparison with its painter.
mod opengl {
    use super::*;
    use eframe::glow::{self, HasContext};
    use std::ffi::c_void;
    use std::sync::Arc;
    use windows::Win32::Graphics::Gdi::GetDC;
    use windows::Win32::Graphics::OpenGL::{
        ChoosePixelFormat, PFD_DRAW_TO_WINDOW, PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA,
        PIXELFORMATDESCRIPTOR, SetPixelFormat, wglCreateContext, wglGetProcAddress, wglMakeCurrent,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};

    pub fn paint(
        size: [u32; 2],
        scale: f32,
        shapes: &[ClippedPrimitive],
        changes: &mut TexturesDelta,
    ) -> ColorImage {
        // SAFETY: the window and the context live until the end of the thread, on which everything happens.
        let gl = unsafe {
            let dc = GetDC(Some(hidden_window()));
            let format = PIXELFORMATDESCRIPTOR {
                nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
                nVersion: 1,
                dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL,
                iPixelType: PFD_TYPE_RGBA,
                cColorBits: 32,
                ..Default::default()
            };
            SetPixelFormat(dc, ChoosePixelFormat(dc, &format), &format).unwrap();
            wglMakeCurrent(dc, wglCreateContext(dc).unwrap()).unwrap();
            let old = LoadLibraryW(w!("opengl32.dll")).unwrap();
            glow::Context::from_loader_function_cstr(|name| {
                let name = PCSTR(name.as_ptr().cast());
                wglGetProcAddress(name)
                    .or_else(|| GetProcAddress(old, name))
                    .map_or(std::ptr::null(), |f| f as *const c_void)
            })
        };
        let gl = Arc::new(gl);
        // SAFETY: plain calls with valid arguments on the current context.
        unsafe {
            let buffer = gl.create_renderbuffer().unwrap();
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
            let [w, h] = size.map(|v| v as i32);
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, w, h);
            let frame = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(frame));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(buffer),
            );
        }
        let mut painter = eframe::egui_glow::Painter::new(gl, "", None, true).unwrap();
        painter.clear(size, BLACK.to_normalized_gamma_f32());
        painter.paint_and_update_textures(size, scale, shapes, changes);
        let image = painter.read_screen_rgba(size);
        painter.destroy();
        image
    }
}

/// Text, icons, rounded and transparent shapes, a scaled image and a colour gradient, on top of the program.
fn decorate(ctx: &Context, picture: &egui::TextureHandle) {
    let painter = ctx.debug_painter();
    // No edge lies exactly on the middle of a pixel: OpenGL, which counts rows from the bottom, decides those differently.
    let at = |x: f32, y: f32| rect(420.1 + x, 260.1 + y, 90.0, 60.0);
    painter.rect_filled(at(0.0, 0.0), 14.0, Color32::from_black_alpha(140));
    painter.rect_filled(at(30.0, 25.0), 9.0, RED.gamma_multiply(0.35));
    let line = egui::Stroke::new(1.3, GREEN);
    painter.rect_stroke(at(130.0, 0.4), 7.0, line, egui::StrokeKind::Middle);
    painter.circle(pos2(620.0, 390.0), 31.3, BLUE, (2.0, WHITE));
    painter.line_segment([pos2(431.0, 421.0), pos2(613.0, 467.0)], line);
    painter.image(picture.id(), at(240.0, 10.0), ALL, WHITE);
    painter.image(picture.id(), rect(660.1, 340.1, 5.0, 4.0), ALL, WHITE);
    let shadow = egui::Shadow {
        offset: [4, 6],
        blur: 18,
        spread: 2,
        color: Color32::from_black_alpha(120),
    };
    painter.add(shadow.as_shape(at(0.0, 110.0), 8.0));
    let mut gradient = Mesh::default();
    for (i, color) in [RED, GREEN, BLUE, Color32::TRANSPARENT]
        .into_iter()
        .enumerate()
    {
        gradient.colored_vertex(
            at(130.0, 90.0).left_top() + vec2(i as f32 * 40.0, 0.0),
            color,
        );
        gradient.colored_vertex(
            at(130.0, 90.0).left_bottom() + vec2(i as f32 * 40.0, 0.0),
            WHITE,
        );
    }
    for i in 0..6 {
        gradient.add_triangle(i, i + 1, i + 2);
    }
    painter.add(gradient);
}

/// Both painters have to agree. `FX_PICTURES=<folder>` keeps the pictures.
#[test]
#[ignore = "needs a graphics card with OpenGL"]
fn pictures_look_like_those_of_opengl() {
    let folder = folder();
    for (scale, theme) in [
        (1.0, ThemeChoice::Dark),
        (1.25, ThemeChoice::Light),
        (1.5, ThemeChoice::Dark),
        (2.0, ThemeChoice::Light),
    ] {
        let mut program = Program::new([1000.0, 640.0], scale, theme, folder.path());
        let size = [(1000.0 * scale) as u32, (640.0 * scale) as u32];
        program.settle();
        let checks = |i: usize| {
            if (i / 16 + i % 16) % 2 == 0 {
                GREEN
            } else {
                BLUE
            }
        };
        let image = ColorImage::new([16, 16], (0..256).map(checks).collect());
        let picture = program
            .ctx
            .load_texture("test", image, TextureOptions::LINEAR);
        let app = &mut program.app;
        let output = program.ctx.run_ui(program.input.clone(), |ui| {
            app.frame(ui);
            decorate(ui.ctx(), &picture);
        });
        program.changes.append(output.textures_delta);
        let shapes = program
            .ctx
            .tessellate(output.shapes, output.pixels_per_point);
        let expected = opengl::paint(size, scale, &shapes, &mut program.changes.clone());
        for processor in [Processor::Graphics, Processor::Software] {
            let mut canvas = Canvas::new(processor, size);
            canvas.paint(scale, &shapes, &mut program.changes.clone());
            let found = canvas.read();
            let (most, far) = difference(&expected, &found);
            let all = expected.pixels().len();
            println!("{scale} {processor:?}: at most {most}, more than 2: {far} of {all}");
            if let Some(folder) = std::env::var_os("FX_PICTURES") {
                let folder = Path::new(&folder);
                for (name, image) in [("gl", &expected), ("d3d", &found)] {
                    let mut bytes = format!("P6 {} {} 255\n", size[0], size[1]).into_bytes();
                    bytes.extend(image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]));
                    let file = format!("{name}-{scale}-{processor:?}.ppm");
                    std::fs::write(folder.join(file), bytes).unwrap();
                }
            }
            assert!(most <= 4, "a difference of {most}");
        }
    }
}
