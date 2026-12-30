//! What the program needs from macOS itself besides `fx_shell`, under the names of the Windows module.
mod delegate;

pub use delegate::{begin, set_busy, take_opened};

use delegate::install;

use eframe::egui::{Color32, Event, PointerButton};
use eframe::{AppCreator, NativeOptions, UserEvent};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSLocale;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use winit::event_loop::EventLoop;

/// Like `eframe::run_native`, with an event loop of our own, because the delegate has to be ready before it runs.
pub fn run(name: &str, options: NativeOptions, creator: AppCreator) -> eframe::Result {
    let events = EventLoop::<UserEvent>::with_user_event().build()?;
    install();
    let mut app = eframe::create_native(name, options, creator, &events);
    Ok(events.run_app(&mut app)?)
}

/// A click with the Control key held is one with the right button, for everybody whose mouse has only one.
pub fn control_clicks(events: &mut [Event]) {
    /// The button counts that went down, whatever becomes of the key until it is released.
    static HELD: AtomicBool = AtomicBool::new(false);
    for event in events {
        let Event::PointerButton {
            button: button @ PointerButton::Primary,
            pressed,
            modifiers,
            ..
        } = event
        else {
            continue;
        };
        if *pressed {
            HELD.store(modifiers.ctrl && !modifiers.command, Relaxed);
        }
        if HELD.load(Relaxed) {
            *button = PointerButton::Secondary;
        }
    }
}

/// The title bar has the colours of the system.
pub fn color_title_bar(_: isize, _: Color32, _: Color32, _: Color32) {}

/// There is no COM.
pub fn keep_com_loaded() {}

/// Bulgarian is the first of the languages that the user prefers.
pub fn speaks_bulgarian() -> bool {
    autoreleasepool(|_| {
        let first = NSLocale::preferredLanguages().firstObject();
        first.is_some_and(|l| l.to_string().split(['-', '_']).next() == Some("bg"))
    })
}

/// Decimal and thousands separator from the regional settings; `None` = digits are not grouped.
pub fn separators() -> (char, Option<char>) {
    autoreleasepool(|_| {
        let locale = NSLocale::currentLocale();
        let first = |text: String| text.chars().next();
        let decimal = first(locale.decimalSeparator().to_string());
        let thousands = first(locale.groupingSeparator().to_string());
        (decimal.unwrap_or('.'), thousands)
    })
}

/// Unless "Reduce motion" is on in the accessibility settings.
pub fn animations() -> bool {
    autoreleasepool(|_| !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_makes_it_the_other_button() {
        use eframe::egui::{Modifiers, pos2};
        let click = |button, pressed, modifiers| Event::PointerButton {
            pos: pos2(1.0, 2.0),
            button,
            pressed,
            modifiers,
        };
        use PointerButton::{Primary, Secondary};
        let (control, none) = (Modifiers::CTRL, Modifiers::NONE);
        let mut events = [
            click(Primary, true, control),
            // The key was let go first.
            click(Primary, false, none),
            click(Primary, true, none),
            click(Primary, false, control),
        ];
        control_clicks(&mut events);
        let expected = [
            click(Secondary, true, control),
            click(Secondary, false, none),
            click(Primary, true, none),
            click(Primary, false, control),
        ];
        assert_eq!(events, expected);
    }

    #[test]
    fn the_system_answers() {
        let _ = (speaks_bulgarian(), animations());
        let (decimal, thousands) = separators();
        assert!(!decimal.is_alphanumeric());
        assert_ne!(Some(decimal), thousands);
    }
}
