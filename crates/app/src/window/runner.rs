//! Events of the window and when to paint. Follows the event loop of eframe 0.38 for a program with a single window.
use super::painter::{MAX_TEXTURE_SIDE, Painter, Processor};
use super::screen::{Picture, Screen};
use super::{Creating, Pending, create_beside, create_painter};
use crate::{App, Opening};
use eframe::UserEvent;
use eframe::egui::{
    self, Color32, Event, TexturesDelta, ViewportBuilder, ViewportCommand, ViewportEvent,
    ViewportId, ViewportInfo,
};
use egui_winit::accesskit_winit::WindowEvent as AccessEvent;
use egui_winit::{ActionRequested, EventResponse, State};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};
use std::error::Error;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadImageW, MSG, PM_QS_POSTMESSAGE, PM_REMOVE, PeekMessageW, SM_CXICON, SM_CXSMICON,
    SendMessageW, WM_SETICON, WM_TIMER,
};
use windows::core::PCWSTR;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::window::{Window, WindowId};

/// Between two pictures nobody sees, however often the program asks for one.
const UNSEEN_INTERVAL: Duration = Duration::from_millis(100);
/// How often to look whether the window can be seen again, and whether there is a device again.
const LOOK_AGAIN: Duration = Duration::from_millis(500);
/// How often to look whether the graphics card is ready.
const LOOK_FOR_SUCCESSOR: Duration = Duration::from_millis(5);
/// A device that is lost so often within `LOSSES_WITHIN` is not used any more.
const MAX_LOSSES: usize = 3;
const LOSSES_WITHIN: Duration = Duration::from_secs(60);
/// Number of the icon in the resources of the program (see `build.rs`).
const ICON: u16 = 1;

type Failure = Box<dyn Error>;

pub struct Runner<'a> {
    begin: Option<Begin<'a>>,
    open: Option<Open>,
    failure: Option<Failure>,
}

struct Begin<'a> {
    viewport: ViewportBuilder,
    opening: &'a mut Opening,
    painter: Pending,
    proxy: EventLoopProxy<UserEvent>,
}

/// Everything that belongs to the window; dropped in this order.
struct Open {
    app: App,
    screen: Option<Screen>,
    input: State,
    ctx: egui::Context,
    window: Window,
    /// Not yet handed to a painter.
    textures: TexturesDelta,
    info: ViewportInfo,
    requested: Vec<ActionRequested>,
    /// Until the first picture.
    first: Option<Pending>,
    /// While the main processor draws in place of the graphics card.
    successor: Option<Successor>,
    paint_at: Option<Instant>,
    /// The last picture was not seen, or there is no device to paint it with.
    look_at: Option<Instant>,
    losses: Vec<Instant>,
}

/// The painter that takes over as soon as it is ready.
pub(super) struct Successor {
    /// `None` until the first picture is there.
    painter: Option<Creating>,
    /// All textures that its predecessor has got.
    textures: TexturesDelta,
}

impl Successor {
    pub(super) fn new() -> Self {
        Self {
            painter: None,
            textures: TexturesDelta::default(),
        }
    }
    pub(super) fn begin(&mut self, painter: Option<Creating>) {
        self.painter = painter;
    }
    fn is_ready(&self) -> bool {
        self.painter.as_ref().is_none_or(JoinHandle::is_finished)
    }
    /// These are about to be handed to the predecessor.
    pub(super) fn note(&mut self, changes: &TexturesDelta) {
        self.textures.append(changes.clone());
    }
    /// The painter and what it needs before its first picture, or `None` if there is no usable graphics card.
    pub(super) fn finish(mut self) -> Option<(Painter, TexturesDelta)> {
        let painter = self.painter.take()?.join().ok()?.ok()?;
        Some((painter, std::mem::take(&mut self.textures)))
    }
}

impl Drop for Successor {
    fn drop(&mut self) {
        self.textures.clear();
        // The process must not end in the middle of the start of a driver.
        if let Some(painter) = self.painter.take() {
            let _ = painter.join();
        }
    }
}

#[derive(PartialEq)]
enum After {
    Stay,
    Close,
}

impl<'a> Runner<'a> {
    pub fn new(
        viewport: ViewportBuilder,
        opening: &'a mut Opening,
        painter: Pending,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        Self {
            begin: Some(Begin {
                viewport,
                opening,
                painter,
                proxy,
            }),
            open: None,
            failure: None,
        }
    }

    /// Why there was never a picture.
    pub fn into_failure(self) -> Option<Failure> {
        self.failure
    }

    fn paint(&mut self, event_loop: &ActiveEventLoop) {
        let Some(open) = &mut self.open else {
            return;
        };
        match open.paint(event_loop) {
            Ok(After::Stay) => {}
            Ok(After::Close) => self.close(event_loop),
            Err(failure) => {
                self.failure = Some(failure);
                self.open = None;
                event_loop.exit();
            }
        }
    }

    fn close(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(mut open) = self.open.take() {
            // Saving the settings takes a moment, which nobody has to watch.
            open.window.set_visible(false);
            open.ctx.on_exit();
            open.app.shutdown();
        }
        event_loop.exit();
    }

    /// Asks Windows for a paint event if it is time, and sleeps until the next time.
    fn schedule(&mut self, event_loop: &ActiveEventLoop) {
        let next = self.open.as_mut().and_then(Open::next);
        event_loop.set_control_flow(match next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }
}

impl ApplicationHandler<UserEvent> for Runner<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(begin) = self.begin.take() else {
            return;
        };
        match Open::new(event_loop, begin) {
            Ok(open) => {
                self.open = Some(open);
                self.paint(event_loop);
                self.schedule(event_loop);
            }
            Err(failure) => {
                self.failure = Some(failure);
                event_loop.exit();
            }
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, _: StartCause) {
        self.schedule(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let Some(open) = &mut self.open else {
            return;
        };
        match event {
            UserEvent::RequestRepaint {
                when,
                cumulative_pass_nr,
                ..
            } => {
                // Otherwise it has been painted since.
                let pass = open.ctx.cumulative_pass_nr();
                if pass == cumulative_pass_nr || pass == cumulative_pass_nr + 1 {
                    open.paint_by(when);
                }
            }
            UserEvent::AccessKitActionRequest(event) => match event.window_event {
                AccessEvent::InitialTreeRequested => {
                    open.ctx.enable_accesskit();
                    // Until the first complete tree, screen readers get a placeholder.
                    self.paint(event_loop);
                }
                AccessEvent::ActionRequested(request) => {
                    open.input.on_accesskit_action_request(request);
                    open.paint_by(Instant::now());
                }
                AccessEvent::AccessibilityDeactivated => open.ctx.disable_accesskit(),
            },
        }
        self.schedule(event_loop);
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let (Some(open), DeviceEvent::MouseMotion { delta }) = (&mut self.open, event)
            && open.input.on_mouse_motion(delta)
        {
            open.paint_by(Instant::now());
            self.schedule(event_loop);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else {
            return;
        };
        if matches!(event, WindowEvent::RedrawRequested) {
            run_due_timers();
            self.paint(event_loop);
            self.schedule(event_loop);
            return;
        }
        let EventResponse { repaint, .. } = open.input.on_window_event(&open.window, &event);
        match event {
            WindowEvent::CloseRequested => {
                open.info.events.push(ViewportEvent::Close);
                self.paint(event_loop);
            }
            // Within the event, because the compositor shows the new size right after it. Minimizing makes the size zero.
            WindowEvent::Resized(size) if repaint && size.width > 0 && size.height > 0 => {
                self.paint(event_loop);
            }
            _ if repaint => open.paint_by(Instant::now()),
            _ => {}
        }
        self.schedule(event_loop);
    }

    /// Also reached when Windows ends the event loop itself.
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_some() {
            self.close(event_loop);
        }
    }
}

impl Open {
    fn new(event_loop: &ActiveEventLoop, begin: Begin) -> Result<Self, Failure> {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = const { std::num::NonZeroUsize::new(2).unwrap() });
        // It appears with the first picture, so that it does not flash.
        let mut viewport = begin.viewport.with_visible(false);
        if let Some(size) = viewport.inner_size {
            viewport.inner_size = Some(size.min(largest_monitor(event_loop)));
        }
        let window = egui_winit::create_window(&ctx, event_loop, &viewport)?;
        let hwnd = handle(&window)?;
        set_icon(hwnd);

        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &ctx, &window, true);
        let pixels_per_point = egui_winit::pixels_per_point(&ctx, &window);
        ctx.input_mut(|i| {
            i.raw.viewports.insert(ViewportId::ROOT, info.clone());
            i.pixels_per_point = pixels_per_point;
        });
        let mut input = State::new(
            ctx.clone(),
            ViewportId::ROOT,
            event_loop,
            Some(window.scale_factor() as f32),
            event_loop.system_theme(),
            Some(MAX_TEXTURE_SIDE),
        );
        // egui-winit swallows Ctrl+V when the clipboard holds only files; `chrome::shortcuts` handles these keys itself.
        input.set_clipboard_shortcuts(false);
        input.init_accesskit(event_loop, &window, begin.proxy.clone());
        let proxy = egui::mutex::Mutex::new(begin.proxy);
        ctx.set_request_repaint_callback(move |info| {
            let event = UserEvent::RequestRepaint {
                viewport_id: info.viewport_id,
                when: Instant::now() + info.delay,
                cumulative_pass_nr: info.current_cumulative_pass_nr,
            };
            // Fails only when the window is gone.
            let _ = proxy.lock().send_event(event);
        });
        let app = begin.opening.app(&ctx, hwnd.0 as isize);
        Ok(Self {
            app,
            screen: None,
            input,
            ctx,
            window,
            textures: TexturesDelta::default(),
            info,
            requested: Vec::new(),
            first: Some(begin.painter),
            successor: None,
            paint_at: None,
            look_at: None,
            losses: Vec::new(),
        })
    }

    fn paint_by(&mut self, mut when: Instant) {
        if self.look_at.is_some() || self.is_minimized() {
            when = when.max(Instant::now() + UNSEEN_INTERVAL);
        }
        self.paint_at = Some(self.paint_at.map_or(when, |at| at.min(when)));
    }

    fn is_minimized(&self) -> bool {
        self.window.is_minimized() == Some(true)
    }

    /// Instead of a picture while the window is minimized, when Windows sends no paint events. Restoring it changes the size,
    /// which paints it.
    fn work_unseen(&mut self) {
        egui_winit::update_viewport_info(&mut self.info, &self.ctx, &self.window, false);
        let input = egui::RawInput {
            viewports: std::iter::once((ViewportId::ROOT, self.info.clone())).collect(),
            focused: false,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_logic(&input, |ctx| app.frame_unseen(ctx));
        let commands = output.viewport_commands.remove(&ViewportId::ROOT);
        self.obey(commands.unwrap_or_default());
    }

    fn obey(&mut self, commands: Vec<ViewportCommand>) {
        egui_winit::process_viewport_commands(
            &self.ctx,
            &mut self.info,
            commands,
            &self.window,
            &mut self.requested,
        );
        self.answer_requests();
    }

    fn next(&mut self) -> Option<Instant> {
        let now = Instant::now();
        if self.look_at.is_some_and(|at| at <= now) {
            let seen = self.screen.as_ref().map(Screen::can_be_seen);
            if matches!(seen, Some(Ok(false))) {
                self.look_at = Some(now + LOOK_AGAIN);
            } else {
                self.look_at = None;
                self.paint_at = Some(now);
            }
        }
        // It takes over within the next picture, so that the window is never without one.
        let successor = self.successor.as_ref().filter(|_| !self.is_minimized());
        let look_for_it = successor.map(|_| now + LOOK_FOR_SUCCESSOR);
        if successor.is_some_and(Successor::is_ready) {
            self.paint_at = Some(now);
        }
        if self.paint_at.is_some_and(|at| at <= now) {
            self.paint_at = None;
            if self.is_minimized() {
                self.work_unseen();
            } else {
                self.window.request_redraw();
            }
        }
        [self.paint_at, self.look_at, look_for_it]
            .into_iter()
            .flatten()
            .min()
    }

    fn paint(&mut self, event_loop: &ActiveEventLoop) -> Result<After, Failure> {
        egui_winit::update_viewport_info(&mut self.info, &self.ctx, &self.window, false);
        let minimized = self.info.minimized == Some(true);
        let close_requested = self.info.close_requested();
        if minimized && !close_requested {
            return Ok(After::Stay);
        }
        let mut input = self.input.take_egui_input(&self.window);
        input.viewports = std::iter::once((ViewportId::ROOT, self.info.clone())).collect();
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| app.frame(ui));
        self.info.events.clear();
        self.textures.append(output.textures_delta);
        let commands = output
            .viewport_output
            .remove(&ViewportId::ROOT)
            .map(|v| v.commands)
            .unwrap_or_default();
        if close_requested {
            if !commands.contains(&ViewportCommand::CancelClose) {
                return Ok(After::Close);
            }
            if minimized {
                // The program has a question.
                self.window.set_minimized(false);
            }
        }
        self.input.handle_platform_output_with_event_loop(
            &self.window,
            event_loop,
            output.platform_output,
        );
        let primitives = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        self.show(&primitives, output.pixels_per_point)?;
        self.obey(commands);
        Ok(After::Stay)
    }

    fn show(
        &mut self,
        primitives: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
    ) -> Result<(), Failure> {
        let size: [u32; 2] = self.window.inner_size().into();
        let first = self.first.is_some();
        let mut is_temporary = false;
        if let Some(successor) = self.successor.take_if(|s| s.is_ready()) {
            self.change_painter(successor, size)?;
        }
        if self.screen.as_ref().is_some_and(Screen::is_outdated) {
            self.lose_screen();
        }
        if self.screen.is_none() {
            if self.look_at.is_some() {
                return Ok(());
            }
            let painter = match self.first.take() {
                Some(pending) => {
                    is_temporary = pending.is_temporary;
                    pending.finish()
                }
                None => create_painter(self.losses.len() >= MAX_LOSSES),
            };
            let window = handle(&self.window)?;
            match painter.and_then(|p| Screen::new(p, window, size)) {
                Ok(screen) => self.screen = Some(screen),
                Err(e) if first => return Err(e.into()),
                // Perhaps the driver is being replaced.
                Err(_) => {
                    self.look_at = Some(Instant::now() + LOOK_AGAIN);
                    return Ok(());
                }
            }
        }
        let Some(screen) = &mut self.screen else {
            return Ok(());
        };
        let picture = Picture {
            size,
            pixels_per_point,
            // What eframe has below everything; the program covers it.
            background: Color32::from_rgba_unmultiplied(12, 12, 12, 180),
            around: self.ctx.global_style().visuals.panel_fill,
            primitives,
        };
        if is_temporary && screen.is_drawn_by(Processor::Software) {
            self.successor = Some(Successor::new());
        }
        if let Some(successor) = &mut self.successor {
            successor.note(&self.textures);
        }
        match screen.show(&picture, &mut self.textures) {
            Ok(true) => self.look_at = None,
            Ok(false) => self.look_at = Some(Instant::now() + LOOK_AGAIN),
            Err(e) if first => return Err(e.into()),
            Err(e) => {
                eprintln!("The graphics device is lost: {e}");
                self.lose_screen();
                self.paint_by(Instant::now());
            }
        }
        if first {
            self.window.set_visible(true);
            // Not earlier: starting a driver holds up everything else in the process.
            if let Some(successor) = &mut self.successor {
                successor.begin(create_beside(Processor::Graphics));
            }
        }
        Ok(())
    }

    /// From the main processor to the graphics card.
    fn change_painter(&mut self, successor: Successor, size: [u32; 2]) -> Result<(), Failure> {
        let Some((painter, mut textures)) = successor.finish() else {
            return Ok(());
        };
        // The old one first: a window has only one at a time.
        self.screen = None;
        match Screen::new(painter, handle(&self.window)?, size) {
            Ok(screen) => {
                self.screen = Some(screen);
                textures.append(std::mem::take(&mut self.textures));
                self.textures = textures;
            }
            Err(_) => {
                textures.clear();
                self.lose_screen();
            }
        }
        Ok(())
    }

    /// The textures are gone with the device. No copies of them are kept, so everybody has to hand theirs in again.
    fn lose_screen(&mut self) {
        self.screen = None;
        self.successor = None;
        self.losses.retain(|at| at.elapsed() < LOSSES_WITHIN);
        self.losses.push(Instant::now());
        self.textures.clear();
        self.app.images.forget_textures();
        // For another size, egui creates its texture with all letters anew.
        let side = self.ctx.input(|i| i.max_texture_side);
        self.input
            .set_max_texture_side(if side == MAX_TEXTURE_SIDE {
                MAX_TEXTURE_SIDE - 1
            } else {
                MAX_TEXTURE_SIDE
            });
    }

    fn answer_requests(&mut self) {
        for request in std::mem::take(&mut self.requested) {
            let event = match request {
                ActionRequested::Cut => Some(Event::Cut),
                ActionRequested::Copy => Some(Event::Copy),
                ActionRequested::Paste => self
                    .input
                    .clipboard_text()
                    .map(|text| text.replace("\r\n", "\n"))
                    .filter(|text| !text.is_empty())
                    .map(Event::Paste),
                // Nothing in this program asks for these.
                ActionRequested::Screenshot(_) | ActionRequested::PaintWhileHidden => None,
            };
            if let Some(event) = event {
                self.input.egui_input_mut().events.push(event);
            }
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // egui complains about changes that were never painted.
        self.textures.clear();
    }
}

fn handle(window: &Window) -> Result<HWND, Failure> {
    match window.window_handle()?.as_raw() {
        RawWindowHandle::Win32(h) => Ok(HWND(h.hwnd.get() as *mut _)),
        _ => Err(HandleError::NotSupported.into()),
    }
}

/// In points. A window larger than every monitor would not appear.
fn largest_monitor(event_loop: &ActiveEventLoop) -> egui::Vec2 {
    event_loop
        .available_monitors()
        .map(|m| {
            let size = m.size().to_logical::<f32>(m.scale_factor());
            egui::vec2(size.width, size.height)
        })
        .reduce(egui::Vec2::max)
        .unwrap_or(egui::Vec2::INFINITY)
}

/// For the title bar and the taskbar, each in its own size.
fn set_icon(window: HWND) {
    for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
        // SAFETY: a number instead of a name is allowed for resources; the window belongs to this thread and may keep the
        // icon, which is never destroyed.
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let edge = GetSystemMetrics(metric);
            let name = PCWSTR(usize::from(ICON) as *const u16);
            let icon = LoadImageW(
                Some(module.into()),
                name,
                IMAGE_ICON,
                edge,
                edge,
                LR_DEFAULTCOLOR,
            );
            if let Ok(icon) = icon {
                let icon = LPARAM(icon.0 as isize);
                SendMessageW(window, WM_SETICON, Some(WPARAM(which as usize)), Some(icon));
            }
        }
    }
}

/// Windows moves the content on after a flick on a touchpad with a timer. Timers come after paint events, so that it would
/// stand still for as long as we paint without a break (<https://github.com/emilk/egui/issues/4350>).
fn run_due_timers() {
    const MAX_TIMERS: usize = 16;
    for _ in 0..MAX_TIMERS {
        let mut message = MSG::default();
        let flags = PM_REMOVE | PM_QS_POSTMESSAGE;
        // SAFETY: the message is written before it is used, and this is the thread of the event loop, which keeps events back
        // while we are in one of its callbacks.
        unsafe {
            if !PeekMessageW(&mut message, None, WM_TIMER, WM_TIMER, flags).as_bool() {
                return;
            }
            DispatchMessageW(&message);
        }
    }
}
