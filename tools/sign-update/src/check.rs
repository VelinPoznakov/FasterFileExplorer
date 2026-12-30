//! Downloads what users will get, through the same code as the program.
use crate::{Res, read_envelope};
use fx_core::cancel::CancelToken;
use fx_update::config::{DOWNLOADS, URL};
use fx_update::http::Fetch;
use fx_update::manifest::{self, MAX_ENVELOPE, PublicKey};
use sha2::{Digest, Sha256};
use std::path::Path;

/// `before`: the website does not have the new description yet.
pub fn check(fetch: &dyn Fetch, file: &Path, keys: &[PublicKey], before: bool) -> Res<()> {
    let here = read_envelope(file)?;
    let manifest = manifest::verify(&here, keys, DOWNLOADS)?;
    let cancel = CancelToken::new();
    let mut sha = Sha256::new();
    let mut sink = |bytes: &[u8]| {
        sha.update(bytes);
        Ok(())
    };
    let size = fetch.get(&manifest.url, manifest.size, &mut sink, &cancel)?;
    let sha256: String = sha.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if size != manifest.size || sha256 != manifest.sha256 {
        return Err(format!("{} is NOT the program that was signed", manifest.url).into());
    }
    println!("{} is the program that was signed.", manifest.url);
    if before {
        return Ok(());
    }
    let mut there = Vec::new();
    let mut sink = |bytes: &[u8]| {
        there.extend_from_slice(bytes);
        Ok(())
    };
    fetch.get(URL, MAX_ENVELOPE, &mut sink, &cancel)?;
    if there != here {
        return Err(match manifest::verify(&there, keys, DOWNLOADS) {
            Ok(m) => format!(
                "{URL} still has serial number {} instead of {}; the website may take some minutes",
                m.serial, manifest.serial
            ),
            Err(e) => format!("{URL} is not from you: {e}"),
        }
        .into());
    }
    println!(
        "{URL} is this file. Users get version {} now.",
        manifest.version
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::generate;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use ed25519_dalek::Signer;
    use fx_update::http::{Error, Sink};
    use fx_update::manifest::{Envelope, Signed};

    struct Pages(Vec<(String, Vec<u8>)>);

    impl Fetch for Pages {
        fn get_rest(
            &self,
            url: &str,
            _: u64,
            _: u64,
            sink: Sink,
            _: &CancelToken,
        ) -> Result<u64, Error> {
            let page = self.0.iter().find(|(u, _)| u == url);
            let (_, body) = page.ok_or(Error::Status(404))?;
            sink(body).map_err(Error::Sink)?;
            Ok(body.len() as u64)
        }
    }

    #[test]
    fn compares_with_what_is_published() {
        let key = generate().unwrap();
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        let keys = [PublicKey::new("a", &public).unwrap()];
        let url = format!("{DOWNLOADS}v1.0.0/App.exe");
        let sha256: String = Sha256::digest(b"program")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let payload = format!(
            r#"{{"serial":1,"version":"1.0.0","min_version":"0.2.0","url":"{url}","size":7,"sha256":"{sha256}"}}"#
        );
        let sig = STANDARD.encode(key.sign(&manifest::message(&payload)).to_bytes());
        let signatures = vec![Signed {
            key: "a".into(),
            sig,
        }];
        let envelope = serde_json::to_vec(&Envelope {
            payload,
            signatures,
        })
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update.json");
        std::fs::write(&file, &envelope).unwrap();
        let look = |pages: Vec<(&str, &[u8])>, before| {
            let own = |(u, b): (&str, &[u8])| (u.to_owned(), b.to_vec());
            check(
                &Pages(pages.into_iter().map(own).collect()),
                &file,
                &keys,
                before,
            )
        };
        assert!(look(vec![(&url, b"program"), (URL, &envelope)], false).is_ok());
        assert!(look(vec![(&url, b"program")], true).is_ok());
        assert!(look(vec![(&url, b"program")], false).is_err());
        assert!(look(vec![(&url, b"evil..."), (URL, &envelope)], false).is_err());
        assert!(look(vec![(&url, b"program"), (URL, b"{}")], false).is_err());
        assert!(look(vec![], true).is_err());
    }
}
