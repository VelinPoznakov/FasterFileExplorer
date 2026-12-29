//! Folder views that were forgotten must not come back from the settings file.
use fx_core::settings::{FolderView, Settings};
use fx_core::view::ViewMode;
use std::path::Path;
#[test]
fn forgetting_views_survives_a_restart() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("settings.json");
    let mut s = Settings::default();
    s.remember_view(
        Path::new(r"C:\a"),
        FolderView {
            mode: ViewMode::Tiles,
            ..Default::default()
        },
    );
    s.save(&file).unwrap();
    let mut s = Settings::load(&file);
    assert_eq!(s.folder_views.len(), 1);
    s.folder_views.clear();
    s.folder_view_order.clear();
    s.save(&file).unwrap();
    assert_eq!(
        Settings::load(&file).folder_views.len(),
        0,
        "views came back"
    );
}
