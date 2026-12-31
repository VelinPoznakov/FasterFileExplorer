//! What exactly is going to happen, before anything does.
use super::result::Shown;
use super::{Next, Page, amount, names};
use crate::Action;
use crate::chrome::dialogs::{buttons, focus_if, title};
use crate::chrome::icons::Icon;
use crate::chrome::theme::Theme;
use crate::chrome::widgets::{self, danger_button, plain_button, primary_button};
use crate::chrome::worker::{self, Job};
use crate::state::App;
use eframe::egui::{self, Ui};
use fx_core::CancelToken;
use fx_core::compare::{How, Plan, Side};
use fx_core::format;
use fx_core::i18n::{tr, trf, trn};
use fx_core::ops::OpRequest;
use std::collections::HashSet;
use std::sync::Arc;

pub struct Preview {
    to: Side,
    wanted: Arc<HashSet<u32>>,
    /// How many of them are only on the side that is changed.
    surplus: u64,
    newer: bool,
    mirror: bool,
    /// For which choices it is.
    plan: Option<(How, Plan)>,
    job: Option<(How, Job<Plan>)>,
}

impl Preview {
    pub fn new(shown: &Shown, to: Side) -> Self {
        let wanted = shown.wanted();
        let is_surplus = |&&n: &&u32| shown.all.get(n).state.is_only(to);
        Self {
            to,
            surplus: wanted.iter().filter(is_surplus).count() as u64,
            wanted: Arc::new(wanted.into_iter().collect()),
            newer: false,
            mirror: false,
            plan: None,
            job: None,
        }
    }

    /// Has the plan made for what is ticked now.
    fn pump(&mut self, ctx: &egui::Context, shown: &Shown, bin: u64) {
        let how = How {
            to: self.to,
            newer: self.newer,
            mirror: self.mirror,
            bin,
        };
        if let Some((for_which, job)) = self.job.take() {
            let mut job = Some(job);
            match worker::take(&mut job) {
                Some(plan) => self.plan = Some((for_which, plan)),
                None => self.job = job.map(|job| (for_which, job)),
            }
        }
        let is_known = self.plan.as_ref().is_some_and(|p| p.0 == how)
            || self.job.as_ref().is_some_and(|j| j.0 == how);
        if !is_known {
            let (all, wanted) = (shown.all.clone(), self.wanted.clone());
            let work = move |_: &CancelToken| all.plan(how, |n| wanted.contains(&n));
            self.job = Some((how, Job::spawn(ctx, "compare-plan", work)));
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        app: &mut App,
        t: &Theme,
        fresh: bool,
        shown: &Shown,
    ) -> Next {
        let [left, right] = names(&shown.all);
        let (from, to, place) = match self.to {
            Side::Right => (left, right, shown.places[1]),
            Side::Left => (right, left, shown.places[0]),
        };
        let heading = trf(
            "Copy from \"{from}\" to \"{to}\"",
            &[("from", &from), ("to", &to)],
        );
        title(ui, t, Icon::Copy, t.accent_text, &heading);
        widgets::dim(
            ui,
            t,
            trf("Only \"{folder}\" is changed.", &[("folder", &to)]),
        );
        ui.add_space(8.0);
        self.pump(ui.ctx(), shown, place.bin);
        // While another one is computed, the last one stays, but cannot be carried out.
        let Some((how, plan)) = &self.plan else {
            widgets::spinner(ui, t);
            let back = buttons(ui, |ui| plain_button(ui, tr("Back"), true));
            focus_if(fresh, &back);
            return match back.clicked() {
                true => Next::Go(Page::Result),
                false => Next::Stay,
            };
        };
        let is_current = (how.newer, how.mirror) == (self.newer, self.mirror);
        let has_bin = place.bin > 0;
        summary(ui, t, plan);
        ui.add_space(6.0);
        if plan.newer > 0 {
            widgets::check(
                ui,
                t,
                &mut self.newer,
                &trn(
                    plan.newer,
                    "Also replace {n} file that is newer, or maybe newer",
                    "Also replace {n} files that are newer, or maybe newer",
                    &[],
                ),
            );
        }
        if self.surplus > 0 {
            if plan.can_mirror {
                widgets::check(
                    ui,
                    t,
                    &mut self.mirror,
                    &trf(
                        "Also move to the Recycle Bin what is only in \"{folder}\" ({n})",
                        &[("folder", &to), ("n", &format::count(self.surplus))],
                    ),
                );
            } else {
                let folder = [("folder", &to as &dyn std::fmt::Display)];
                let text = if has_bin {
                    trf(
                        "What is only in \"{folder}\" stays, because all of this may be too much for the Recycle Bin.",
                        &folder,
                    )
                } else {
                    trf(
                        "What is only in \"{folder}\" stays, because this drive has no Recycle Bin.",
                        &folder,
                    )
                };
                widgets::dim(ui, t, text);
            }
        }
        recycled(ui, t, plan, shown, self.to);
        notes(ui, t, plan, place.free);

        let ready = is_current && !plan.is_empty();
        let is_risky = plan.recycled.rows > 0 || (plan.replaced.rows > 0 && !plan.fits_bin);
        let (ok, back) = buttons(ui, |ui| {
            let back = plain_button(ui, tr("Back"), true);
            let ok = if plan.recycled.rows > 0 {
                danger_button(ui, t, tr("Copy and move to the Recycle Bin"), ready)
            } else if is_risky {
                danger_button(ui, t, tr("Copy and replace"), ready)
            } else {
                primary_button(ui, t, tr("Copy"), ready)
            };
            (ok, back)
        });
        focus_if(fresh, &back);
        if ready && ok.clicked() {
            app.push(Action::RunOp {
                label: trf("Copy differences to {folder}", &[("folder", &to)]),
                request: OpRequest::Sync(Box::new(plan.sync.clone())),
            });
            return Next::Close;
        }
        if back.clicked() {
            Next::Go(Page::Result)
        } else {
            Next::Stay
        }
    }
}

fn summary(ui: &mut Ui, t: &Theme, plan: &Plan) {
    if plan.is_empty() {
        ui.label(tr("There is nothing to copy in this direction."));
        return;
    }
    egui::Frame::new()
        .fill(t.field)
        .corner_radius(t.radius())
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (what, part) in [
                (tr("Copied:"), &plan.copied),
                (tr("Replaced:"), &plan.replaced),
                (tr("Moved to the Recycle Bin:"), &plan.recycled),
            ] {
                if part.rows == 0 {
                    continue;
                }
                ui.horizontal_wrapped(|ui| {
                    widgets::dim(ui, t, what);
                    ui.strong(amount(part.files, part.folders, part.bytes));
                });
            }
        });
    if plan.replaced.rows == 0 {
        return;
    }
    ui.add_space(4.0);
    if plan.sync.keep_old {
        widgets::dim(
            ui,
            t,
            tr("The old versions of replaced files go to the Recycle Bin."),
        );
    }
    if !plan.fits_bin {
        let text = if plan.sync.keep_old {
            tr(
                "This may be too much for the Recycle Bin. Windows may then delete the oldest things in it for good, among them old versions of these files.",
            )
        } else {
            tr(
                "This drive has no Recycle Bin. The old versions of replaced files cannot be brought back.",
            )
        };
        ui.label(egui::RichText::new(text).color(t.danger));
    }
}

/// Everything that is to disappear.
fn recycled(ui: &mut Ui, t: &Theme, plan: &Plan, shown: &Shown, side: Side) {
    const ROW: f32 = 20.0;
    let rows = &plan.recycled_rows;
    if rows.is_empty() {
        return;
    }
    widgets::section(ui, t, tr("These go to the Recycle Bin"));
    let height = (ui.ctx().content_rect().height() - 460.0).clamp(ROW * 2.0, 160.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show_rows(ui, ROW, rows.len(), |ui, range| {
            for &n in &rows[range] {
                let path = shown.all.relative(n, side).display().to_string();
                ui.add(egui::Label::new(path).truncate());
            }
        });
}

fn notes(ui: &mut Ui, t: &Theme, plan: &Plan, free: Option<u64>) {
    if plan.not_compared > 0 {
        widgets::dim(
            ui,
            t,
            trn(
                plan.not_compared,
                "{n} item that cannot be compared is left alone.",
                "{n} items that cannot be compared are left alone.",
                &[],
            ),
        );
    }
    if plan.online > 0 {
        widgets::dim(
            ui,
            t,
            trn(
                plan.online,
                "{n} item is left alone, because it is only in the cloud.",
                "{n} items are left alone, because they are only in the cloud.",
                &[],
            ),
        );
    }
    if plan.kept > 0 {
        widgets::dim(
            ui,
            t,
            trn(
                plan.kept,
                "{n} folder stays, because something in it could not be compared.",
                "{n} folders stay, because something in them could not be compared.",
                &[],
            ),
        );
    }
    if let Some(free) = free
        && plan.sync.bytes > free
    {
        let text = trf(
            "There may not be enough space: {needed} are needed, {free} are free.",
            &[
                ("needed", &format::size(plan.sync.bytes)),
                ("free", &format::size(free)),
            ],
        );
        ui.label(egui::RichText::new(text).color(t.danger));
    }
}
