//! Global keyboard shortcuts and extra mouse buttons.
//!
//! egui-winit turns Ctrl+C/X/V into `Event::Copy/Cut/Paste` before the UI sees them, with three catches for a file manager:
//! * Ctrl+V with only *files* on the clipboard produces no event at all, because there is no text to paste. The key
//!   release is still delivered, so a release of V without a press before it is the trace of such a Ctrl+V.
//! * Shift+Delete arrives as `Event::Cut` (the old CUA shortcut).
//! * With `NativeOptions::clipboard_shortcuts == false` all of them arrive as plain key events instead. That is handled too,
//!   and then nothing is guessed.
use crate::Action;
use crate::state::App;
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{self, Event, InputState, Key, Modifiers, PointerButton, Ui, ViewportCommand};
use fx_core::view::ViewMode;

#[derive(Default)]
pub struct Keys {
    /// A press of V / Insert that was delivered as a key event, so its release means nothing.
    seen_press: [bool; 2],
    /// The combination was already handled through a paste event.
    pasted: bool,
    /// egui time when Ctrl / Shift were last down.
    ctrl_at: f64,
    shift_at: f64,
    focused_at: f64,
}

/// Clipboard request found in this frame's events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clip {
    Copy,
    Cut,
    Paste,
    /// Shift+Delete.
    Erase,
}

impl Keys {
    /// Find clipboard shortcuts and remove their events, unless a text field is to have them.
    fn clipboard(&mut self, ctx: &egui::Context, text: bool) -> Vec<Clip> {
        let mut out = Vec::new();
        let mut ask_paste = false;
        ctx.input_mut(|i| {
            let now = i.time;
            let mods = i.modifiers;
            if mods.command {
                self.ctrl_at = now;
            }
            if mods.shift {
                self.shift_at = now;
            }
            let erase = mods.shift && !mods.command;
            let mut kept = Vec::with_capacity(i.events.len());
            for event in std::mem::take(&mut i.events) {
                let clip = match &event {
                    Event::WindowFocused(_) => {
                        self.focused_at = now;
                        self.seen_press = [false; 2];
                        self.pasted = false;
                        None
                    }
                    Event::Copy => Some(Clip::Copy),
                    Event::Cut => Some(if erase { Clip::Erase } else { Clip::Cut }),
                    Event::Paste(_) | Event::PasteImage(_) => {
                        self.pasted = true;
                        Some(Clip::Paste)
                    }
                    Event::Key {
                        key,
                        pressed,
                        modifiers,
                        ..
                    } => self.key(*key, *pressed, *modifiers, now),
                    _ => None,
                };
                let Some(clip) = clip else {
                    kept.push(event);
                    continue;
                };
                if !text {
                    out.push(clip);
                    continue;
                }
                match (&event, clip) {
                    // Raw key events: give the text field the events it understands.
                    (Event::Key { pressed: true, .. }, Clip::Copy) => kept.push(Event::Copy),
                    (Event::Key { pressed: true, .. }, Clip::Cut) => kept.push(Event::Cut),
                    (Event::Key { pressed: true, .. }, Clip::Paste) => ask_paste = true,
                    _ => kept.push(event),
                }
            }
            i.events = kept;
        });
        if ask_paste {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
        }
        out
    }

    fn key(&mut self, key: Key, pressed: bool, m: Modifiers, now: f64) -> Option<Clip> {
        let slot = match key {
            Key::V => 0,
            Key::Insert => 1,
            Key::C if pressed && m.command_only() => return Some(Clip::Copy),
            Key::X if pressed && m.command_only() => return Some(Clip::Cut),
            Key::Copy if pressed => return Some(Clip::Copy),
            Key::Cut if pressed => return Some(Clip::Cut),
            Key::Paste if pressed => return Some(Clip::Paste),
            _ => return None,
        };
        if pressed {
            self.seen_press[slot] = true;
            return match key {
                Key::V if m.command_only() => Some(Clip::Paste),
                Key::Insert if m.shift && !m.command => Some(Clip::Paste),
                Key::Insert if m.command_only() => Some(Clip::Copy),
                _ => None,
            };
        }
        let seen = std::mem::take(&mut self.seen_press[slot]);
        let pasted = std::mem::take(&mut self.pasted);
        // The modifier may be let go slightly before the letter.
        let held_at = if slot == 0 {
            self.ctrl_at
        } else {
            self.shift_at
        };
        let held = if slot == 0 {
            m.command_only() || !m.any()
        } else {
            (m.shift && !m.command) || !m.any()
        };
        let ours = held && now - held_at < 0.4 && now - self.focused_at > 0.3 && held_at > 0.0;
        (!seen && !pasted && ours).then_some(Clip::Paste)
    }
}

/// Take a key press with exactly these modifiers. Digits also match by position, since Shift changes their character.
fn press(i: &mut InputState, m: Modifiers, wanted: Key) -> bool {
    let digit = (Key::Num0 as u32..=Key::Num9 as u32).contains(&(wanted as u32));
    let mut hit = false;
    i.events.retain(|e| {
        let same = matches!(e, Event::Key { key, physical_key, pressed: true, modifiers, .. }
            if (*key == wanted || (digit && *physical_key == Some(wanted))) && modifiers.matches_exact(m));
        hit |= same;
        !same
    });
    if MAC && hit && m.alt {
        // There Option makes other letters, which nobody wanted to type.
        i.events.retain(|e| !matches!(e, Event::Text(_)));
    }
    hit
}

/// Command on a Mac.
const CTRL: Modifiers = Modifiers::COMMAND;
/// The Control key on a Mac as well, where the system switches programs with Command+Tab.
const TABS: Modifiers = if MAC { Modifiers::CTRL } else { CTRL };
const MAC: bool = cfg!(target_os = "macos");
const ALT: Modifiers = Modifiers::ALT;
const NONE: Modifiers = Modifiers::NONE;

fn ctrl_shift() -> Modifiers {
    CTRL.plus(Modifiers::SHIFT)
}

const DIGITS: [Key; 9] = [
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
];

const VIEWS: [ViewMode; 8] = [
    ViewMode::ExtraLarge,
    ViewMode::Large,
    ViewMode::Medium,
    ViewMode::Small,
    ViewMode::List,
    ViewMode::Details,
    ViewMode::Tiles,
    ViewMode::Content,
];

/// Work everywhere, even while typing in a text field.
fn always(app: &App) -> Vec<(Modifiers, Key, Action)> {
    let mut keys = vec![
        (ctrl_shift(), Key::T, Action::ReopenClosedTab),
        (ctrl_shift(), Key::P, Action::ShowPalette),
        (TABS.plus(Modifiers::SHIFT), Key::Tab, Action::PrevTab),
        (ctrl_shift(), Key::N, Action::NewFolder),
        (CTRL, Key::T, Action::NewTab),
        (CTRL, Key::W, Action::CloseTab(app.active_tab)),
        (CTRL, Key::F4, Action::CloseTab(app.active_tab)),
        (TABS, Key::Tab, Action::NextTab),
        (CTRL, Key::PageDown, Action::NextTab),
        (CTRL, Key::PageUp, Action::PrevTab),
        (CTRL, Key::N, Action::NewWindow),
        (CTRL, Key::L, Action::FocusAddress),
        (ALT, Key::D, Action::FocusAddress),
        (NONE, Key::F4, Action::FocusAddress),
        (CTRL, Key::F, Action::FocusSearch),
        (CTRL, Key::E, Action::FocusSearch),
        (NONE, Key::F3, Action::FocusSearch),
        (NONE, Key::F5, Action::Refresh),
        (CTRL, Key::R, Action::Refresh),
        (CTRL, Key::Comma, Action::ShowSettings),
        (NONE, Key::F1, Action::ShowShortcuts),
        (NONE, Key::F6, Action::SwitchPane),
        (NONE, Key::BrowserBack, Action::Back),
        (NONE, Key::BrowserForward, Action::Forward),
        (NONE, Key::BrowserRefresh, Action::Refresh),
        (NONE, Key::BrowserSearch, Action::FocusSearch),
    ];
    if MAC {
        // The keyboard may tell either the key or the character that Shift makes of it.
        for (left, right) in [
            (Key::OpenBracket, Key::CloseBracket),
            (Key::OpenCurlyBracket, Key::CloseCurlyBracket),
        ] {
            keys.push((ctrl_shift(), left, Action::PrevTab));
            keys.push((ctrl_shift(), right, Action::NextTab));
        }
    }
    // Start pages have no side pane: nothing would be seen of the change.
    if !super::is_start_page(app) {
        let side = super::toolbar::next_side_pane(app.settings.side_pane);
        keys.push((ALT, Key::P, Action::SetSidePane(side)));
    }
    keys
}

/// Mean something else in a text field.
const OUTSIDE_TEXT: [(Modifiers, Key, Action); 9] = [
    (CTRL, Key::Z, Action::Undo),
    (CTRL, Key::Y, Action::Redo),
    (CTRL, Key::A, Action::SelectAll),
    (CTRL, Key::H, Action::ToggleShowHidden),
    (ALT, Key::ArrowLeft, Action::Back),
    (ALT, Key::ArrowRight, Action::Forward),
    (ALT, Key::ArrowUp, Action::Up),
    (ALT, Key::Enter, Action::Properties),
    (
        Modifiers {
            alt: false,
            ctrl: false,
            shift: true,
            mac_cmd: false,
            command: true,
        },
        Key::Z,
        Action::Redo,
    ),
];

/// The same, only on a Mac: what the Finder has there. Command+H hides the program itself.
const OUTSIDE_TEXT_ON_MAC: [(Modifiers, Key, Action); 7] = [
    (CTRL, Key::OpenBracket, Action::Back),
    (CTRL, Key::CloseBracket, Action::Forward),
    (CTRL, Key::ArrowUp, Action::Up),
    (CTRL, Key::ArrowDown, Action::OpenSelection),
    (CTRL, Key::O, Action::OpenSelection),
    (CTRL, Key::I, Action::Properties),
    (
        Modifiers {
            shift: true,
            ..CTRL
        },
        Key::Period,
        Action::ToggleShowHidden,
    ),
];

/// Text marked with the mouse goes before files.
#[derive(Debug, PartialEq, Eq)]
enum Mark {
    None,
    Preview(String),
    /// Such as the path in the details.
    Label,
}

#[derive(Debug, PartialEq, Eq)]
enum Take {
    Text(String),
    Event,
    Nothing,
}

impl Mark {
    /// `None`: the shortcut is meant for the files. Marked text can only be copied, and what would take something away must
    /// not hit the files instead.
    fn takes(&self, clip: Clip) -> Option<Take> {
        match (self, clip) {
            (Self::None, _) | (_, Clip::Paste) => None,
            (Self::Preview(text), Clip::Copy) => Some(Take::Text(text.clone())),
            (Self::Label, Clip::Copy) => Some(Take::Event),
            (_, Clip::Cut | Clip::Erase) => Some(Take::Nothing),
        }
    }
}

pub fn handle(ui: &Ui, app: &mut App) {
    let ctx = ui.ctx().clone();
    // A dialog, the palette or an open menu has the keyboard for itself.
    let modal = app.chrome.dialogs.is_open() || app.chrome.palette.is_some();
    let text = modal || ctx.text_edit_focused();
    let clips = app.chrome.keys.clipboard(&ctx, text);
    if modal {
        return;
    }
    let menu = app.chrome.menus.is_open() || egui::Popup::is_any_open(&ctx);
    if menu && !text {
        return;
    }
    let reading = !text && app.chrome.side.is_read(&ctx);
    let marked = reading.then(|| app.chrome.side.marked_text()).flatten();
    let has_selection = |l: &mut LabelSelectionState| l.has_selection();
    let label = !text && !reading && ctx.with_plugin(has_selection).unwrap_or(false);
    let mark = match marked {
        Some(text) => Mark::Preview(text),
        None if label => Mark::Label,
        None => Mark::None,
    };
    if mark != Mark::None {
        ctx.input_mut(|i| {
            press(i, NONE, Key::Delete);
            if MAC {
                press(i, CTRL, Key::Backspace);
                press(i, CTRL.plus(ALT), Key::Backspace);
            }
        });
    }
    for clip in clips {
        match mark.takes(clip) {
            Some(Take::Text(text)) => {
                ctx.copy_text(text);
                continue;
            }
            // egui copies the text of its labels itself.
            Some(Take::Event) => {
                ctx.input_mut(|i| i.events.push(Event::Copy));
                continue;
            }
            Some(Take::Nothing) => continue,
            None => {}
        }
        app.push(match clip {
            Clip::Copy => Action::Copy,
            Clip::Cut => Action::Cut,
            Clip::Paste => Action::Paste,
            Clip::Erase => Action::DeletePermanently,
        });
    }
    let table = always(app);
    let mut hits: Vec<Action> = Vec::new();
    let mut palette = false;
    let mut full_screen = None;
    let mut minimize = false;
    ctx.input_mut(|i| {
        hits.extend(
            table
                .into_iter()
                .filter(|(m, k, _)| press(i, *m, *k))
                .map(|(.., a)| a),
        );
        palette = press(i, CTRL, Key::P);
        for (n, key) in DIGITS.into_iter().enumerate() {
            if VIEWS.get(n).is_some_and(|_| press(i, ctrl_shift(), key)) {
                hits.push(Action::SetViewMode(VIEWS[n]));
            } else if press(i, CTRL, key) {
                // Like browsers: 9 is always the last tab.
                let last = app.tabs.len() - 1;
                if n == 8 || n <= last {
                    hits.push(Action::ActivateTab(if n == 8 { last } else { n }));
                }
            }
        }
        if reading && press(i, CTRL, Key::A) {
            app.chrome.side.mark_all();
        }
        if !text {
            hits.extend(
                OUTSIDE_TEXT
                    .iter()
                    .filter(|(m, k, _)| press(i, *m, *k))
                    .map(|(.., a)| a.clone()),
            );
            if MAC {
                let more = OUTSIDE_TEXT_ON_MAC.iter();
                hits.extend(
                    more.filter(|(m, k, _)| press(i, *m, *k))
                        .map(|(.., a)| a.clone()),
                );
            }
            if press(i, ctrl_shift(), Key::C) {
                hits.push(Action::CopyPath);
            }
        }
        if i.pointer.button_pressed(PointerButton::Extra1) {
            hits.push(Action::Back);
        }
        if i.pointer.button_pressed(PointerButton::Extra2) {
            hits.push(Action::Forward);
        }
        if press(i, NONE, Key::F11) || MAC && press(i, CTRL.plus(Modifiers::CTRL), Key::F) {
            full_screen = Some(!i.viewport().fullscreen.unwrap_or(false));
        }
        minimize = MAC && press(i, CTRL, Key::M);
    });
    if let Some(on) = full_screen {
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
    }
    if minimize {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    if palette {
        app.chrome.open_folder_palette = true;
    }
    app.actions.extend(hits);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(
        keys: &mut Keys,
        mods: Modifiers,
        events: Vec<Event>,
        time: f64,
        text: bool,
    ) -> Vec<Clip> {
        let ctx = egui::Context::default();
        let mut out = Vec::new();
        let events = std::iter::once(Event::ModifiersChanged(mods))
            .chain(events)
            .collect();
        let input = egui::RawInput {
            events,
            time: Some(time),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| out = keys.clipboard(ui.ctx(), text))
            .textures_delta
            .clear();
        out
    }

    fn key(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn marked_text_goes_before_files() {
        let text = Mark::Preview("abc".into());
        assert_eq!(text.takes(Clip::Copy), Some(Take::Text("abc".into())));
        assert_eq!(Mark::Label.takes(Clip::Copy), Some(Take::Event));
        for mark in [text, Mark::Label] {
            assert_eq!(mark.takes(Clip::Cut), Some(Take::Nothing));
            assert_eq!(mark.takes(Clip::Erase), Some(Take::Nothing));
            assert_eq!(mark.takes(Clip::Paste), None);
        }
        for clip in [Clip::Copy, Clip::Cut, Clip::Paste, Clip::Erase] {
            assert_eq!(Mark::None.takes(clip), None);
        }
    }

    #[test]
    fn files_only_clipboard_pastes_on_release() {
        let mut k = Keys::default();
        assert!(feed(&mut k, CTRL, vec![], 1.0, false).is_empty());
        assert_eq!(
            feed(&mut k, CTRL, vec![key(Key::V, false, CTRL)], 1.1, false),
            [Clip::Paste]
        );
        // Ctrl released first.
        assert!(feed(&mut k, CTRL, vec![], 5.0, false).is_empty());
        assert_eq!(
            feed(&mut k, NONE, vec![key(Key::V, false, NONE)], 5.1, false),
            [Clip::Paste]
        );
    }

    #[test]
    fn text_clipboard_pastes_once() {
        let mut k = Keys::default();
        assert_eq!(
            feed(&mut k, CTRL, vec![Event::Paste("x".into())], 1.0, false),
            [Clip::Paste]
        );
        assert!(feed(&mut k, CTRL, vec![key(Key::V, false, CTRL)], 1.1, false).is_empty());
    }

    #[test]
    fn typing_v_is_not_a_paste() {
        let mut k = Keys::default();
        assert!(feed(&mut k, NONE, vec![key(Key::V, true, NONE)], 3.0, false).is_empty());
        assert!(feed(&mut k, NONE, vec![key(Key::V, false, NONE)], 3.1, false).is_empty());
        // Released here after the window got the focus.
        assert!(
            feed(
                &mut k,
                CTRL,
                vec![Event::WindowFocused(true), key(Key::V, false, CTRL)],
                9.0,
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn raw_key_events_paste_once() {
        let mut k = Keys::default();
        assert_eq!(
            feed(&mut k, CTRL, vec![key(Key::V, true, CTRL)], 1.0, false),
            [Clip::Paste]
        );
        assert!(feed(&mut k, CTRL, vec![key(Key::V, false, CTRL)], 1.1, false).is_empty());
        assert_eq!(
            feed(&mut k, CTRL, vec![key(Key::C, true, CTRL)], 1.2, false),
            [Clip::Copy]
        );
        // A text field gets the events instead.
        assert!(feed(&mut k, CTRL, vec![key(Key::X, true, CTRL)], 1.3, true).is_empty());
    }

    #[test]
    fn shift_delete_erases() {
        let mut k = Keys::default();
        assert_eq!(
            feed(&mut k, Modifiers::SHIFT, vec![Event::Cut], 1.0, false),
            [Clip::Erase]
        );
        assert_eq!(
            feed(&mut k, CTRL, vec![Event::Cut], 1.1, false),
            [Clip::Cut]
        );
    }
}
