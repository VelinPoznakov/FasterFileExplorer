//! Creates the keys for updates and signs the description of a new version. How to publish: README.md in this folder.
mod keys;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use fx_update::config::{DOWNLOADS, KEYS};
use fx_update::manifest::{
    self, Envelope, MAX_ENVELOPE, MAX_NOTE_CHARS, MAX_NOTES, MAX_PROGRAM, Manifest, PublicKey,
    Signed, Version,
};
use keys::Store;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::core::{HSTRING, w};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "\
Usage: sign-update <command>

  keygen <name>                 Create a key and print the line for KEYS in crates/update/src/config.rs
  public <name>                 Print that line again
  export <name> <file>          Backup of the private key, encrypted with a passphrase
  import <file>                 Take a key from a backup
  sign                          Sign the description of a version
      --key <name>              Private key to use; may be given twice
      --exe <file>              The published program, downloaded from the release
      --version <x.y.z>         Its version
      --note <text>             What is new, up to 3 times
      --out <file>              Usually site/update.json; the serial number continues from there
      --tag <tag>               Default: v<version>
      --file <name>             Name in the release. Default: name of --exe
      --min-version <x.y.z>     Older programs only show a link. Default: 0.2.0
      --serial <n>              Default: the one in --out plus 1
      --withdraw                Allow a version that is not newer than the one in --out
      --downloads <address>     Only for rehearsals
  verify <update.json> [exe]    Check with the keys in the program
      --public <name>=<key>     Check with this key instead
      --downloads <address>     Only for rehearsals

  --store <folder>              Where the private keys are. Default: %APPDATA%\\FasterFileExplorer signing keys";

fn main() {
    if let Err(e) = run(std::env::args().skip(1).collect()) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

/// Command line: words, and options with one value each.
#[derive(Default)]
struct Args {
    words: Vec<String>,
    options: Vec<(String, String)>,
    withdraw: bool,
}

impl Args {
    fn parse(args: Vec<String>) -> Res<Self> {
        const OPTIONS: [&str; 12] = [
            "store",
            "key",
            "exe",
            "version",
            "note",
            "out",
            "tag",
            "file",
            "min-version",
            "serial",
            "downloads",
            "public",
        ];
        let mut out = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.strip_prefix("--") {
                None => out.words.push(arg),
                Some("withdraw") => out.withdraw = true,
                Some(name) if OPTIONS.contains(&name) => {
                    let value = args.next().ok_or(format!("--{name} needs a value"))?;
                    out.options.push((name.to_owned(), value));
                }
                Some(_) => return Err(format!("unknown option {arg}").into()),
            }
        }
        Ok(out)
    }
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = move |(n, v): &'a (String, String)| (n == name).then_some(v.as_str());
        self.options.iter().filter_map(named)
    }
    fn get<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        self.all(name).last()
    }
    fn need<'a>(&'a self, name: &'a str) -> Res<&'a str> {
        Ok(self.get(name).ok_or(format!("--{name} is missing"))?)
    }
}

fn run(args: Vec<String>) -> Res<()> {
    let args = Args::parse(args)?;
    let store = match args.get("store") {
        Some(folder) => Store(folder.into()),
        None => Store::of_this_user()?,
    };
    let words: Vec<&str> = args.words.iter().map(String::as_str).collect();
    match words[..] {
        ["keygen", id] => {
            let key = keys::generate()?;
            store.save(id, &key)?;
            eprintln!("Created in {}", store.0.display());
            eprintln!("Now make a backup: sign-update export {id} <file on another disk>");
            println!("{}", line(id, &key));
        }
        ["public", id] => println!("{}", line(id, &store.load(id)?)),
        ["export", id, file] => {
            let key = store.load(id)?;
            let passphrase = keys::ask("Passphrase for the backup")?;
            if *passphrase != *keys::ask("The same again")? {
                return Err("the two are different".into());
            }
            keys::export(id, &key, &passphrase, Path::new(file))?;
            eprintln!("Written to {file}. Without the passphrase it is worthless.");
        }
        ["import", file] => {
            let (id, key) = keys::import(&keys::ask("Passphrase")?, Path::new(file))?;
            store.save(&id, &key)?;
            println!("{}", line(&id, &key));
        }
        ["sign"] => sign(&args, &store)?,
        ["verify", file] => verify(&args, Path::new(file), None)?,
        ["verify", file, exe] => verify(&args, Path::new(file), Some(Path::new(exe)))?,
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn public(key: &SigningKey) -> String {
    STANDARD.encode(key.verifying_key().to_bytes())
}

fn line(id: &str, key: &SigningKey) -> String {
    format!("(\"{id}\", \"{}\"),", public(key))
}

fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sign(args: &Args, store: &Store) -> Res<()> {
    let exe = Path::new(args.need("exe")?);
    let out = PathBuf::from(args.need("out")?);
    let version: Version = args.need("version")?.parse()?;
    let downloads = args.get("downloads").unwrap_or(DOWNLOADS);
    let mut signers = Vec::new();
    for id in args.all("key") {
        signers.push((id, store.load(id)?));
    }
    if signers.is_empty() {
        return Err("--key is missing".into());
    }

    let program = std::fs::read(exe)?;
    if program.len() as u64 > MAX_PROGRAM {
        return Err("the program is too large".into());
    }
    let found = file_version(exe)?;
    if found != version {
        return Err(format!("{} is version {found}, not {version}", exe.display()).into());
    }
    // Otherwise this would be the last version that users get.
    for (id, key) in &signers {
        let text = public(key);
        if !program.windows(text.len()).any(|w| w == text.as_bytes()) {
            return Err(format!("the program does not contain the public key {id}").into());
        }
    }

    let before = previous(&out)?;
    if let Some(before) = &before
        && before.version >= version
        && !args.withdraw
    {
        let old = before.version;
        return Err(format!("{old} is published already; to go back use --withdraw").into());
    }
    let next = before.map_or(1, |m| m.serial + 1);
    let serial = match args.get("serial") {
        Some(text) => text.parse()?,
        None => next,
    };
    if serial < next {
        return Err(format!("the serial number has to be at least {next}").into());
    }
    let tag = args.get("tag").map_or(format!("v{version}"), str::to_owned);
    if tag != format!("v{version}") && tag != format!("v{version}-beta") {
        return Err(format!("the tag {tag} does not belong to version {version}").into());
    }
    let name = match args.get("file") {
        Some(name) => name,
        None => exe
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("bad file name")?,
    };
    let notes: Vec<String> = args.all("note").map(str::to_owned).collect();
    if notes.len() > MAX_NOTES || notes.iter().any(|n| n.chars().count() > MAX_NOTE_CHARS) {
        return Err(format!("at most {MAX_NOTES} notes of {MAX_NOTE_CHARS} characters").into());
    }
    let manifest = Manifest {
        serial,
        version,
        min_version: args.get("min-version").unwrap_or("0.2.0").parse()?,
        url: format!("{downloads}{tag}/{name}"),
        size: program.len() as u64,
        sha256: sha256(&program),
        notes,
    };
    let payload = serde_json::to_string(&manifest)?;
    let message = manifest::message(&payload);
    let mut signatures = Vec::new();
    let mut check = Vec::new();
    for (id, key) in &signers {
        signatures.push(Signed {
            key: (*id).to_owned(),
            sig: STANDARD.encode(key.sign(&message).to_bytes()),
        });
        check.push(PublicKey::new(id, &public(key)).ok_or("unusable key")?);
    }
    let envelope = serde_json::to_vec(&Envelope {
        payload,
        signatures,
    })?;
    // Exactly what the program will do with it. Every single signature has to be good.
    for key in check {
        if manifest::verify(&envelope, &[key], downloads)? != manifest {
            return Err("the notes contain characters that the program does not show".into());
        }
    }
    let part = out.with_extension("part");
    std::fs::write(&part, &envelope)?;
    std::fs::rename(&part, &out)?;
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    println!("Written to {}", out.display());
    Ok(())
}

/// The description that is replaced now. Only its numbers matter here, so the signature is not checked.
fn previous(file: &Path) -> Res<Option<Manifest>> {
    match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(bytes) => {
            let envelope: Envelope = serde_json::from_slice(&bytes)?;
            Ok(Some(serde_json::from_str(&envelope.payload)?))
        }
    }
}

fn verify(args: &Args, file: &Path, exe: Option<&Path>) -> Res<()> {
    let mut keys = Vec::new();
    for text in args.all("public") {
        let (id, key) = text.split_once('=').ok_or("--public <name>=<key>")?;
        keys.push(PublicKey::new(id, key).ok_or("this is not a public key")?);
    }
    if keys.is_empty() {
        keys.extend(KEYS.iter().filter_map(|(id, key)| PublicKey::new(id, key)));
    }
    if keys.is_empty() {
        return Err("no key is embedded yet; use --public".into());
    }
    if std::fs::metadata(file)?.len() > MAX_ENVELOPE {
        return Err("the file is too large".into());
    }
    let downloads = args.get("downloads").unwrap_or(DOWNLOADS);
    let manifest = manifest::verify(&std::fs::read(file)?, &keys, downloads)?;
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    if let Some(exe) = exe {
        let program = std::fs::read(exe)?;
        if program.len() as u64 != manifest.size || sha256(&program) != manifest.sha256 {
            return Err(format!("{} is not the program described there", exe.display()).into());
        }
        println!("{} is the program described there.", exe.display());
    }
    println!("The signature is valid.");
    Ok(())
}

/// From the resources of the program.
fn file_version(exe: &Path) -> Res<Version> {
    let name = HSTRING::from(exe);
    // SAFETY: the buffer has the size Windows asked for, is aligned for the structure and outlives the pointer into it.
    let info = unsafe {
        let size = GetFileVersionInfoSizeW(&name, None);
        if size == 0 {
            return Err(format!("{} has no version", exe.display()).into());
        }
        let mut data = vec![0u64; (size as usize).div_ceil(8)];
        GetFileVersionInfoW(&name, None, size, data.as_mut_ptr().cast())?;
        let mut info = std::ptr::null_mut();
        let mut len = 0;
        let found = VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut info, &mut len);
        if !found.as_bool() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return Err(format!("{} has no version", exe.display()).into());
        }
        info.cast::<VS_FIXEDFILEINFO>().read_unaligned()
    };
    let (high, low) = (info.dwFileVersionMS, info.dwFileVersionLS);
    Ok(Version(high >> 16, high & 0xffff, low >> 16))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(args: &[&str]) -> Res<()> {
        run(args.iter().map(|&a| a.to_owned()).collect())
    }

    /// This test program has no version of its own, but one of Windows has.
    #[test]
    fn sign_and_verify() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let (store, out, exe) = (at("keys"), at("update.json"), at("App.exe"));
        call(&["keygen", "a", "--store", &store]).unwrap();
        call(&["keygen", "b", "--store", &store]).unwrap();
        assert!(call(&["keygen", "a", "--store", &store]).is_err());
        let key = |id: &str| public(&Store(store.clone().into()).load(id).unwrap());
        let windows = std::env::var("SystemRoot").unwrap();
        let mut program = std::fs::read(format!("{windows}\\System32\\where.exe")).unwrap();
        std::fs::write(&exe, &program).unwrap();
        let version = file_version(Path::new(&exe)).unwrap().to_string();
        let sign = |more: &[&str]| {
            let base = [
                "sign", "--store", &store, "--key", "a", "--exe", &exe, "--out", &out,
            ];
            call(&[&base, more].concat())
        };
        let missing_key = sign(&["--version", &version]).unwrap_err().to_string();
        assert!(missing_key.contains("public key"), "{missing_key}");
        program.extend_from_slice(format!("{} {}", key("a"), key("b")).as_bytes());
        std::fs::write(&exe, &program).unwrap();
        assert!(sign(&["--version", "0.0.1"]).is_err());
        assert!(sign(&["--version", &version, "--tag", "v9"]).is_err());
        assert!(!Path::new(&out).exists());
        sign(&["--version", &version, "--key", "b", "--note", "Faster"]).unwrap();
        assert!(sign(&["--version", &version]).is_err());
        sign(&["--version", &version, "--withdraw"]).unwrap();
        assert_eq!(previous(Path::new(&out)).unwrap().unwrap().serial, 2);
        assert!(sign(&["--version", &version, "--withdraw", "--serial", "2"]).is_err());

        let public = format!("a={}", key("a"));
        call(&["verify", &out, &exe, "--public", &public]).unwrap();
        let other = format!("a={}", key("b"));
        assert!(call(&["verify", &out, "--public", &other]).is_err());
        assert!(call(&["verify", &out, &out, "--public", &public]).is_err());
        assert!(call(&["sign", "--nonsense"]).is_err());
        assert!(call(&[]).is_err());
    }
}
