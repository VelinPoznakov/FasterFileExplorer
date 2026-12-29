//! Creates the keys for updates and signs the description of a new version. How to publish: README.md in this folder.
mod check;
mod keys;
mod source;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use fx_update::Config;
use fx_update::config::{DOWNLOADS, KEYS};
use fx_update::manifest::{
    self, Envelope, MAX_ENVELOPE, MAX_NOTE_CHARS, MAX_NOTES, MAX_PROGRAM, Manifest, PublicKey,
    Signed, Version,
};
use keys::Store;
use sha2::{Digest, Sha256};
use source::{REPOSITORY, Source};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::core::{HSTRING, w};
use zeroize::Zeroizing;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "\
Usage: sign-update <command>

  keygen <name>                 Create a key and print the line for KEYS in crates/update/src/config.rs
      --passphrase              Ask for a passphrase whenever the key is used
  public <name>                 Print that line again
  export <name> <file>          Backup of the private key, encrypted with a passphrase
  import <file>                 Take a key from a backup; also with --passphrase
  sign                          Sign the description of a version, after checking the source it was built from
      --key <name>              Private key to use; may be given twice
      --exe <file>              The published program, downloaded from the release
      --version <x.y.z>         Its version
      --note <text>             What is new, up to 3 times
      --out <file>              Usually site/update.json
      --reviewed <commit>       You have looked at the files that decide how the program is built, up to this commit.
                                Remembered for the next time
      --build                   Do not trust GitHub's build: build the program here and write it to --exe, for uploading
      --source <folder>         The checked out source of this version. Default: this project
      --tag <tag>               Default: v<version>
      --file <name>             Name in the release. Default: name of --exe
      --min-version <x.y.z>     Older programs only show a link. Default: 0.2.0
      --serial <n>              Default: one more than ever before
      --allow-jump              Allow a serial number that is more than 1000 higher
      --withdraw                Go back to an older version
      --remote <address>        Default: the project on GitHub
      --downloads <address>     Only for rehearsals; the source is not checked then
  verify <update.json> [exe]    Check with the keys in the program
      --public <name>=<key>     Check with this key instead
      --downloads <address>     Only for rehearsals
  check <update.json>           Download what users will get and compare it with this file
      --before                  Only the program, because the website is not published yet
      --public <name>=<key>     Check with this key instead

  --store <folder>              Where the private keys are. Default: %APPDATA%\\FasterFileExplorer signing keys";

fn main() {
    if let Err(e) = run(std::env::args().skip(1).collect()) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

/// Command line: words, options with one value each, and switches.
#[derive(Default)]
struct Args {
    words: Vec<String>,
    options: Vec<(String, String)>,
    switches: Vec<String>,
}

impl Args {
    fn parse(args: Vec<String>) -> Res<Self> {
        const OPTIONS: [&str; 15] = [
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
            "reviewed",
            "source",
            "remote",
        ];
        const SWITCHES: [&str; 5] = ["withdraw", "allow-jump", "build", "passphrase", "before"];
        let mut out = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.strip_prefix("--") {
                None => out.words.push(arg),
                Some(name) if SWITCHES.contains(&name) => out.switches.push(name.to_owned()),
                Some(name) if OPTIONS.contains(&name) => {
                    let value = args.next().ok_or(format!("--{name} needs a value"))?;
                    out.options.push((name.to_owned(), value));
                }
                Some(_) => return Err(format!("unknown option {arg}").into()),
            }
        }
        Ok(out)
    }
    fn is(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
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
            store.save(
                id,
                &key,
                new_passphrase(&args)?.as_deref().map(String::as_str),
            )?;
            eprintln!("Created in {}", store.0.display());
            eprintln!("Now make a backup: sign-update export {id} <file on another disk>");
            println!("{}", line(id, &key));
        }
        ["public", id] => println!("{}", line(id, &store.load(id)?)),
        ["export", id, file] => {
            let key = store.load(id)?;
            let passphrase = keys::ask_new("Passphrase for the backup")?;
            keys::export(id, &key, &passphrase, Path::new(file))?;
            eprintln!("Written to {file}. Without the passphrase it is worthless.");
        }
        ["import", file] => {
            let (id, key) = keys::import(&keys::ask("Passphrase of the backup")?, Path::new(file))?;
            store.save(
                &id,
                &key,
                new_passphrase(&args)?.as_deref().map(String::as_str),
            )?;
            println!("{}", line(&id, &key));
        }
        ["sign"] => sign(&args, &store)?,
        ["check", file] => {
            let keys = public_keys(&args)?;
            let client = Config::client();
            check::check(&client, Path::new(file), &keys, args.is("before"))?;
        }
        ["verify", file] => verify(&args, Path::new(file), None)?,
        ["verify", file, exe] => verify(&args, Path::new(file), Some(Path::new(exe)))?,
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn new_passphrase(args: &Args) -> Res<Option<Zeroizing<String>>> {
    args.is("passphrase")
        .then(|| keys::ask_new("Passphrase for using the key"))
        .transpose()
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
    let tag = args.get("tag").map_or(format!("v{version}"), str::to_owned);
    if tag != format!("v{version}") && tag != format!("v{version}-beta") {
        return Err(format!("the tag {tag} does not belong to version {version}").into());
    }
    let mut signers = Vec::new();
    for id in args.all("key") {
        signers.push((id, store.load(id)?));
    }
    if signers.is_empty() {
        return Err("--key is missing".into());
    }
    let mut own_keys = Vec::new();
    for (id, key) in &signers {
        own_keys.push(PublicKey::new(id, &public(key)).ok_or("unusable key")?);
    }

    // The file that is replaced came from GitHub, too: nothing in it counts unless we have signed it ourselves.
    let mut known = embedded_keys();
    known.extend(given_keys(args)?);
    known.extend(own_keys.iter().cloned());
    let before = previous(&out, &known, downloads)?;
    if let Some(old) = before.as_ref().map(|m| m.version)
        && old > version
        && !args.is("withdraw")
    {
        return Err(format!("{old} is published already; to go back use --withdraw").into());
    }
    let serial = next_serial(
        before
            .as_ref()
            .map_or(0, |m| m.serial)
            .max(store.last_serial()?),
        args.get("serial"),
        args.is("allow-jump"),
    )?;

    let rehearsal = downloads != DOWNLOADS;
    let source = PathBuf::from(
        args.get("source")
            .unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")),
    );
    let remembered = store.reviewed()?;
    let source = Source {
        folder: &source,
        remote: args.get("remote").unwrap_or(REPOSITORY),
        tag: &tag,
        out: &out,
        reviewed: args.get("reviewed").or(remembered.as_deref()),
    };
    // The same program once more, only with a new date or other notes: it has been checked when it was signed first.
    let again = |program: &[u8]| {
        before
            .as_ref()
            .is_some_and(|m| m.version == version && m.sha256 == sha256(program))
    };
    let checked = if rehearsal || (!args.is("build") && again(&std::fs::read(exe)?)) {
        None
    } else {
        Some(source.check()?)
    };
    if args.is("build") {
        if rehearsal {
            return Err("--build is not for rehearsals".into());
        }
        source.build(exe)?;
    }

    let program = std::fs::read(exe)?;
    if program.len() as u64 > MAX_PROGRAM {
        return Err("the program is too large".into());
    }
    if before.as_ref().is_some_and(|m| m.version == version) && !again(&program) {
        return Err(format!("another program has been published as {version} already").into());
    }
    let found = file_version(exe)?;
    if found != version {
        return Err(format!("{} is version {found}, not {version}", exe.display()).into());
    }
    if subsystem(&program) != Some(WINDOWS_PROGRAM) {
        return Err("this is not a finished build: it would open a console window".into());
    }
    // Otherwise this would be the last version that users get.
    for (id, key) in &signers {
        let text = public(key);
        if !program.windows(text.len()).any(|w| w == text.as_bytes()) {
            return Err(format!("the program does not contain the public key {id}").into());
        }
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
        signed: fx_update::state::now(),
    };
    let payload = serde_json::to_string(&manifest)?;
    let message = manifest::message(&payload);
    let signatures = signers
        .iter()
        .map(|(id, key)| Signed {
            key: (*id).to_owned(),
            sig: STANDARD.encode(key.sign(&message).to_bytes()),
        })
        .collect();
    let envelope = serde_json::to_vec(&Envelope {
        payload,
        signatures,
    })?;
    // Exactly what the program will do with it. Every single signature has to be good.
    for key in own_keys {
        if manifest::verify(&envelope, &[key], downloads)? != manifest {
            return Err("the notes contain characters that the program does not show".into());
        }
    }
    // First the number: if something fails after this, one is left out, but none is used twice.
    store.set_last_serial(serial)?;
    if let Some(checked) = &checked {
        store.set_reviewed(&checked.commit)?;
    }
    let part = out.with_extension("part");
    std::fs::write(&part, &envelope)?;
    std::fs::rename(&part, &out)?;
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    println!("Written to {}\n", out.display());
    println!("{}", trusted(checked.as_ref(), args.is("build"), rehearsal));
    Ok(())
}

/// What the signature vouches for, and whom it takes at their word.
fn trusted(checked: Option<&source::Checked>, built_here: bool, rehearsal: bool) -> String {
    let Some(checked) = checked else {
        return if rehearsal {
            "A rehearsal: nothing has been checked, and released programs do not accept this."
                .into()
        } else {
            "The same program as before, so its source was not checked again.".into()
        };
    };
    let mut text = format!(
        "Checked: the tag here and on GitHub is commit {}, everything is committed, and you know the build files.\n",
        checked.commit
    );
    if !checked.dependencies.is_empty() {
        let list = checked.dependencies.join(", ");
        text += &format!("Look once more: these name the libraries and have changed: {list}\n");
    }
    text +=
        "Trusted without a check: this PC, the Rust compiler and the libraries in Cargo.lock.\n";
    text += if built_here {
        "The program was built here. Now upload exactly this file to the release, then run: sign-update check <file> --before"
    } else {
        "Trusted as well: GitHub's machine has built the program from this commit and nothing else. Whoever controls the GitHub \
         account or GitHub itself could deceive you there. With --build you do not need that trust."
    };
    text
}

fn next_serial(highest: u64, wanted: Option<&str>, allow_jump: bool) -> Res<u64> {
    let next = highest
        .checked_add(1)
        .ok_or("there are no serial numbers left")?;
    let Some(wanted) = wanted else {
        return Ok(next);
    };
    let wanted: u64 = wanted.parse()?;
    if wanted < next {
        return Err(format!("the serial number has to be at least {next}").into());
    }
    if wanted - next > 1000 && !allow_jump {
        return Err(
            "programs never accept a smaller serial number again; if you mean it, add --allow-jump"
                .into(),
        );
    }
    Ok(wanted)
}

/// The description that is replaced now.
fn previous(file: &Path, keys: &[PublicKey], downloads: &str) -> Res<Option<Manifest>> {
    match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(bytes) => match manifest::verify(&bytes, keys, downloads) {
            Ok(m) => Ok(Some(m)),
            Err(e) => Err(format!(
                "{} is not from you: {e}. Find out who has changed it before you go on",
                file.display()
            )
            .into()),
        },
    }
}

fn embedded_keys() -> Vec<PublicKey> {
    KEYS.iter()
        .filter_map(|(id, key)| PublicKey::new(id, key))
        .collect()
}

fn given_keys(args: &Args) -> Res<Vec<PublicKey>> {
    let mut keys = Vec::new();
    for text in args.all("public") {
        let (id, key) = text.split_once('=').ok_or("--public <name>=<key>")?;
        keys.push(PublicKey::new(id, key).ok_or("this is not a public key")?);
    }
    Ok(keys)
}

/// Those on the command line or else those in the program.
fn public_keys(args: &Args) -> Res<Vec<PublicKey>> {
    let mut keys = given_keys(args)?;
    if keys.is_empty() {
        keys = embedded_keys();
    }
    if keys.is_empty() {
        return Err("no key is embedded yet; use --public".into());
    }
    Ok(keys)
}

fn read_envelope(file: &Path) -> Res<Vec<u8>> {
    if std::fs::metadata(file)?.len() > MAX_ENVELOPE {
        return Err("the file is too large".into());
    }
    Ok(std::fs::read(file)?)
}

fn verify(args: &Args, file: &Path, exe: Option<&Path>) -> Res<()> {
    let keys = public_keys(args)?;
    let downloads = args.get("downloads").unwrap_or(DOWNLOADS);
    let manifest = manifest::verify(&read_envelope(file)?, &keys, downloads)?;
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

const WINDOWS_PROGRAM: u16 = 2;

/// Of the executable format: 2 = with windows, 3 = for the console, as in development builds.
fn subsystem(program: &[u8]) -> Option<u16> {
    let number = |at: usize, len: usize| program.get(at..at.checked_add(len)?);
    let pe = u32::from_le_bytes(number(0x3c, 4)?.try_into().ok()?) as usize;
    if number(pe, 4)? != b"PE\0\0" {
        return None;
    }
    Some(u16::from_le_bytes(
        number(pe.checked_add(24 + 68)?, 2)?.try_into().ok()?,
    ))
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
    use source::tests::Repo;

    fn call(args: &[&str]) -> Result<(), String> {
        run(args.iter().map(|&a| a.to_owned()).collect()).map_err(|e| e.to_string())
    }

    /// This test program has no version of its own, but one of Windows has. It only lacks our keys and is for the console.
    struct World {
        dir: tempfile::TempDir,
        repo: Repo,
        version: String,
        program: Vec<u8>,
    }

    impl World {
        fn new() -> Self {
            let windows = std::env::var("SystemRoot").unwrap();
            let original = format!("{windows}\\System32\\where.exe");
            let mut program = std::fs::read(original).unwrap();
            // Of its own files Windows tells another version than of copies.
            let dir = tempfile::tempdir().unwrap();
            let copy = dir.path().join("copy.exe");
            std::fs::write(&copy, &program).unwrap();
            let version = file_version(&copy).unwrap().to_string();
            assert_eq!(subsystem(&program), Some(3));
            let pe = u32::from_le_bytes(program[0x3c..0x40].try_into().unwrap()) as usize;
            program[pe + 92] = 2;
            let world = Self {
                dir,
                repo: Repo::new(&format!("v{version}")),
                version,
                program,
            };
            for id in ["a", "b"] {
                call(&["keygen", id, "--store", &world.at("keys")]).unwrap();
            }
            world.write(&world.with_keys());
            world
        }
        fn at(&self, name: &str) -> String {
            self.dir.path().join(name).to_str().unwrap().to_owned()
        }
        fn out(&self) -> String {
            let path = self.repo.here().join("site").join("update.json");
            path.to_str().unwrap().to_owned()
        }
        fn key(&self, id: &str) -> String {
            public(&Store(self.at("keys").into()).load(id).unwrap())
        }
        fn with_keys(&self) -> Vec<u8> {
            let keys = format!("{} {}", self.key("a"), self.key("b"));
            [&self.program[..], keys.as_bytes()].concat()
        }
        fn write(&self, program: &[u8]) {
            std::fs::write(self.at("App.exe"), program).unwrap();
        }
        fn sign_plain(&self, more: &[&str]) -> Result<(), String> {
            let (here, remote) = (self.repo.here(), self.repo.remote());
            let (store, exe, out) = (self.at("keys"), self.at("App.exe"), self.out());
            let base = [
                "sign",
                "--store",
                &store,
                "--key",
                "a",
                "--exe",
                &exe,
                "--out",
                &out,
                "--source",
                here.to_str().unwrap(),
                "--remote",
                &remote,
            ];
            call(&[&base, more].concat())
        }
        fn sign(&self, more: &[&str]) -> Result<(), String> {
            let head = self.repo.git(&["rev-parse", "HEAD"]);
            let base = ["--version", &self.version, "--reviewed", &head];
            self.sign_plain(&[&base, more].concat())
        }
        fn serial(&self) -> u64 {
            let text = std::fs::read(self.out()).unwrap();
            let envelope: Envelope = serde_json::from_slice(&text).unwrap();
            let manifest: Manifest = serde_json::from_str(&envelope.payload).unwrap();
            assert!(manifest.signed > 1_700_000_000);
            manifest.serial
        }
    }

    #[test]
    fn sign_and_verify() {
        let w = World::new();
        assert!(call(&["keygen", "a", "--store", &w.at("keys")]).is_err());
        w.write(&w.program);
        assert!(w.sign(&[]).unwrap_err().contains("public key"));
        let mut console = w.with_keys();
        let pe = u32::from_le_bytes(console[0x3c..0x40].try_into().unwrap()) as usize;
        console[pe + 92] = 3;
        w.write(&console);
        assert!(w.sign(&[]).unwrap_err().contains("console"));
        w.write(&w.with_keys());
        assert!(w.sign_plain(&["--version", "0.0.1"]).is_err());
        assert!(w.sign(&["--tag", "v9"]).is_err());
        assert!(!Path::new(&w.out()).exists());
        w.sign(&["--key", "b", "--note", "Faster"]).unwrap();
        assert_eq!(w.serial(), 1);

        let (out, exe) = (w.out(), w.at("App.exe"));
        let public = format!("a={}", w.key("a"));
        call(&["verify", &out, &exe, "--public", &public]).unwrap();
        let other = format!("a={}", w.key("b"));
        assert!(call(&["verify", &out, "--public", &other]).is_err());
        assert!(call(&["verify", &out, &out, "--public", &public]).is_err());
        assert!(call(&["sign", "--nonsense"]).is_err());
        assert!(call(&[]).is_err());
        assert_eq!(subsystem(b"MZ"), None);
        assert_eq!(subsystem(&[0xff; 64]), None);
    }

    #[test]
    fn once_more_and_never_something_else() {
        let w = World::new();
        w.sign(&[]).unwrap();
        // The same program needs no check of the source, wherever that is by now.
        w.repo.commit("main.rs", "later");
        w.sign_plain(&["--version", &w.version, "--note", "Other"])
            .unwrap();
        assert_eq!(w.serial(), 2);
        w.write(&[&w.with_keys()[..], b"x"].concat());
        let error = w.sign(&[]).unwrap_err();
        assert!(error.contains("the tag"), "{error}");
        let published = std::fs::read(w.out()).unwrap();
        w.repo.git(&["reset", "--quiet", "--hard", "HEAD~1"]);
        std::fs::create_dir_all(w.repo.here().join("site")).unwrap();
        std::fs::write(w.out(), published).unwrap();
        let error = w.sign(&[]).unwrap_err();
        assert!(error.contains("another program"), "{error}");
        assert_eq!(w.serial(), 2);
    }

    #[test]
    fn source_is_checked() {
        let w = World::new();
        let error = w.sign_plain(&["--version", &w.version]).unwrap_err();
        assert!(error.contains("--reviewed"), "{error}");
        std::fs::write(w.repo.here().join("extra.rs"), "").unwrap();
        assert!(w.sign(&[]).unwrap_err().contains("not committed"));
        std::fs::remove_file(w.repo.here().join("extra.rs")).unwrap();
        w.sign(&[]).unwrap();
        // Remembered from now on.
        let reviewed = Store(w.at("keys").into()).reviewed().unwrap();
        assert_eq!(reviewed, Some(w.repo.git(&["rev-parse", "HEAD"])));
    }

    /// What a stolen GitHub account commits: it must not make us use up the serial numbers.
    #[test]
    fn previous_file_from_somebody_else() {
        let w = World::new();
        for serial in [5, u64::MAX - 1, u64::MAX] {
            let payload = format!(
                r#"{{"serial":{serial},"version":"0.0.1","min_version":"0.0.1","url":"","size":1,"sha256":""}}"#
            );
            let signatures = Vec::new();
            let text = serde_json::to_vec(&Envelope {
                payload,
                signatures,
            });
            std::fs::write(w.out(), text.unwrap()).unwrap();
            let error = w.sign(&[]).unwrap_err();
            assert!(error.contains("not from you"), "{error}");
        }
        // An old one of ours is genuine, but its number has been used already.
        std::fs::remove_file(w.out()).unwrap();
        w.sign(&[]).unwrap();
        let first = std::fs::read(w.out()).unwrap();
        w.sign(&[]).unwrap();
        std::fs::write(w.out(), first).unwrap();
        w.sign(&[]).unwrap();
        assert_eq!(w.serial(), 3);
        std::fs::remove_file(w.out()).unwrap();
        w.sign(&[]).unwrap();
        assert_eq!(w.serial(), 4);
        assert!(w.sign(&["--serial", "4"]).is_err());
        assert!(w.sign(&["--serial", "2000"]).is_err());
        w.sign(&["--serial", "2000", "--allow-jump"]).unwrap();
        assert_eq!(w.serial(), 2000);
    }

    #[test]
    fn serial_numbers() {
        let next = |highest, wanted, jump| next_serial(highest, wanted, jump).ok();
        assert_eq!(next(0, None, false), Some(1));
        assert_eq!(next(u64::MAX, None, true), None);
        assert_eq!(next(5, Some("5"), true), None);
        assert_eq!(next(5, Some("1006"), false), Some(1006));
        assert_eq!(next(5, Some("1007"), false), None);
        assert_eq!(next(5, Some("1007"), true), Some(1007));
        assert_eq!(next(5, Some("x"), true), None);
    }
}
