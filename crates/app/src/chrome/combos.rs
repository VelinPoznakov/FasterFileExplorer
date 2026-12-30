//! How combinations of keys are written for the user. In the program they have their names on Windows.
use std::borrow::Cow;

/// "Ctrl+Shift+N" is "⇧⌘N" on a Mac.
pub fn shown(combination: &str) -> Cow<'_, str> {
    if cfg!(target_os = "macos") {
        on_mac(combination).into()
    } else {
        combination.into()
    }
}

/// Also several of them, as in "Ctrl+X / Ctrl+C" and "Ctrl+1 ... Ctrl+9".
fn on_mac(text: &str) -> String {
    const BETWEEN: [&str; 3] = [" / ", ", ", " ... "];
    let mut out: Vec<String> = Vec::new();
    let mut gap = "";
    let mut rest = text;
    while !rest.is_empty() {
        let next = BETWEEN
            .iter()
            .filter_map(|b| Some((rest.find(b)?, *b)))
            .min();
        let (one, after) = next.map_or((rest, ""), |(at, b)| (&rest[..at], &rest[at + b.len()..]));
        let one = single(one);
        // Two of Windows may be the same one here.
        if !out.contains(&one) {
            out.extend([gap.to_owned(), one]);
        }
        gap = next.map_or("", |(_, b)| b);
        rest = after;
    }
    out.concat()
}

fn single(combination: &str) -> String {
    // Those that `keys` has in another place, because the system or the habit asks for it.
    let other = match combination {
        "Alt+Left" => "⌘[",
        "Alt+Right" => "⌘]",
        "Alt+Up" => "⌘↑",
        "Alt+Enter" => "⌘I",
        "Alt+F4" => "⌘Q",
        "Ctrl+H" => "⇧⌘.",
        "Ctrl+Y" => "⇧⌘Z",
        "Ctrl+Tab" => "⌃⇥",
        "Ctrl+Shift+Tab" => "⌃⇧⇥",
        "Delete" => "⌘⌫",
        "Shift+Delete" => "⌥⌘⌫",
        "F5" => "⌘R",
        "F11" => "⌃⌘F",
        _ => "",
    };
    if !other.is_empty() {
        return other.into();
    }
    let mut key = combination;
    let mut held = |name: &str, sign: &'static str| match key.strip_prefix(name) {
        Some(rest) => {
            key = rest;
            sign
        }
        None => "",
    };
    let (command, option, shift) = (held("Ctrl+", "⌘"), held("Alt+", "⌥"), held("Shift+", "⇧"));
    let key = match key {
        "Enter" => "↩",
        "Backspace" => "⌫",
        other => other,
    };
    // In the order in which menus of macOS have them.
    format!("{option}{shift}{command}{key}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_of_a_mac() {
        for (windows, mac) in [
            ("Ctrl+Shift+N", "⇧⌘N"),
            ("Ctrl+,", "⌘,"),
            ("Ctrl++ / Ctrl+- / Ctrl+0", "⌘+ / ⌘- / ⌘0"),
            ("Ctrl+1 ... Ctrl+9", "⌘1 ... ⌘9"),
            ("Ctrl+Tab / Ctrl+Shift+Tab", "⌃⇥ / ⌃⇧⇥"),
            ("Ctrl+L, Alt+D, F4", "⌘L, ⌥D, F4"),
            ("F5, Ctrl+R", "⌘R"),
            ("Alt+Left / Alt+Right", "⌘[ / ⌘]"),
            ("Shift+Delete", "⌥⌘⌫"),
            ("Ctrl+Enter", "⌘↩"),
            ("F2", "F2"),
            ("", ""),
        ] {
            assert_eq!(on_mac(windows), mac);
        }
    }
}
