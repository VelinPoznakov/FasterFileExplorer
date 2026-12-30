//! The window on Windows. Does what eframe does, for the one window this program has, but draws with Direct3D 11: starting OpenGL
//! takes longer than everything else at the start together. As even the driver
//! for that takes a while, the main processor draws the first pictures, and the graphics card takes over when it is ready.
mod painter;
mod runner;
mod screen;
#[cfg(test)]
mod tests;

use crate::{Opening, opengl_options};
use eframe::UserEvent;
use eframe::egui::ViewportBuilder;
use painter::{Painter, Processor};
use std::error::Error;
use std::thread::JoinHandle;
use winit::event_loop::EventLoop;
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;

type Creating = JoinHandle<windows::core::Result<Painter>>;

/// The painter for the first picture, being created. It needs neither the graphics card nor its driver, which would take several
/// times as long.
pub struct Pending {
    painter: Option<Creating>,
    /// The graphics card is to take over.
    is_temporary: bool,
}

impl Pending {
    pub fn begin(software: bool) -> Self {
        Self {
            painter: create_beside(Processor::Software),
            is_temporary: !software,
        }
    }

    fn finish(self) -> windows::core::Result<Painter> {
        match self.painter.map(JoinHandle::join) {
            Some(Ok(Ok(painter))) => Ok(painter),
            _ => create_painter(!self.is_temporary),
        }
    }
}

fn create_beside(processor: Processor) -> Option<Creating> {
    let thread = std::thread::Builder::new().name("direct3d".into());
    thread.spawn(move || Painter::new(processor)).ok()
}

/// Without a usable graphics card, the main processor draws.
fn create_painter(software: bool) -> windows::core::Result<Painter> {
    if !software && let Ok(painter) = Painter::new(Processor::Graphics) {
        return Ok(painter);
    }
    Painter::new(Processor::Software)
}

/// Returns when the window is closed.
pub fn run(
    viewport: ViewportBuilder,
    mut opening: Opening,
    painter: Pending,
) -> Result<(), Box<dyn Error>> {
    // Of the kind that eframe uses, because a process can have only one, and eframe may have to take it over.
    let mut event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let mut runner = runner::Runner::new(viewport.clone(), &mut opening, painter, proxy);
    event_loop.run_app_on_demand(&mut runner)?;
    let Some(failure) = runner.into_failure() else {
        return Ok(());
    };
    eprintln!("Direct3D 11 cannot be used, trying OpenGL: {failure}");
    let mut started = false;
    let creator = opening.creator(&mut started);
    let mut app =
        eframe::create_native(crate::NAME, opengl_options(viewport), creator, &event_loop);
    event_loop.run_app_on_demand(&mut app)?;
    drop(app);
    if started { Ok(()) } else { Err(failure) }
}
