//! Private keys: on this PC protected by the Windows account of the user (DPAPI), elsewhere by a passphrase.
use crate::Res;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_ECHO_INPUT, GetConsoleMode, SetConsoleMode,
};
use windows::core::w;
use zeroize::Zeroizing;

type Secret = Zeroizing<Vec<u8>>;

pub struct Store(pub PathBuf);

impl Store {
    pub fn of_this_user() -> Res<Self> {
        let base = std::env::var_os("APPDATA").ok_or("APPDATA is not set")?;
        Ok(Self(
            PathBuf::from(base).join("FasterFileExplorer signing keys"),
        ))
    }

    fn file(&self, id: &str) -> Res<PathBuf> {
        let fine = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        if id.is_empty() || id.len() > 32 || !id.bytes().all(fine) {
            return Err("a key name consists of letters, digits and hyphens".into());
        }
        Ok(self.0.join(format!("{id}.key")))
    }

    /// Never replaces a key. With a passphrase the Windows account alone is not enough to use it.
    pub fn save(&self, id: &str, key: &SigningKey, passphrase: Option<&str>) -> Res<()> {
        let file = self.file(id)?;
        std::fs::create_dir_all(&self.0)?;
        let sealed = match passphrase {
            None => dpapi(true, key.as_bytes())?,
            Some(p) => dpapi(true, &serde_json::to_vec(&seal(id, key, p)?)?)?,
        };
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        out.write_all(&sealed)?;
        out.sync_all()?;
        if self
            .load_with(id, || Ok(passphrase.unwrap_or_default().to_owned().into()))?
            .as_bytes()
            != key.as_bytes()
        {
            return Err("the stored key cannot be read back".into());
        }
        Ok(())
    }

    /// Asks for the passphrase if the key has one.
    pub fn load(&self, id: &str) -> Res<SigningKey> {
        self.load_with(id, || ask(&format!("Passphrase of {id}")))
    }

    pub fn load_with(
        &self,
        id: &str,
        passphrase: impl FnOnce() -> Res<Zeroizing<String>>,
    ) -> Res<SigningKey> {
        let file = self.file(id)?;
        let sealed = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let secret = dpapi(false, &sealed)?;
        if secret.len() == 32 {
            return key_of(&secret);
        }
        let (name, key) = open(&passphrase()?, &secret)?;
        if name != id {
            return Err("this file belongs to another key".into());
        }
        Ok(key)
    }

    /// Largest serial number signed on this PC, so that an old update.json cannot make us use one twice.
    pub fn last_serial(&self) -> Res<u64> {
        Ok(self.note("serial.txt")?.map_or(Ok(0), |t| t.parse())?)
    }
    pub fn set_last_serial(&self, serial: u64) -> Res<()> {
        self.set_note("serial.txt", &serial.to_string())
    }
    /// The commit up to which the build files have been looked at.
    pub fn reviewed(&self) -> Res<Option<String>> {
        self.note("reviewed.txt")
    }
    pub fn set_reviewed(&self, commit: &str) -> Res<()> {
        self.set_note("reviewed.txt", commit)
    }

    fn note(&self, name: &str) -> Res<Option<String>> {
        match std::fs::read_to_string(self.0.join(name)) {
            Ok(text) => Ok(Some(text.trim().to_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn set_note(&self, name: &str, text: &str) -> Res<()> {
        let part = self.0.join(format!("{name}.part"));
        std::fs::write(&part, text)?;
        Ok(std::fs::rename(part, self.0.join(name))?)
    }
}

fn key_of(secret: &[u8]) -> Res<SigningKey> {
    let bytes = Zeroizing::new(<[u8; 32]>::try_from(secret).map_err(|_| "this is not a key")?);
    Ok(SigningKey::from_bytes(&bytes))
}

pub fn generate() -> Res<SigningKey> {
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *seed)?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Encrypt or decrypt with the key that belongs to the Windows account of the user.
fn dpapi(protect: bool, data: &[u8]) -> Res<Secret> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: `input` is only read; on success `out` holds memory that is ours and freed with LocalFree.
    unsafe {
        if protect {
            let what = w!("Faster File Explorer signing key");
            CryptProtectData(&input, what, None, None, None, flags, &mut out)?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, flags, &mut out)?;
        }
        let plain = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = Zeroizing::new(plain.to_vec());
        zeroize::Zeroize::zeroize(plain);
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(copy)
    }
}

/// A copy for a safe place outside this PC.
#[derive(Serialize, Deserialize)]
struct Backup {
    what: String,
    key: String,
    /// Argon2id: memory in KiB, passes.
    memory: u32,
    passes: u32,
    salt: String,
    nonce: String,
    data: String,
}

const WHAT: &str =
    "Faster File Explorer signing key, encrypted with a passphrase (Argon2id, XChaCha20-Poly1305)";
const MEMORY: u32 = 256 * 1024;
const PASSES: u32 = 4;

fn cipher(passphrase: &str, salt: &[u8], memory: u32, passes: u32) -> Res<XChaCha20Poly1305> {
    if memory > 4 * MEMORY || passes > 100 {
        return Err("this is not one of our backups".into());
    }
    let params = Params::new(memory, passes, 1, Some(32)).map_err(|e| e.to_string())?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|e| e.to_string())?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

fn seal(id: &str, key: &SigningKey, passphrase: &str) -> Res<Backup> {
    if passphrase.chars().count() < 12 {
        return Err("the passphrase needs at least 12 characters".into());
    }
    let (mut salt, mut nonce) = ([0u8; 16], [0u8; 24]);
    getrandom::fill(&mut salt)?;
    getrandom::fill(&mut nonce)?;
    let payload = Payload {
        msg: key.as_bytes(),
        aad: id.as_bytes(),
    };
    let data = cipher(passphrase, &salt, MEMORY, PASSES)?
        .encrypt(&XNonce::from(nonce), payload)
        .map_err(|_| "encryption failed")?;
    Ok(Backup {
        what: WHAT.into(),
        key: id.into(),
        memory: MEMORY,
        passes: PASSES,
        salt: STANDARD.encode(salt),
        nonce: STANDARD.encode(nonce),
        data: STANDARD.encode(data),
    })
}

fn open(passphrase: &str, sealed: &[u8]) -> Res<(String, SigningKey)> {
    let backup: Backup = serde_json::from_slice(sealed)?;
    let nonce: [u8; 24] = STANDARD
        .decode(&backup.nonce)?
        .try_into()
        .map_err(|_| "this is not one of our backups")?;
    let payload = Payload {
        msg: &STANDARD.decode(&backup.data)?,
        aad: backup.key.as_bytes(),
    };
    let salt = STANDARD.decode(&backup.salt)?;
    let secret = cipher(passphrase, &salt, backup.memory, backup.passes)?
        .decrypt(&XNonce::from(nonce), payload)
        .map_err(|_| "wrong passphrase or damaged file")?;
    let secret = Zeroizing::new(secret);
    Ok((backup.key, key_of(&secret)?))
}

pub fn export(id: &str, key: &SigningKey, passphrase: &str, file: &Path) -> Res<()> {
    let backup = seal(id, key, passphrase)?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    out.write_all(&serde_json::to_vec_pretty(&backup)?)?;
    out.sync_all()?;
    // A backup that cannot be read is worse than none.
    let (_, again) = import(passphrase, file)?;
    (again.as_bytes() == key.as_bytes())
        .then_some(())
        .ok_or_else(|| "the backup cannot be read back".into())
}

pub fn import(passphrase: &str, file: &Path) -> Res<(String, SigningKey)> {
    open(passphrase, &std::fs::read(file)?)
}

/// A new passphrase, typed twice.
pub fn ask_new(prompt: &str) -> Res<Zeroizing<String>> {
    let first = ask(prompt)?;
    if *first != *ask("The same again")? {
        return Err("the two are different".into());
    }
    Ok(first)
}

/// One line from the console without showing it.
pub fn ask(prompt: &str) -> Res<Zeroizing<String>> {
    eprint!("{prompt}: ");
    let stdin = std::io::stdin();
    let handle = HANDLE(stdin.as_raw_handle());
    let mut mode = CONSOLE_MODE::default();
    // SAFETY: the handle of the standard input stays valid. Fails, harmlessly, when it is not a console.
    let console = unsafe { GetConsoleMode(handle, &mut mode) }.is_ok();
    if console {
        // SAFETY: as above.
        unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) }?;
    }
    let mut line = Zeroizing::new(String::new());
    let read = stdin.lock().read_line(&mut line);
    if console {
        // SAFETY: as above.
        unsafe { SetConsoleMode(handle, mode) }?;
        eprintln!();
    }
    read?;
    Ok(Zeroizing::new(
        line.trim_end_matches(['\r', '\n']).to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store(dir.path().join("keys"));
        let key = generate().unwrap();
        store.save("2026a", &key, None).unwrap();
        assert_eq!(store.load("2026a").unwrap().as_bytes(), key.as_bytes());
        let file = store.file("2026a").unwrap();
        let raw = std::fs::read(&file).unwrap();
        assert!(!raw.windows(32).any(|w| w == key.as_bytes()));
        assert!(store.save("2026a", &generate().unwrap(), None).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), raw);
        assert!(store.load("../x").is_err());

        let secret = "correct horse battery";
        let typed = |text: &str| Ok(Zeroizing::new(text.to_owned()));
        store.save("2026b", &key, Some(secret)).unwrap();
        let again = store.load_with("2026b", || typed(secret)).unwrap();
        assert_eq!(again.as_bytes(), key.as_bytes());
        assert!(store.load_with("2026b", || typed("wrong")).is_err());
        assert!(store.save("2026c", &key, Some("short")).is_err());

        let backup = dir.path().join("backup.json");
        assert!(export("2026a", &key, "too short", &backup).is_err());
        export("2026a", &key, secret, &backup).unwrap();
        let (id, again) = import(secret, &backup).unwrap();
        assert_eq!((id.as_str(), again.as_bytes()), ("2026a", key.as_bytes()));
        assert!(import("correct horse batterz", &backup).is_err());
        assert!(export("2026a", &key, secret, &backup).is_err());
        // The name belongs to the encrypted content.
        let text = std::fs::read_to_string(&backup).unwrap();
        std::fs::write(&backup, text.replace("2026a", "2026d")).unwrap();
        assert!(import(secret, &backup).is_err());
    }
}
