//! The question before the Trash of macOS is emptied. macOS shows it only to programs that the user trusts, so it is looked at
//! first. Exactly what is counted here is deleted; if that is not possible, the Finder has to do it.
use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, danger_button, plain_button, primary_button};
use super::worker::{Job, Poll};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Ui};
use fx_core::format;
use fx_core::i18n::{tr, tr_msg, trn};
use fx_core::ops::OpRequest;
use fx_shell::ops::Trash;

pub struct EmptyTrash {
    job: Option<Job<Result<Trash, String>>>,
    found: Option<Result<Trash, String>>,
}

impl EmptyTrash {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            job: Some(Job::spawn(ctx, "trash", fx_shell::ops::list_trash)),
            found: None,
        }
    }

    fn pump(&mut self) {
        let result = match self.job.as_ref().map(Job::poll) {
            Some(Poll::Ready(found)) => found,
            Some(Poll::Lost) => Err(tr("The Recycle Bin could not be looked at.").into()),
            _ => return,
        };
        self.job = None;
        self.found = Some(result);
    }
}

/// Shows the Trash there.
pub fn in_finder() -> Action {
    Action::OpenInExplorer("shell:RecycleBinFolder".into())
}

impl Tool for EmptyTrash {
    fn width(&self) -> f32 {
        460.0
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        self.pump();
        title(ui, t, Icon::Warning, t.danger, tr("Empty the Recycle Bin?"));
        match &self.found {
            None => {
                ui.horizontal(|ui| {
                    widgets::spinner(ui, t);
                    widgets::dim(ui, t, tr("Looking at what is in there..."));
                });
            }
            Some(Err(e)) => {
                ui.label(tr_msg(e));
            }
            Some(Ok(trash)) if trash.items.is_empty() => {
                ui.label(tr("The Recycle Bin is empty."));
            }
            Some(Ok(trash)) => {
                ui.label(trn(
                    trash.items.len() as u64,
                    "One item ({size}) will be deleted permanently.",
                    "{n} items ({size}) will be deleted permanently.",
                    &[("size", &format::size(trash.bytes))],
                ));
                ui.label(egui::RichText::new(tr("This cannot be undone.")).color(t.danger));
            }
        }
        if matches!(self.found, Some(Ok(_))) {
            ui.add_space(4.0);
            widgets::dim(
                ui,
                t,
                tr(
                    "Items deleted on other drives or in iCloud Drive are not included. The Finder shows and empties them as well.",
                ),
            );
        }
        let full = matches!(&self.found, Some(Ok(trash)) if !trash.items.is_empty());
        let (cancel, finder, empty) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            let failed = matches!(self.found, Some(Err(_)));
            let finder = failed.then(|| primary_button(ui, t, tr("Open in the Finder"), true));
            // Only once it is known what will be lost.
            let empty = (!failed).then(|| danger_button(ui, t, tr("Empty Recycle Bin"), full));
            (cancel, finder, empty)
        });
        if fresh {
            cancel.request_focus();
        }
        if finder.is_some_and(|b| b.clicked()) {
            app.push(in_finder());
            return true;
        }
        if empty.is_some_and(|b| b.clicked())
            && let Some(Ok(trash)) = self.found.take()
        {
            app.push(Action::RunOp {
                label: tr("Empty Recycle Bin").into(),
                request: OpRequest::EmptyTrash {
                    items: trash.items,
                    listed: trash.listed,
                },
            });
            return true;
        }
        cancel.clicked()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tools::testing::show;
    use super::*;
    use egui_kittest::kittest::{NodeT, Queryable};
    use fx_core::ops::TrashItem;
    use std::time::SystemTime;

    fn found(found: Result<Trash, String>) -> EmptyTrash {
        EmptyTrash {
            job: None,
            found: Some(found),
        }
    }

    fn trash(count: u64) -> Trash {
        let item = |number| TrashItem {
            path: format!("/none/{number}").into(),
            number,
        };
        Trash {
            items: (0..count).map(item).collect(),
            bytes: 2048,
            listed: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn exactly_what_was_counted_is_deleted() {
        let mut ui = show(found(Ok(trash(3))));
        assert!(ui.get_by_label("Cancel").is_focused());
        ui.get_by_label_contains("3 items (2.00 KB) will be deleted permanently.");
        ui.get_by_label("This cannot be undone.");
        ui.get_by_label(tr("Empty Recycle Bin")).click();
        ui.run_steps(3);
        assert!(ui.state().closed);
        let [Action::RunOp { request, .. }] = ui.state().actions() else {
            panic!("{:?}", ui.state().actions());
        };
        let Trash { items, listed, .. } = trash(3);
        assert_eq!(*request, OpRequest::EmptyTrash { items, listed });
    }

    #[test]
    fn nothing_is_deleted_without_a_count() {
        for (tool, text) in [
            (found(Ok(trash(0))), "The Recycle Bin is empty."),
            (
                EmptyTrash {
                    job: None,
                    found: None,
                },
                "Looking at what is in there...",
            ),
        ] {
            let mut ui = show(tool);
            ui.get_by_label(tr(text));
            let button = ui.get_by_label(tr("Empty Recycle Bin"));
            assert!(button.accesskit_node().is_disabled());
            button.click();
            ui.run_steps(3);
            assert!(!ui.state().closed && ui.state().actions().is_empty());
        }
    }

    #[test]
    fn without_access_only_the_finder_is_offered() {
        let mut ui = show(found(Err("No access.".into())));
        ui.get_by_label("No access.");
        assert!(ui.query_by_label(tr("Empty Recycle Bin")).is_none());
        assert!(ui.get_by_label("Cancel").is_focused());
        ui.get_by_label("Open in the Finder").click();
        ui.run_steps(3);
        assert!(ui.state().closed);
        assert!(matches!(
            ui.state().actions(),
            [Action::OpenInExplorer(target)] if target == "shell:RecycleBinFolder"
        ));
    }
}
