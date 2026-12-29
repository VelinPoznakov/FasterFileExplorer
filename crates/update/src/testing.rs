//! Helpers of the tests; also included by `tests/switch.rs`.
use super::manifest::{self, Envelope, Manifest, PublicKey, Signed};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey};
use sha2::{Digest, Sha256};

pub const DOWNLOADS: &str =
    "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/";

pub fn manifest(serial: u64, version: &str, program: &[u8]) -> Manifest {
    let digest = Sha256::digest(program);
    Manifest {
        serial,
        version: version.parse().unwrap(),
        min_version: manifest::Version(0, 2, 0),
        url: format!("{DOWNLOADS}v{version}/FasterFileExplorer.exe"),
        size: program.len().max(1) as u64,
        sha256: digest.iter().map(|b| format!("{b:02x}")).collect(),
        notes: vec!["First".into(), "Second".into()],
        signed: 0,
    }
}

pub struct Signer {
    id: String,
    key: SigningKey,
}

impl Signer {
    pub fn new(id: &str, seed: u8) -> Self {
        Self {
            id: id.into(),
            key: SigningKey::from_bytes(&[seed; 32]),
        }
    }
    pub fn public(&self) -> PublicKey {
        let key = STANDARD.encode(self.key.verifying_key().to_bytes());
        PublicKey::new(&self.id, &key).unwrap()
    }
    pub fn seal(&self, manifest: &Manifest) -> Vec<u8> {
        let payload = serde_json::to_string(manifest).unwrap();
        let message = manifest::message(&payload);
        self.envelope(payload, &message)
    }
    /// Correctly signed, whatever the text is.
    #[allow(dead_code)]
    pub fn seal_text(&self, payload: &str) -> Vec<u8> {
        let message = manifest::message(payload);
        self.envelope(payload.to_owned(), &message)
    }
    pub fn seal_without_context(&self, manifest: &Manifest) -> Vec<u8> {
        let payload = serde_json::to_string(manifest).unwrap();
        let message = payload.clone().into_bytes();
        self.envelope(payload, &message)
    }
    fn envelope(&self, payload: String, message: &[u8]) -> Vec<u8> {
        let sig = STANDARD.encode(self.key.sign(message).to_bytes());
        let signatures = vec![Signed {
            key: self.id.clone(),
            sig,
        }];
        serde_json::to_vec(&Envelope {
            payload,
            signatures,
        })
        .unwrap()
    }
}
