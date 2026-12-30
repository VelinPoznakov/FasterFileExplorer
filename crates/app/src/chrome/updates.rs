//! Automatic updates: their section in the settings, the daily check and the messages about it. The work itself is done by
//! `fx_update`, on a thread of its own.
use super::theme::Theme;
use super::widgets::{self, plain_button};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Ui};
use fx_core::format;
use fx_core::i18n::{tr, tr_msg, trf};
use fx_update::{ByHand, Inactive, Notice, Obstacle, Outcome, Status, Updater, Version};
use std::fmt::Display;

/// Where new versions can be downloaded by hand. Opened in the browser, and only by a click.
const DOWNLOAD_PAGE: &str = "https://velinpoznakov.github.io/FasterFileExplorer/#download";
const RELEASES: &str = "https://github.com/VelinPoznakov/FasterFileExplorer/releases";

#[derive(Default)]
pub struct Updates {
    /// Number of the first frame, until a later one shows that it has reached the screen.
    first_frame: Option<u64>,
    drawn: bool,
    /// `None` in tests and until the window has drawn something.
    updater: Option<Updater>,
}

/// Once per pass, before anything is drawn.
pub fn pump(ctx: &egui::Context, app: &mut App) {
    if !app.chrome.updates.drawn {
        begin(ctx, app);
        return;
    }
    let automatic = automatic(app);
    let Some(updater) = &mut app.chrome.updates.updater else {
        return;
    };
    updater.set_automatic(automatic);
    if let Some(ByHand { version, obstacle }) = updater.take_news() {
        let text = by_hand(version, &obstacle);
        let action = Action::OpenInExplorer(DOWNLOAD_PAGE.into());
        let button = tr("Open website").to_owned();
        app.chrome.toasts.offer(text, button, action);
    }
}

/// Everything waits for the first picture, so that updates cannot slow down the start.
fn begin(ctx: &egui::Context, app: &mut App) {
    // Several passes can belong to one frame.
    let now = ctx.cumulative_frame_nr();
    let updates = &mut app.chrome.updates;
    if *updates.first_frame.get_or_insert(now) == now {
        ctx.request_repaint();
        return;
    }
    updates.drawn = true;
    if let Some(notice) = app.update_notice.take() {
        let (text, error) = notice_text(notice);
        if error {
            app.chrome.toasts.add(text, true, None);
        } else {
            // With a button it stays long enough to be read.
            let action = Action::OpenInExplorer(RELEASES.into());
            let button = tr("What's new").to_owned();
            app.chrome.toasts.offer(text, button, action);
        }
    }
    if app.hwnd == 0 {
        return;
    }
    // Also tells a waiting older version that this one works.
    fx_update::first_frame();
    let ctx = ctx.clone();
    let updater = Updater::new(automatic(app), move || ctx.request_repaint());
    app.chrome.updates.updater = Some(updater);
}

/// While the settings cannot be read, the user may have switched updates off.
fn automatic(app: &App) -> bool {
    app.settings.auto_update && !app.settings.origin.is_unread()
}

/// The window is about to close: another start may now replace the program.
pub fn before_exit(app: &mut App) {
    app.chrome.updates.updater = None;
    fx_update::window_closed();
}

fn notice_text(notice: Notice) -> (String, bool) {
    match notice {
        Notice::Updated { version, notes } => {
            let mut text = trf("Updated to version {version}", &[("version", &version)]);
            for note in notes {
                text.push_str("\n• ");
                text.push_str(&note);
            }
            (text, false)
        }
        Notice::RolledBack { failed } => {
            let text = trf(
                "Version {version} did not work properly. The previous version is back.",
                &[("version", &failed)],
            );
            (text, true)
        }
    }
}

fn by_hand(version: Version, obstacle: &Obstacle) -> String {
    match obstacle {
        Obstacle::TooOld => trf(
            "Version {version} is available, but has to be downloaded from the website.",
            &[("version", &version)],
        ),
        Obstacle::NotWritable => trf(
            "Version {version} is available. It cannot be installed automatically, because you may not change files in the program's folder.",
            &[("version", &version)],
        ),
        Obstacle::InTheWay(file) => trf(
            "Version {version} is available. It cannot be installed automatically until you move or rename this file: {file}",
            &[
                ("version", &version),
                (
                    "file",
                    &file.file_name().unwrap_or_default().to_string_lossy(),
                ),
            ],
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Offer {
    Nothing,
    Download,
    Website,
}

/// What the settings say about the current state.
fn describe(status: &Status, automatic: bool) -> (String, Offer) {
    let outcome = match status {
        Status::Idle => return (String::new(), Offer::Nothing),
        Status::Checking => {
            let text = tr("Checking for a new version…").to_owned();
            return (text, Offer::Nothing);
        }
        Status::Downloading { version, percent } => {
            let text = trf(
                "Downloading version {version}: {percent} %",
                &[("version", version), ("percent", percent)],
            );
            return (text, Offer::Nothing);
        }
        Status::Done(outcome) => outcome,
    };
    match outcome {
        Outcome::UpToDate => (tr("This is the newest version.").to_owned(), Offer::Nothing),
        Outcome::Ready(version) => {
            let text = trf(
                "Version {version} is ready. It is installed at the next start, when no other window is open.",
                &[("version", version)],
            );
            (text, Offer::Nothing)
        }
        Outcome::Available { version, size } => {
            let args: [(&str, &dyn Display); 2] =
                [("version", version), ("size", &format::size(*size))];
            let text = if automatic {
                trf(
                    "Version {version} ({size}) is available. It is not downloaded, because this connection is metered.",
                    &args,
                )
            } else {
                trf("Version {version} ({size}) is available.", &args)
            };
            (text, Offer::Download)
        }
        Outcome::Refused(version) => {
            let text = trf(
                "Version {version} is available, but could not be installed on this PC.",
                &[("version", version)],
            );
            (text, Offer::Website)
        }
        Outcome::ByHand(version, obstacle) => (by_hand(*version, obstacle), Offer::Website),
        Outcome::Busy => {
            let text = tr("Another window is checking right now.").to_owned();
            (text, Offer::Nothing)
        }
        Outcome::Cancelled => (String::new(), Offer::Nothing),
        Outcome::Failed(why) => {
            let text = trf(
                "The last check failed: {reason}.",
                &[("reason", &tr_msg(why))],
            );
            (text, Offer::Website)
        }
        Outcome::Unavailable(why) => (inactive(*why).to_owned(), Offer::Website),
    }
}

fn inactive(why: Inactive) -> &'static str {
    match why {
        Inactive::NotSetUp => tr("Updates are not set up in this build."),
        Inactive::Development => tr("Updates are switched off in development builds."),
        Inactive::Elevated => tr(
            "This window has administrator rights. Updates are only installed by a normal window.",
        ),
        Inactive::Network => {
            tr("The program is on a network drive. Updates have to be installed by hand.")
        }
        Inactive::Place | Inactive::Unknown => tr(
            "The program cannot be updated where it is now. Updates have to be installed by hand.",
        ),
    }
}

/// The number comes from a file; up to the year 9999.
fn filetime(seconds: u64) -> u64 {
    format::filetime_from_unix(seconds.min(253_402_300_799) as i64)
}

pub fn settings_section(ui: &mut Ui, app: &mut App, t: &Theme) {
    widgets::section(ui, t, tr("Updates"));
    // Nobody is asked on other systems yet.
    if !cfg!(windows) {
        ui.label(tr(
            "On macOS this program does not look for updates. Download and install new versions by hand.",
        ));
        if plain_button(ui, tr("Open the download page"), true).clicked() {
            app.push(Action::OpenInExplorer(DOWNLOAD_PAGE.into()));
        }
        return;
    }
    widgets::check(
        ui,
        t,
        &mut app.settings.auto_update,
        tr("Download new versions and install them at the next start"),
    );
    widgets::dim(
        ui,
        t,
        tr(
            "Asks GitHub about once a day. GitHub sees your IP address, as with every website; nothing else about you or your files is sent.",
        ),
    );
    let automatic = automatic(app);
    let Some(updater) = &mut app.chrome.updates.updater else {
        return;
    };
    let status = updater.status();
    let signed = updater.signed_long_ago();
    let (text, offer) = describe(&status, automatic);
    if !text.is_empty() {
        ui.label(text);
    }
    let busy = matches!(status, Status::Checking | Status::Downloading { .. });
    let mut open = false;
    ui.horizontal_wrapped(|ui| {
        if updater.inactive().is_none() && plain_button(ui, tr("Check now"), !busy).clicked() {
            updater.check_now();
        }
        match offer {
            Offer::Nothing => {}
            Offer::Download => {
                if plain_button(ui, tr("Download now"), !busy).clicked() {
                    updater.download_now();
                }
            }
            Offer::Website => open = plain_button(ui, tr("Open website"), true).clicked(),
        }
        if let Some(at) = updater.last_checked() {
            let time = fx_shell::system::format_time(filetime(at));
            widgets::dim(ui, t, trf("Last checked: {time}", &[("time", &time)]));
        }
    });
    if let Some(signed) = signed {
        let time = fx_shell::system::format_time(filetime(signed));
        widgets::dim(
            ui,
            t,
            trf(
                "The newest information about updates is from {time}. If that seems too old, look at the website.",
                &[("time", &time)],
            ),
        );
    }
    if open {
        app.push(Action::OpenInExplorer(DOWNLOAD_PAGE.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_has_a_complete_text() {
        let v = Version(0, 3, 0);
        let blocked = Obstacle::InTheWay("C:/Apps/X.new.exe".into());
        let done = |o| Status::Done(o);
        for (status, offer) in [
            (Status::Checking, Offer::Nothing),
            (
                Status::Downloading {
                    version: v,
                    percent: 7,
                },
                Offer::Nothing,
            ),
            (done(Outcome::UpToDate), Offer::Nothing),
            (done(Outcome::Ready(v)), Offer::Nothing),
            (
                done(Outcome::Available {
                    version: v,
                    size: 9_000_000,
                }),
                Offer::Download,
            ),
            (done(Outcome::Refused(v)), Offer::Website),
            (done(Outcome::ByHand(v, Obstacle::TooOld)), Offer::Website),
            (
                done(Outcome::ByHand(v, Obstacle::NotWritable)),
                Offer::Website,
            ),
            (done(Outcome::ByHand(v, blocked)), Offer::Website),
            (done(Outcome::Busy), Offer::Nothing),
            (
                done(Outcome::Failed("no connection".into())),
                Offer::Website,
            ),
            (
                done(Outcome::Unavailable(Inactive::NotSetUp)),
                Offer::Website,
            ),
        ] {
            for automatic in [true, false] {
                let (text, got) = describe(&status, automatic);
                assert_eq!(got, offer, "{status:?}");
                assert!(!text.is_empty() && !text.contains(['{', '}']), "{text}");
            }
        }
        let (text, _) = describe(
            &done(Outcome::ByHand(
                v,
                Obstacle::InTheWay("C:/Apps/X.new.exe".into()),
            )),
            true,
        );
        assert!(text.contains("0.3.0") && text.ends_with(": X.new.exe"));
    }

    #[test]
    fn messages_after_the_start() {
        let updated = notice_text(Notice::Updated {
            version: "0.3.0".into(),
            notes: vec!["Faster".into(), "Smaller".into()],
        });
        let text = "Updated to version 0.3.0\n• Faster\n• Smaller";
        assert_eq!(updated, (text.into(), false));
        let (text, error) = notice_text(Notice::RolledBack {
            failed: "0.3.0".into(),
        });
        assert!(error && text.contains("0.3.0"));
    }
}
