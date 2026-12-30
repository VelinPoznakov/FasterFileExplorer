//! Renaming several items at once, with a live preview.
use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, plain_button, primary_button};
use super::worker::{Job, Poll};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Key, Modifiers, TextEdit, Ui, vec2};
use fx_core::i18n::{tr, trf, trn};
use fx_core::ops::OpRequest;
use fx_core::rename::{BulkItem, BulkPreview, BulkRule, CaseMode, plan_bulk, sequence};
use fx_core::text::name_key;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Numbered,
    Replace,
    Template,
    Case,
}

/// Comparison keys of the names of everything in each folder concerned, except the items being renamed.
type Taken = HashMap<PathBuf, HashSet<String>>;

struct Plan {
    rule: BulkRule,
    names: Names,
}

/// Everything about the new names that takes a while with many items.
struct Names {
    previews: Vec<BulkPreview>,
    problems: usize,
    changed: usize,
    /// What has to be done, in order. Empty if there are problems.
    renames: Vec<(PathBuf, String)>,
}

impl Names {
    /// WORKER.
    fn new(previews: Vec<BulkPreview>) -> Self {
        let is_changed = |p: &&BulkPreview| {
            let old = p.path.file_name();
            old.is_none_or(|n| n.to_string_lossy() != p.new_name)
        };
        let problems = previews.iter().filter(|p| p.problem.is_some()).count();
        let renames = if problems == 0 {
            sequence(&previews)
        } else {
            Vec::new()
        };
        Self {
            problems,
            changed: previews.iter().filter(is_changed).count(),
            renames,
            previews,
        }
    }
}

pub struct BulkRename {
    items: Arc<Vec<BulkItem>>,
    mode: Mode,
    base: String,
    template: String,
    start: u32,
    find: String,
    replace: String,
    case_sensitive: bool,
    include_ext: bool,
    case: CaseMode,
    taken: Option<Arc<Result<Taken, String>>>,
    taken_job: Option<Job<Result<Taken, String>>>,
    plan: Option<Plan>,
    plan_job: Option<(BulkRule, Job<Names>)>,
}

/// WORKER.
fn read_taken(items: &[BulkItem]) -> Result<Taken, String> {
    let mut own: HashMap<&Path, HashSet<String>> = HashMap::new();
    for item in items {
        if let (Some(dir), Some(name)) = (item.path.parent(), item.path.file_name()) {
            own.entry(dir)
                .or_default()
                .insert(name_key(&name.to_string_lossy()));
        }
    }
    own.into_iter()
        .map(|(dir, own)| {
            let list = fx_fs::list::read_all(dir).map_err(|e| {
                trf(
                    "Cannot check {folder}: {error}",
                    &[("folder", &dir.display()), ("error", &e)],
                )
            })?;
            let names = list
                .into_iter()
                .map(|e| name_key(&e.name))
                .filter(|n| !own.contains(n))
                .collect();
            Ok((dir.to_path_buf(), names))
        })
        .collect()
}

impl BulkRename {
    /// For the selected items of the active pane, in view order. `None` when nothing can be renamed.
    pub fn new(app: &App) -> Option<Self> {
        let pane = app.pane();
        if !matches!(
            pane.location(),
            fx_core::Location::Folder(_) | fx_core::Location::Search { .. }
        ) {
            return None;
        }
        let items: Vec<BulkItem> = pane
            .view
            .order
            .iter()
            .filter(|&&i| pane.selection.contains(i))
            .filter_map(|&i| {
                let e = pane.entries.get(i as usize)?;
                Some(BulkItem {
                    path: pane.path_of(i)?,
                    is_dir: e.is_dir(),
                    modified: e.modified,
                })
            })
            .collect();
        let first = items.first()?;
        let name = first.path.file_name()?.to_string_lossy().into_owned();
        let base = name[fx_core::rename::stem_range(&name, first.is_dir)].to_owned();
        let items = Arc::new(items);
        let for_job = Arc::clone(&items);
        Some(Self {
            items,
            mode: Mode::Numbered,
            base,
            template: "{name} {n:2}".into(),
            start: 1,
            find: String::new(),
            replace: String::new(),
            case_sensitive: false,
            include_ext: false,
            case: CaseMode::Lower,
            taken: None,
            taken_job: Some(Job::spawn(&app.ctx, "bulk-names", move |_| {
                read_taken(&for_job)
            })),
            plan: None,
            plan_job: None,
        })
    }

    fn rule(&self) -> BulkRule {
        match self.mode {
            Mode::Numbered => BulkRule::Numbered {
                base: self.base.trim().to_owned(),
            },
            Mode::Template => BulkRule::Template {
                template: self.template.clone(),
                start: self.start,
            },
            Mode::Replace => BulkRule::FindReplace {
                find: self.find.clone(),
                replace: self.replace.clone(),
                case_sensitive: self.case_sensitive,
                include_ext: self.include_ext,
            },
            Mode::Case => BulkRule::Case { mode: self.case },
        }
    }

    fn pump(&mut self, ctx: &egui::Context) {
        match self.taken_job.as_ref().map(Job::poll) {
            Some(Poll::Ready(t)) => {
                self.taken = Some(Arc::new(t));
                self.taken_job = None;
            }
            Some(Poll::Lost) => {
                self.taken = Some(Arc::new(Err(tr("The folder could not be checked.").into())));
                self.taken_job = None;
            }
            _ => {}
        }
        let done = match &self.plan_job {
            Some((rule, job)) => match job.poll() {
                Poll::Ready(names) => Some(Some(Plan {
                    rule: rule.clone(),
                    names,
                })),
                Poll::Lost => Some(None),
                Poll::Pending => None,
            },
            None => None,
        };
        if let Some(plan) = done {
            self.plan_job = None;
            self.plan = plan.or(self.plan.take());
        }
        let Some(taken) = self.taken.clone().filter(|t| t.is_ok()) else {
            return;
        };
        let rule = self.rule();
        let known = self.plan.as_ref().is_some_and(|p| p.rule == rule)
            || self.plan_job.as_ref().is_some_and(|(r, _)| *r == rule);
        if !known {
            let items = Arc::clone(&self.items);
            let wanted = rule.clone();
            let offset = fx_shell::system::utc_offset_secs();
            self.plan_job = Some((
                wanted,
                Job::spawn(ctx, "bulk-plan", move |_| {
                    let exists = |dir: &Path, name: &str| match &*taken {
                        Ok(t) => t
                            .get(dir)
                            .is_some_and(|names| names.contains(&name_key(name))),
                        Err(_) => true,
                    };
                    Names::new(plan_bulk(&items, &rule, offset, &exists))
                }),
            ));
        }
    }

    /// The plan for exactly what is typed now.
    fn current(&self) -> Option<&Plan> {
        let rule = self.rule();
        self.plan.as_ref().filter(|p| p.rule == rule)
    }

    fn renames(&self) -> &[(PathBuf, String)] {
        self.current().map_or(&[], |p| &p.names.renames)
    }

    /// Returns true when the dialog is done.
    pub fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        self.pump(ui.ctx());
        let n = self.items.len();
        title(
            ui,
            t,
            Icon::Rename,
            t.accent_text,
            &trn(n as u64, "Rename {n} item", "Rename {n} items", &[]),
        );
        ui.horizontal_wrapped(|ui| {
            for (text, mode) in [
                (tr("Name and number"), Mode::Numbered),
                (tr("Find and replace"), Mode::Replace),
                (tr("Pattern"), Mode::Template),
                (tr("Upper/lower case"), Mode::Case),
            ] {
                ui.selectable_value(&mut self.mode, mode, text);
            }
        });
        ui.add_space(6.0);
        self.fields(ui, t, fresh);
        ui.add_space(8.0);
        self.preview(ui, t);

        let ready = !self.renames().is_empty();
        let (ok, cancel) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            (primary_button(ui, t, tr("Rename"), ready), cancel)
        });
        let enter =
            !cancel.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if ready && (ok.clicked() || enter) {
            let renames = self.renames().to_vec();
            let label = trn(
                renames.len() as u64,
                "Rename {n} item",
                "Rename {n} items",
                &[],
            );
            app.push(Action::RunOp {
                label,
                request: OpRequest::Rename { renames },
            });
            return true;
        }
        cancel.clicked()
    }

    fn fields(&mut self, ui: &mut Ui, t: &Theme, fresh: bool) {
        let field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str| {
            ui.horizontal(|ui| {
                ui.add_sized(vec2(80.0, 24.0), egui::Label::new(label));
                let width = (ui.available_width() - 4.0).clamp(60.0, 420.0);
                let resp = ui.add(
                    TextEdit::singleline(text)
                        .id_salt(label)
                        .desired_width(width)
                        .hint_text(hint),
                );
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::TextInput, true, label)
                });
                resp
            })
            .inner
        };
        match self.mode {
            Mode::Numbered => {
                let resp = field(ui, tr("New name"), &mut self.base, tr("Holiday"));
                if fresh {
                    resp.request_focus();
                    let all = egui::text::CCursorRange::select_all_str(&self.base);
                    let mut state = TextEdit::load_state(ui.ctx(), resp.id).unwrap_or_default();
                    state.cursor.set_char_range(Some(all));
                    TextEdit::store_state(ui.ctx(), resp.id, state);
                }
                widgets::dim(ui, t, tr("Numbers are added: name (1), name (2)..."));
            }
            Mode::Replace => {
                field(ui, tr("Find"), &mut self.find, tr("Text to look for"));
                field(
                    ui,
                    tr("Replace with"),
                    &mut self.replace,
                    tr("Nothing: remove it"),
                );
                ui.horizontal_wrapped(|ui| {
                    widgets::check(ui, t, &mut self.case_sensitive, tr("Match case"));
                    widgets::check(ui, t, &mut self.include_ext, tr("Include the extension"));
                });
            }
            Mode::Template => {
                field(ui, tr("Pattern"), &mut self.template, "{name} {n:3}");
                ui.horizontal(|ui| {
                    ui.add_sized(vec2(80.0, 24.0), egui::Label::new(tr("Start at")));
                    ui.add(egui::DragValue::new(&mut self.start).range(0..=999_999));
                });
                ui.horizontal_wrapped(|ui| {
                    for (token, tip) in [
                        ("{name}", tr("Current name without extension")),
                        ("{n}", tr("Number")),
                        ("{n:3}", tr("Number with three digits")),
                        ("{date}", tr("Date modified")),
                        ("{ext}", tr("Extension")),
                    ] {
                        if widgets::chip(ui, t, token, tip).clicked() {
                            self.template.push_str(token);
                        }
                    }
                });
            }
            Mode::Case => {
                ui.horizontal_wrapped(|ui| {
                    for (text, mode) in [
                        (tr("lower case"), CaseMode::Lower),
                        (tr("UPPER CASE"), CaseMode::Upper),
                        (tr("Title Case"), CaseMode::Title),
                    ] {
                        widgets::radio(ui, t, &mut self.case, mode, text);
                    }
                });
            }
        }
    }

    fn preview(&self, ui: &mut Ui, t: &Theme) {
        if let Some(Err(e)) = self.taken.as_deref() {
            ui.label(egui::RichText::new(e.as_str()).color(t.danger));
            return;
        }
        // Keep showing the previous plan while a new one is computed: no flicker while typing.
        let height = (ui.ctx().content_rect().height() - 380.0).clamp(60.0, 320.0);
        let row = 22.0;
        let Some(plan) = &self.plan else {
            // Same size as the finished list, so that nothing moves under the pointer when it arrives.
            widgets::dim(ui, t, tr("Checking names..."));
            egui::Frame::new()
                .fill(t.field)
                .corner_radius(t.radius())
                .inner_margin(6)
                .show(ui, |ui| {
                    let rows = self.items.len() as f32 * row;
                    ui.allocate_space(vec2(ui.available_width(), rows.min(height)));
                });
            return;
        };
        let Names {
            previews,
            problems,
            changed,
            ..
        } = &plan.names;
        if *problems > 0 {
            let text = trn(
                *problems as u64,
                "{n} name has a problem",
                "{n} names have problems",
                &[],
            );
            ui.label(egui::RichText::new(text).color(t.danger));
        } else {
            widgets::dim(
                ui,
                t,
                trn(
                    *changed as u64,
                    "{n} name will change",
                    "{n} names will change",
                    &[],
                ),
            );
        }
        egui::Frame::new()
            .fill(t.field)
            .corner_radius(t.radius())
            .inner_margin(6)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .min_scrolled_height(height)
                    .auto_shrink([false, true])
                    .show_rows(ui, row, previews.len(), |ui, range| {
                        for p in &previews[range] {
                            let (rect, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), row),
                                egui::Sense::hover(),
                            );
                            let half = rect.width() / 2.0;
                            let old = p
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let font = widgets::body(ui);
                            widgets::line(
                                ui,
                                rect.left_center(),
                                &old,
                                font.clone(),
                                t.text_dim,
                                half - 12.0,
                            );
                            let color = if p.problem.is_some() {
                                t.danger
                            } else {
                                t.text
                            };
                            let text = match &p.problem {
                                Some(problem) => format!("{}  ({problem})", p.new_name),
                                None => p.new_name.clone(),
                            };
                            widgets::line(
                                ui,
                                rect.left_center() + vec2(half, 0.0),
                                &text,
                                font,
                                color,
                                half - 4.0,
                            );
                            widgets::describe(
                                &resp,
                                egui::accesskit::Role::Label,
                                &trf("{old} becomes {new}", &[("old", &old), ("new", &text)]),
                            );
                        }
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taken_names_exclude_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["A.txt", "b.txt", "Other.TXT"] {
            std::fs::write(dir.path().join(n), "").unwrap();
        }
        let item = |n: &str| BulkItem {
            path: dir.path().join(n),
            is_dir: false,
            modified: 0,
        };
        let taken = read_taken(&[item("A.txt"), item("b.txt")]).unwrap();
        assert_eq!(taken[dir.path()], HashSet::from([name_key("other.txt")]));
        assert!(
            read_taken(&[BulkItem {
                path: dir.path().join("gone\\x"),
                is_dir: false,
                modified: 0
            }])
            .is_err()
        );
    }
}
