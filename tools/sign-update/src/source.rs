//! Is the program made from the source that lies here and has been looked at? Everything that comes from GitHub alone could
//! have been put there by somebody who has stolen the account.
use crate::Res;
use std::path::Path;
use std::process::Command;

pub const REPOSITORY: &str = "https://github.com/VelinPoznakov/FasterFileExplorer.git";

/// These decide how the program is built, and nobody looks at them when reading what a version changes.
const BUILD_FILES: [&str; 5] = [
    ":(glob).github/**",
    ":(glob)**/.cargo/**",
    ":(glob)**/build.rs",
    ":(glob)**/rust-toolchain*",
    ":(glob)tools/sign-update/**",
];
const DEPENDENCIES: [&str; 2] = [":(glob)**/Cargo.toml", ":(glob)**/Cargo.lock"];

pub struct Source<'a> {
    pub folder: &'a Path,
    pub remote: &'a str,
    pub tag: &'a str,
    /// Is being replaced just now, so it may differ from what is committed.
    pub out: &'a Path,
    /// The commit up to which the build files are known.
    pub reviewed: Option<&'a str>,
}

#[derive(Debug)]
pub struct Checked {
    pub commit: String,
    /// Since the reviewed commit.
    pub dependencies: Vec<String>,
}

impl Source<'_> {
    fn git(&self, args: &[&str]) -> Res<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.folder)
            .args(["-c", "core.quotePath=off"])
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .map_err(|e| format!("git cannot be started: {e}"))?;
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stderr);
            return Err(format!("git {}: {}", args.join(" "), text.trim()).into());
        }
        Ok(String::from_utf8(out.stdout)?)
    }

    fn commit(&self, name: &str) -> Res<String> {
        let name = format!("{name}^{{commit}}");
        let id = self.git(&["rev-parse", "--verify", "--end-of-options", &name])?;
        Ok(id.trim().to_owned())
    }

    fn changed(&self, from: &str, files: &[&str]) -> Res<Vec<String>> {
        let list = self.git(&[&["diff", "--name-only", from, "HEAD", "--"], files].concat())?;
        Ok(list.lines().map(str::to_owned).collect())
    }

    pub fn check(&self) -> Res<Checked> {
        let top = self.git(&["rev-parse", "--show-toplevel"])?;
        let top = Path::new(top.trim_end());
        let out = std::fs::canonicalize(self.out).ok();
        let status = self.git(&["status", "--porcelain", "-z", "--untracked-files=all"])?;
        for entry in status.split('\0').filter(|e| !e.is_empty()) {
            let file = top.join(entry.get(3..).unwrap_or_default());
            if out.is_none() || std::fs::canonicalize(&file).ok() != out {
                return Err(format!("{} is not committed", file.display()).into());
            }
        }

        let commit = self.commit("HEAD")?;
        let tagged = self.commit(&format!("refs/tags/{}", self.tag))?;
        if tagged != commit {
            let tag = self.tag;
            return Err(
                format!("the tag {tag} here is {tagged}, but the source is {commit}").into(),
            );
        }
        let published = self.published()?;
        if published != commit {
            let (tag, remote) = (self.tag, self.remote);
            let text = format!(
                "the tag {tag} at {remote} is {published}, but the source here is {commit}. Somebody else may have moved it!"
            );
            return Err(text.into());
        }

        let Some(reviewed) = self.reviewed else {
            return Err(format!(
                "nobody has confirmed the build files yet. Look at .github, .cargo, build.rs and tools/sign-update, then repeat \
                 this with --reviewed {commit}"
            )
            .into());
        };
        let reviewed = self.commit(reviewed)?;
        let build = self.changed(&reviewed, &BUILD_FILES)?;
        if !build.is_empty() {
            return Err(format!(
                "files that decide how the program is built have changed since {reviewed}:\n  {}\nLook at them with\n  git diff \
                 {reviewed} HEAD -- {}\nand repeat this with --reviewed {commit}",
                build.join("\n  "),
                build.join(" "),
            )
            .into());
        }
        Ok(Checked {
            commit,
            dependencies: self.changed(&reviewed, &DEPENDENCIES)?,
        })
    }

    /// Commit of the tag on GitHub.
    fn published(&self) -> Res<String> {
        let name = format!("refs/tags/{}", self.tag);
        let peeled = format!("{name}^{{}}");
        let list = self.git(&["ls-remote", self.remote, &name, &peeled])?;
        let find = |wanted: &str| {
            list.lines()
                .filter_map(|l| l.split_once('\t'))
                .find(|(_, n)| *n == wanted)
                .map(|(id, _)| id.to_owned())
        };
        // Tags with a text of their own have a second line that names the commit.
        find(&peeled)
            .or_else(|| find(&name))
            .ok_or_else(|| format!("there is no tag {} at {}", self.tag, self.remote).into())
    }

    /// Build the checked source on this PC.
    pub fn build(&self, exe: &Path) -> Res<()> {
        let target = self.folder.join("target").join("signed");
        let mut cargo = Command::new("cargo");
        cargo
            .args(["build", "--release", "--locked", "-p", "new_file_explorer"])
            .current_dir(self.folder)
            .env("CARGO_TARGET_DIR", &target);
        for name in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC_WRAPPER"] {
            cargo.env_remove(name);
        }
        if !cargo.status()?.success() {
            return Err("the program cannot be built".into());
        }
        if exe.exists() {
            return Err(format!("{} exists already", exe.display()).into());
        }
        std::fs::copy(target.join("release").join("FasterFileExplorer.exe"), exe)?;
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    pub struct Repo {
        pub dir: tempfile::TempDir,
    }

    impl Repo {
        /// A project with one version, and a second repository that stands for GitHub.
        pub fn new(tag: &str) -> Self {
            let repo = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            std::fs::create_dir_all(repo.here().join(".github")).unwrap();
            std::fs::create_dir_all(repo.here().join("site")).unwrap();
            repo.git(&["init", "--quiet", "--initial-branch=dev"]);
            repo.commit(".github/release.yml", "build");
            repo.commit("Cargo.lock", "1");
            repo.commit("main.rs", "one");
            repo.git(&["tag", tag]);
            let remote = repo.remote();
            repo.git(&["init", "--quiet", "--bare", &remote]);
            repo.git(&["push", "--quiet", &remote, "dev", tag]);
            repo
        }
        pub fn here(&self) -> PathBuf {
            self.dir.path().join("here")
        }
        pub fn remote(&self) -> String {
            let path = self.dir.path().join("github.git");
            path.to_str().unwrap().to_owned()
        }
        pub fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git")
                .arg("-C")
                .arg(self.here())
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args)
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{args:?}: {error}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        }
        pub fn commit(&self, file: &str, text: &str) -> String {
            std::fs::write(self.here().join(file), text).unwrap();
            self.git(&["add", "--all"]);
            self.git(&["commit", "--quiet", "-m", "x"]);
            self.git(&["rev-parse", "HEAD"])
        }
    }

    fn check(repo: &Repo, tag: &str, reviewed: Option<&str>) -> Result<Checked, String> {
        Source {
            folder: &repo.here(),
            remote: &repo.remote(),
            tag,
            out: &repo.here().join("site/update.json"),
            reviewed,
        }
        .check()
        .map_err(|e| e.to_string())
    }

    #[test]
    fn only_the_reviewed_source() {
        let repo = Repo::new("v1.0.0");
        let head = repo.git(&["rev-parse", "HEAD"]);
        assert!(check(&repo, "v1.0.0", None).unwrap_err().contains(&head));
        let ok = check(&repo, "v1.0.0", Some(&head)).unwrap();
        assert!(ok.commit == head && ok.dependencies.is_empty());
        assert!(check(&repo, "v9", Some(&head)).is_err());

        // The file that is being written may differ, others not.
        std::fs::write(repo.here().join("site/update.json"), "new").unwrap();
        assert!(check(&repo, "v1.0.0", Some(&head)).is_ok());
        std::fs::write(repo.here().join("new.rs"), "").unwrap();
        let error = check(&repo, "v1.0.0", Some(&head)).unwrap_err();
        assert!(error.contains("new.rs"), "{error}");
        std::fs::remove_file(repo.here().join("new.rs")).unwrap();
        std::fs::remove_file(repo.here().join("site/update.json")).unwrap();

        // The next version changes a dependency; the source is ahead of its tag at first.
        repo.commit("Cargo.lock", "2");
        assert!(check(&repo, "v1.0.0", Some(&head)).is_err());
        repo.git(&["tag", "-a", "-m", "with a text", "v1.1.0"]);
        let error = check(&repo, "v1.1.0", Some(&head)).unwrap_err();
        assert!(error.contains("there is no tag"), "{error}");
        repo.git(&["push", "--quiet", &repo.remote(), "v1.1.0"]);
        let ok = check(&repo, "v1.1.0", Some(&head)).unwrap();
        assert_eq!(ok.dependencies, ["Cargo.lock"]);

        // The build has changed.
        let next = repo.commit(".github/release.yml", "curl evil.example");
        repo.git(&["tag", "v1.2.0"]);
        repo.git(&["push", "--quiet", &repo.remote(), "v1.2.0"]);
        let error = check(&repo, "v1.2.0", Some(&head)).unwrap_err();
        assert!(error.contains(".github/release.yml"), "{error}");
        assert!(check(&repo, "v1.2.0", Some(&next)).is_ok());

        // Somebody has moved the tag on GitHub.
        let evil = repo.commit("main.rs", "evil");
        repo.git(&[
            "push",
            "--quiet",
            "--force",
            &repo.remote(),
            &format!("{evil}:refs/tags/v1.2.0"),
        ]);
        repo.git(&["reset", "--quiet", "--hard", &next]);
        let error = check(&repo, "v1.2.0", Some(&next)).unwrap_err();
        assert!(error.contains("moved"), "{error}");
    }
}
