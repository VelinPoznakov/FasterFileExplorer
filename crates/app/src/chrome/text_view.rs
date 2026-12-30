//! Text to read, mark and copy, however long it is: only the visible lines are laid out.
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, MenuItem};
use eframe::egui::accesskit::Role;
use eframe::egui::text::CCursor;
use eframe::egui::{
    self, EventFilter, FontId, Galley, Id, Key, Modifiers, PointerButton, Pos2, Rect, Response,
    Sense, TextStyle, Ui, pos2, vec2,
};
use fx_core::i18n::tr;
use fx_core::text::LINE_END;
use std::sync::Arc;

/// Very long lines are shown cut: laying them out would stall the UI and nobody reads them here. They are copied whole.
const MAX_LINE: usize = 1000;

/// Line, and number of characters before the cursor.
type Cursor = (usize, usize);

/// What is marked; it may run backwards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marked {
    anchor: Cursor,
    head: Cursor,
}

impl Marked {
    pub fn all(lines: &[String]) -> Self {
        Self {
            anchor: (0, 0),
            head: end(lines, lines.len().saturating_sub(1)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    fn range(&self) -> (Cursor, Cursor) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    /// The marked text as it is in the file, with the line ends of the system.
    pub fn text(&self, lines: &[String]) -> String {
        let (from, to) = self.range();
        let mut out = String::new();
        for (n, line) in lines.iter().enumerate().take(to.0 + 1).skip(from.0) {
            let at = |chars: usize| {
                line.char_indices()
                    .nth(chars)
                    .map_or(line.len(), |(i, _)| i)
            };
            let start = if n == from.0 { at(from.1) } else { 0 };
            let stop = if n == to.0 { at(to.1) } else { line.len() };
            out.push_str(&line[start..stop.max(start)]);
            if n < to.0 && n + 1 < lines.len() {
                out.push_str(LINE_END);
            }
        }
        out
    }
}

/// Behind the last character of a line.
fn end(lines: &[String], line: usize) -> Cursor {
    (line, lines.get(line).map_or(0, |l| l.chars().count()))
}

/// The word, the spaces or the sign at a cursor.
fn word(lines: &[String], (line, at): Cursor) -> Marked {
    let chars: Vec<char> = lines
        .get(line)
        .map(|l| l.chars().collect())
        .unwrap_or_default();
    let kind = |c: &char| match c {
        c if c.is_alphanumeric() || *c == '_' => 0,
        c if c.is_whitespace() => 1,
        _ => 2,
    };
    let Some(here) = chars.get(at.min(chars.len().saturating_sub(1))).map(kind) else {
        return Marked::default();
    };
    let at = at.min(chars.len() - 1);
    let before = chars[..at].iter().rev().take_while(|c| kind(c) == here);
    let after = chars[at..].iter().take_while(|c| kind(c) == here);
    Marked {
        anchor: (line, at - before.count()),
        head: (line, at + after.count()),
    }
}

/// The whole line with its end.
fn whole_line(lines: &[String], line: usize) -> Marked {
    let head = match line + 1 < lines.len() {
        true => (line + 1, 0),
        false => end(lines, line),
    };
    Marked {
        anchor: (line, 0),
        head,
    }
}

fn galley(ui: &Ui, t: &Theme, font: &FontId, line: &str) -> Arc<Galley> {
    let shown = match line.char_indices().nth(MAX_LINE) {
        Some((i, _)) if line.len() > MAX_LINE => format!("{}…", &line[..i]),
        _ => line.to_owned(),
    };
    ui.painter().layout_no_wrap(shown, font.clone(), t.text)
}

pub fn id() -> Id {
    Id::unique("preview-text")
}

/// Fills the rest of `ui`. `name`: what it is, for screen readers.
pub fn show(ui: &mut Ui, t: &Theme, name: &str, lines: &[String], marked: &mut Marked) {
    let font = TextStyle::Monospace.resolve(ui.style());
    let row = ui.text_style_height(&TextStyle::Monospace) + 2.0;
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let gutter = widgets::text_width(ui, &"0".repeat(digits), font.clone()) + 12.0;
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::both()
        .id_salt("text-preview")
        .auto_shrink([false, false])
        .show_rows(ui, row, lines.len(), |ui, range| {
            let top = ui.max_rect().left_top();
            let first = range.start;
            // A finger scrolls.
            let sense = match ui.input(|i| i.any_touches()) {
                true => Sense::click(),
                false => Sense::click_and_drag(),
            };
            let resp = ui.interact(ui.clip_rect(), id(), sense);
            let cursor = |ui: &Ui, at: Pos2| -> Cursor {
                let n = ((at.y - top.y) / row).floor() + first as f32;
                if n < 0.0 || lines.is_empty() {
                    return (0, 0);
                }
                let n = n as usize;
                let Some(line) = lines.get(n) else {
                    return end(lines, lines.len() - 1);
                };
                let x = at.x - top.x - gutter;
                let at = galley(ui, t, &font, line).cursor_from_pos(vec2(x, row / 2.0));
                match at.index.0 {
                    // Behind the cut is the whole rest.
                    i if i > MAX_LINE => end(lines, n),
                    i => (n, i),
                }
            };
            pointer(ui, &resp, lines, marked, cursor);
            keyboard(ui, &resp, row);
            menu(t, &resp, lines, marked);
            widgets::describe(&resp, Role::Document, name);
            let (from, to) = marked.range();
            for n in range {
                let galley = galley(ui, t, &font, &lines[n]);
                let size = vec2(gutter + galley.size().x, row);
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let left = rect.left() + gutter;
                if from != to && (from.0..=to.0).contains(&n) {
                    let x =
                        |chars: usize| left + galley.pos_from_cursor(CCursor::new(chars)).left();
                    let start = if n == from.0 { x(from.1) } else { left };
                    // The end of the line is marked as well.
                    let stop = if n == to.0 {
                        x(to.1)
                    } else {
                        left + galley.size().x + 5.0
                    };
                    let color = ui.visuals().selection.bg_fill;
                    let mark = Rect::from_x_y_ranges(start..=stop, rect.y_range());
                    ui.painter().rect_filled(mark, 0.0, color);
                }
                ui.painter().text(
                    pos2(left - 10.0, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    n + 1,
                    font.clone(),
                    t.text_dim,
                );
                ui.painter().galley(pos2(left, rect.top()), galley, t.text);
            }
        });
}

fn pointer(
    ui: &Ui,
    resp: &Response,
    lines: &[String],
    marked: &mut Marked,
    cursor: impl Fn(&Ui, Pos2) -> Cursor,
) {
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }
    if resp.clicked_elsewhere() && resp.has_focus() && !egui::Popup::is_any_open(ui.ctx()) {
        resp.surrender_focus();
        *marked = Marked::default();
    }
    let Some(at) = ui.input(|i| i.pointer.interact_pos()) else {
        return;
    };
    let (pressed, shift) = ui.input(|i| (i.pointer.primary_pressed(), i.modifiers.shift));
    if pressed && resp.is_pointer_button_down_on() {
        resp.request_focus();
        marked.head = cursor(ui, at);
        if !shift {
            marked.anchor = marked.head;
        }
    } else if resp.dragged_by(PointerButton::Primary) {
        marked.head = cursor(ui, at);
        // Beyond the edge the text moves along.
        let area = resp.rect;
        let beyond = |v: f32, low: f32, high: f32| (low - v).max(0.0) - (v - high).max(0.0);
        let by = vec2(
            beyond(at.x, area.left(), area.right()),
            beyond(at.y, area.top(), area.bottom()),
        );
        if by != egui::Vec2::ZERO {
            let step = by.clamp(vec2(-40.0, -40.0), vec2(40.0, 40.0));
            ui.scroll_with_delta_animation(step, egui::style::ScrollAnimation::none());
            ui.ctx().request_repaint();
        }
    }
    if resp.triple_clicked() {
        *marked = whole_line(lines, cursor(ui, at).0);
    } else if resp.double_clicked() {
        *marked = word(lines, cursor(ui, at));
    }
}

fn keyboard(ui: &Ui, resp: &Response, row: f32) {
    if !resp.has_focus() {
        return;
    }
    // Arrows scroll instead of moving the focus.
    let filter = EventFilter {
        horizontal_arrows: true,
        vertical_arrows: true,
        ..Default::default()
    };
    ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, filter));
    let page = (resp.rect.height() - row).max(row);
    let far = 1e9;
    let steps = [
        (Key::ArrowUp, vec2(0.0, row)),
        (Key::ArrowDown, vec2(0.0, -row)),
        (Key::ArrowLeft, vec2(3.0 * row, 0.0)),
        (Key::ArrowRight, vec2(-3.0 * row, 0.0)),
        (Key::PageUp, vec2(0.0, page)),
        (Key::PageDown, vec2(0.0, -page)),
        (Key::Home, vec2(0.0, far)),
        (Key::End, vec2(0.0, -far)),
    ];
    for (key, by) in steps {
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
            ui.scroll_with_delta_animation(by, egui::style::ScrollAnimation::none());
        }
    }
}

fn menu(t: &Theme, resp: &Response, lines: &[String], marked: &mut Marked) {
    if resp.secondary_clicked() {
        resp.request_focus();
    }
    widgets::context_menu(resp, |ui| {
        let copy = MenuItem::new(Icon::Copy, tr("Copy")).shortcut("Ctrl+C");
        if copy.enabled(!marked.is_empty()).show(ui, t).clicked() {
            ui.ctx().copy_text(marked.text(lines));
            resp.request_focus();
        }
        let all = MenuItem::new(Icon::SelectAll, tr("Select all")).shortcut("Ctrl+A");
        if all.show(ui, t).clicked() {
            *marked = Marked::all(lines);
            resp.request_focus();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines() -> Vec<String> {
        ["let naïve = 1;", "", "\tЮжен вятър"]
            .map(String::from)
            .to_vec()
    }

    #[test]
    fn marked_text_is_copied_as_it_is_in_the_file() {
        let lines = lines();
        let text = |anchor, head| Marked { anchor, head }.text(&lines);
        assert_eq!(text((0, 4), (0, 9)), "naïve");
        assert_eq!(text((0, 9), (0, 4)), "naïve", "backwards");
        assert_eq!(
            text((0, 12), (2, 5)),
            format!("1;{LINE_END}{LINE_END}\tЮжен")
        );
        assert_eq!(text((1, 0), (1, 0)), "");
        assert_eq!(Marked::all(&lines).text(&lines), lines.join(LINE_END));
        assert_eq!(Marked::all(&[]).text(&[]), "");
        // Never beyond the end, whatever is asked for.
        assert_eq!(text((2, 90), (7, 90)), "");
    }

    #[test]
    fn double_and_triple_clicks() {
        let lines = lines();
        let of = |at| word(&lines, at).text(&lines);
        assert_eq!(of((0, 6)), "naïve");
        assert_eq!(of((0, 13)), ";");
        assert_eq!(of((0, 99)), ";");
        assert_eq!(of((1, 0)), "");
        assert_eq!(of((2, 2)), "Южен");
        assert_eq!(
            whole_line(&lines, 0).text(&lines),
            format!("let naïve = 1;{LINE_END}")
        );
        assert_eq!(whole_line(&lines, 2).text(&lines), "\tЮжен вятър");
    }
}
