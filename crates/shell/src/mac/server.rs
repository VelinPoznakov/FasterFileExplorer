//! Connecting to servers. The system does it, and asks for name and password itself: neither ever comes here.
use fx_core::server::{AddressError, address};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};
use std::process::{Command, Stdio};

const FAILED: &str = "macOS could not open this address.";

/// Has the address as its argument, so no part of it can be taken for a command.
const MOUNT: [&str; 3] = ["on run argv", "mount volume (item 1 of argv)", "end run"];

/// WORKER: may wait until the user has answered the questions of the system.
pub fn connect(typed: &str) -> Result<(), String> {
    let address = address(typed).map_err(|e| e.to_string())?;
    if address.starts_with("https:") {
        // Opened as an address, it would be shown as a page in the browser.
        return mount(&address);
    }
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(&address)).ok_or(FAILED)?;
        // The system may see something in it that we have not seen.
        if url.password().is_some() {
            return Err(AddressError::Password.to_string());
        }
        let done = NSWorkspace::sharedWorkspace().openURL(&url);
        done.then_some(()).ok_or_else(|| FAILED.into())
    })
}

fn mount(address: &str) -> Result<(), String> {
    let result = Command::new("/usr/bin/osascript")
        .args(MOUNT.iter().flat_map(|line| ["-e", line]))
        .arg(address)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if result.status.success() {
        return Ok(());
    }
    match reason(&String::from_utf8_lossy(&result.stderr)) {
        Some(reason) => Err(format!("macOS could not connect to the server: {reason}")),
        None => Ok(()),
    }
}

/// What went wrong, in the language of the user. `None`: the user has stopped it.
fn reason(output: &str) -> Option<String> {
    if output.contains("(-128)") {
        return None;
    }
    // "19:52: execution error: The server is not there. (-36)"
    let text = output.lines().find(|l| !l.trim().is_empty()).unwrap_or("?");
    let text = text
        .split_once("error: ")
        .map_or(text, |(_, reason)| reason);
    Some(text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only with addresses that are refused before the system is asked: nothing may be contacted.
    #[test]
    fn refused_addresses() {
        for typed in [
            "",
            "server",
            "ftp://server",
            "http://server",
            "file:///",
            "smb://",
            "smb://anna:secret@server/share",
            "https://anna:secret@server/share",
            "https://anna%3Asecret@server/share",
        ] {
            let error = connect(typed).unwrap_err();
            assert!(!error.contains("secret"), "{error}");
        }
    }

    /// The system understands what we make of an address, and finds the same in it.
    #[test]
    fn addresses_are_understood() {
        for (typed, host, user, path) in [
            (
                "smb://anna@server.local/Музика и снимки",
                "server.local",
                Some("anna"),
                "/Музика и снимки",
            ),
            ("nfs://10.0.0.5:2049/a#b?c", "10.0.0.5", None, "/a#b?c"),
            (
                "afp://WORK\\anna@server/100%",
                "server",
                Some("WORK\\anna"),
                "/100%",
            ),
        ] {
            let address = address(typed).unwrap();
            let url = NSURL::URLWithString(&NSString::from_str(&address)).unwrap();
            assert_eq!(url.host().unwrap().to_string(), host);
            assert_eq!(url.user().map(|u| u.to_string()).as_deref(), user);
            assert_eq!(url.path().unwrap().to_string(), path);
            assert!(url.password().is_none() && url.query().is_none());
        }
    }

    /// Without running it.
    #[test]
    fn the_script_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new("/usr/bin/osacompile")
            .arg("-o")
            .arg(dir.path().join("test.scpt"))
            .args(MOUNT.iter().flat_map(|line| ["-e", line]))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn reasons() {
        let text = "19:52: execution error: The server is not there. (-36)\n";
        assert_eq!(reason(text).unwrap(), "The server is not there. (-36)");
        assert_eq!(reason("0:9: execution error: User canceled. (-128)"), None);
        assert_eq!(reason("").unwrap(), "?");
    }
}
