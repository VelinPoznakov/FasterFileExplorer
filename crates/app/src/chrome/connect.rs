//! "Connect to server" on macOS. Asks for the address only: the system asks for name and password.
use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, plain_button, primary_button};
use crate::state::App;
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Key, Modifiers, TextEdit, Ui};
use fx_core::i18n::tr;
use fx_core::server::{AddressError, address};

#[derive(Default)]
pub struct Connect {
    typed: String,
    /// What is wrong with the address that the user wanted to connect to.
    error: Option<AddressError>,
}

impl Tool for Connect {
    fn width(&self) -> f32 {
        460.0
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        let heading = tr("Connect to server");
        title(ui, t, Icon::MapDrive, t.accent_text, heading);
        let field = ui.add(
            TextEdit::singleline(&mut self.typed)
                .desired_width(f32::INFINITY)
                .margin(8)
                .hint_text("smb://server/folder"),
        );
        let label = tr("Address of the server");
        field.widget_info(|| egui::WidgetInfo::labeled(Role::TextInput, true, label));
        if fresh {
            field.request_focus();
        }
        if field.changed() {
            self.error = None;
        }
        ui.add_space(4.0);
        // A password is not waited for until the user goes on.
        let now = address(&self.typed).err();
        let error = self.error.or(now.filter(|e| *e == AddressError::Password));
        let hint = tr(
            "The address begins with smb://, afp:// or nfs://, or with https:// for WebDAV. macOS asks for your name and password.",
        );
        match error {
            Some(e) => ui.label(egui::RichText::new(e.to_string()).color(t.danger)),
            None => widgets::dim(ui, t, hint),
        };
        let (connect, cancel) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            let ready = !self.typed.trim().is_empty() && error.is_none();
            (primary_button(ui, t, tr("Connect"), ready), cancel)
        });
        let enter =
            !cancel.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if connect.clicked() || enter && connect.enabled() {
            match now {
                None => {
                    let typed = std::mem::take(&mut self.typed);
                    app.chrome.fire(ui.ctx(), "connect", move || {
                        fx_shell::launch::connect(&typed)
                    });
                    return true;
                }
                error => {
                    self.error = error;
                    field.request_focus();
                }
            }
        } else if enter {
            field.request_focus();
        }
        cancel.clicked()
    }
}

/// No address that would be accepted is ever confirmed here: that would connect.
#[cfg(test)]
mod tests {
    use super::super::tools::testing::show;
    use super::*;
    use egui_kittest::kittest::{NodeT, Queryable};

    #[test]
    fn a_password_is_refused_while_it_is_typed() {
        let mut ui = show(Connect::default());
        let field = ui.get_by_label("Address of the server");
        assert!(field.is_focused());
        assert!(ui.get_by_label("Connect").accesskit_node().is_disabled());
        field.type_text("smb://anna@server");
        ui.run_steps(3);
        assert!(!ui.get_by_label("Connect").accesskit_node().is_disabled());
        ui.get_by_label("Address of the server").type_text(":x@y");
        ui.run_steps(3);
        ui.get_by_label_contains("Leave out the password");
        assert!(ui.get_by_label("Connect").accesskit_node().is_disabled());
        ui.key_press(Key::Enter);
        ui.run_steps(3);
        assert!(!ui.state().closed && ui.state().actions().is_empty());
        ui.get_by_label("Cancel").click();
        ui.run_steps(3);
        assert!(ui.state().closed && ui.state().actions().is_empty());
    }

    #[test]
    fn wrong_addresses_are_explained() {
        let mut ui = show(Connect::default());
        ui.get_by_label("Address of the server").type_text("server");
        ui.run_steps(3);
        // Not before the user has finished.
        ui.get_by_label_contains("macOS asks for your name");
        ui.key_press(Key::Enter);
        ui.run_steps(3);
        ui.get_by_label_contains("has to begin with smb://");
        assert!(!ui.state().closed);
        let field = ui.get_by_label("Address of the server");
        assert!(field.is_focused());
        field.type_text("/x");
        ui.run_steps(3);
        ui.get_by_label_contains("macOS asks for your name");
    }
}
