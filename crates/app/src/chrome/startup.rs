//! What to open at start, and what to remember at exit.
use super::address::env;
use crate::Action;
use crate::state::{App, Tab};
use eframe::egui;
use fx_core::Location;
use fx_core::settings::{SecondPane, Settings, StartWith};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Command line paths, last session or the configured start page.
pub fn initial_locations(settings: &Settings, args: &[OsString]) -> Vec<Location> {
    let cwd = std::env::current_dir().ok();
    let given: Vec<Location> = args
        .iter()
        .filter_map(|a| from_arg(&a.to_string_lossy(), cwd.as_deref()))
        .collect();
    if !given.is_empty() {
        return given;
    }
    match settings.start_with {
        StartWith::Home => vec![Location::Home],
        StartWith::ThisPc => vec![Location::ThisPc],
        StartWith::LastSession if settings.last_session.is_empty() => vec![Location::Home],
        StartWith::LastSession => settings.last_session.clone(),
    }
}

/// Index of the tab in front, for `n` tabs opened at the start.
pub fn initial_tab(settings: &Settings, args: &[OsString], n: usize) -> usize {
    match resumes(settings, args) {
        true => settings.last_tab.min(n.saturating_sub(1)),
        false => 0,
    }
}

/// The last session is opened again.
fn resumes(settings: &Settings, args: &[OsString]) -> bool {
    let cwd = std::env::current_dir().ok();
    let given = |a: &OsString| from_arg(&a.to_string_lossy(), cwd.as_deref()).is_some();
    settings.start_with == StartWith::LastSession && !args.iter().any(given)
}

/// Second panes of the tabs with these locations; one per tab at most.
pub fn initial_second_panes(
    settings: &Settings,
    args: &[OsString],
    tabs: &[Location],
) -> Vec<SecondPane> {
    if !resumes(settings, args) {
        return Vec::new();
    }
    let mut taken = HashSet::new();
    let mut fits = |p: &&SecondPane| tabs.get(p.tab) == Some(&p.beside) && taken.insert(p.tab);
    let panes = settings.second_panes.iter();
    panes.filter(|p| fits(p)).cloned().collect()
}

/// The file named on the command line; its folder is opened by `initial_locations`.
pub fn initial_selection(args: &[OsString]) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok();
    let mut found = args
        .iter()
        .filter_map(|a| parse_arg(&a.to_string_lossy(), cwd.as_deref()));
    // Only the first tab is in front.
    found.next()?.1
}

/// The system asks to open this in the running program: a folder, or a file in its folder.
pub fn open_in_new_tab(app: &mut App, path: &Path) {
    let Some((loc, select)) = parse_arg(&path.to_string_lossy(), None) else {
        return;
    };
    app.push(Action::NavigateNewTab(loc, true));
    if let Some(file) = select {
        app.push(Action::Reveal(file));
    }
}

/// `"C:\"` on a command line arrives as `C:"`, because the backslash escapes the quote. Nothing after a quote belongs to a path.
fn clean(arg: &str) -> &str {
    let arg = arg.trim().trim_start_matches('"');
    arg.split('"').next().unwrap_or_default().trim_end()
}

fn from_arg(arg: &str, cwd: Option<&Path>) -> Option<Location> {
    parse_arg(arg, cwd).map(|(loc, _)| loc)
}

/// Where to go, and what to select there.
fn parse_arg(arg: &str, cwd: Option<&Path>) -> Option<(Location, Option<PathBuf>)> {
    let mut text = clean(arg);
    let mut select = false;
    // The switches of explorer.exe, so that scripts written for it keep working.
    for prefix in ["/select,", "/root,", "/e,"] {
        if text
            .get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
        {
            select = prefix == "/select,";
            text = clean(&text[prefix.len()..]);
        }
    }
    if text.is_empty() || text.starts_with('-') {
        return None;
    }
    match Location::parse(text, cwd, &env).ok()? {
        Location::Folder(p) if select || is_file(&p) => {
            let dir = p.parent()?.to_path_buf();
            Some((Location::Folder(dir), Some(p)))
        }
        loc => Some((loc, None)),
    }
}

/// A server that does not answer must not delay the window, so files on shares are recognised by their extension only.
fn is_file(p: &Path) -> bool {
    if p.to_string_lossy().starts_with("\\\\") {
        return p.extension().is_some();
    }
    std::fs::metadata(fx_fs::list::verbatim(p)).is_ok_and(|m| m.is_file())
}

/// Position and size of the window when it is neither maximised nor minimised.
#[derive(Clone, Copy, Debug, Default)]
pub struct Geometry {
    normal: Option<(f32, f32, f32, f32)>,
    maximized: bool,
}

impl Geometry {
    pub fn from_settings(settings: &Settings) -> Self {
        match settings.window {
            Some((x, y, w, h, maximized)) => Self {
                normal: Some((x, y, w, h)),
                maximized,
            },
            None => Self::default(),
        }
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        ctx.input(|i| {
            let v = i.viewport();
            if v.minimized == Some(true) || v.fullscreen == Some(true) {
                return;
            }
            self.maximized = v.maximized.unwrap_or(false);
            if let (false, Some(outer), Some(inner)) = (self.maximized, v.outer_rect, v.inner_rect)
                && inner.width() >= 100.0
                && inner.height() >= 100.0
            {
                // Window builders work in unzoomed points.
                self.normal = Some((
                    outer.min.x * zoom,
                    outer.min.y * zoom,
                    inner.width() * zoom,
                    inner.height() * zoom,
                ));
            }
        });
    }

    fn save(&self) -> Option<(f32, f32, f32, f32, bool)> {
        self.normal.map(|(x, y, w, h)| (x, y, w, h, self.maximized))
    }
}

pub fn before_exit(app: &mut App) {
    if let Some(window) = app.chrome.geometry.save() {
        app.settings.window = Some(window);
    }
    app.settings.last_session = app
        .tabs
        .iter()
        .map(|t| t.pane().location().clone())
        .collect();
    app.settings.last_tab = app.active_tab;
    let second = |(tab, t): (usize, &Tab)| {
        let other = t.panes.get(usize::from(t.active == 0))?;
        Some(SecondPane {
            tab,
            beside: t.pane().location().clone(),
            location: other.location().clone(),
            left: t.active != 0,
        })
    };
    let two = app.tabs.iter().enumerate();
    let two = two.filter(|(_, t)| t.panes.len() > 1);
    app.settings.second_panes = two.filter_map(second).collect();
    app.settings.pane_split = app.panes.split();
    // `App::shutdown` writes the file next; an older version still being written must not overtake it.
    app.chrome.finish_saving();
    super::updates::before_exit(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = if cfg!(windows) { "C:\\" } else { "/" };

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(Into::into).collect()
    }

    #[test]
    fn arguments() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a b.txt");
        std::fs::write(&file, "").unwrap();
        let folder = Location::Folder(dir.path().to_path_buf());
        let s = Settings::default();
        let d = dir.path().to_str().unwrap();
        assert_eq!(
            initial_locations(&s, &args(&[d])),
            std::slice::from_ref(&folder)
        );
        assert_eq!(
            initial_locations(&s, &args(&[&format!("\"{d}\"")])),
            std::slice::from_ref(&folder)
        );
        assert_eq!(
            initial_locations(&s, &args(&[file.to_str().unwrap()])),
            std::slice::from_ref(&folder)
        );
        assert_eq!(
            initial_locations(&s, &args(&[&format!("/select,{}", file.display())])),
            [folder]
        );
        #[cfg(windows)]
        assert_eq!(
            initial_locations(&s, &args(&["C:\""])),
            [Location::Folder("C:\\".into())]
        );
        assert_eq!(
            initial_locations(&s, &args(&["--unknown"])),
            [Location::Home]
        );
    }

    #[test]
    fn a_file_is_selected_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a b.txt");
        std::fs::write(&file, "").unwrap();
        let text = file.to_str().unwrap();
        let select = |a: &str| initial_selection(&args(&[a]));
        assert_eq!(select(text), Some(file.clone()));
        assert_eq!(select(&format!("/select,{text}")), Some(file.clone()));
        assert_eq!(select(dir.path().to_str().unwrap()), None);
        assert_eq!(select("--unknown"), None);
    }

    #[test]
    fn second_panes_belong_to_their_tab() {
        let second = |tab, beside, location| SecondPane {
            tab,
            beside,
            location,
            left: true,
        };
        let right = second(1, Location::RecycleBin, Location::Home);
        let mut s = Settings {
            start_with: StartWith::LastSession,
            last_session: vec![Location::ThisPc, Location::RecycleBin],
            second_panes: vec![
                // Another window has saved other tabs, or the file was edited.
                second(0, Location::Home, Location::Home),
                right.clone(),
                right.clone(),
                second(7, Location::Home, Location::Home),
            ],
            ..Default::default()
        };
        let of =
            |s: &Settings, a: &[OsString]| initial_second_panes(s, a, &initial_locations(s, a));
        assert_eq!(of(&s, &[]), [right]);
        assert_eq!(of(&s, &args(&[ROOT])), []);
        s.start_with = StartWith::ThisPc;
        assert_eq!(of(&s, &[]), []);
    }

    #[test]
    fn session() {
        let mut s = Settings {
            start_with: StartWith::LastSession,
            ..Default::default()
        };
        assert_eq!(initial_locations(&s, &[]), [Location::Home]);
        s.last_session = vec![Location::ThisPc, Location::RecycleBin];
        assert_eq!(initial_locations(&s, &[]), s.last_session);
        s.last_tab = 1;
        assert_eq!(initial_tab(&s, &[], 2), 1);
        assert_eq!(initial_tab(&s, &[], 1), 0, "fewer tabs than remembered");
        assert_eq!(initial_tab(&s, &args(&[ROOT]), 1), 0);
        s.start_with = StartWith::ThisPc;
        assert_eq!(initial_locations(&s, &[]), [Location::ThisPc]);
    }
}
