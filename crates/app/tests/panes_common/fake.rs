//! Stand-in for the file-operation engine: plain `std::fs`, no shell, and a "Recycle Bin" that is a temporary folder.
//! Tests must never touch the user's real one. Conflicts are errors, except where `keep_both` asks for a new name.
use fx_core::ops::{OpError, OpHandle, OpOutcome, OpRecord, OpRequest, Wake};
use fx_core::rename::unique_name;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

pub type Runner = Arc<dyn Fn(OpRequest, isize, Wake) -> OpHandle + Send + Sync>;

pub fn runner() -> Runner {
    let bin = Arc::new(tempfile::tempdir().expect("temporary folder"));
    Arc::new(move |request, _, wake| {
        let (tx, outcome) = crossbeam_channel::bounded(1);
        let bin = bin.clone();
        std::thread::spawn(move || {
            let mut done = OpOutcome::default();
            run(request, bin.path(), &mut done);
            let _ = tx.send(done);
            wake();
        });
        OpHandle {
            progress: Arc::default(),
            control: Arc::default(),
            outcome,
        }
    })
}

fn free(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    dir.join(unique_name(name, is_dir, &|n| dir.join(n).exists()))
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    if !from.is_dir() {
        return fs::copy(from, to).map(drop);
    }
    fs::create_dir(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        copy_tree(&e.path(), &to.join(e.file_name()))?;
    }
    Ok(())
}

fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let same = from
        .to_string_lossy()
        .eq_ignore_ascii_case(&to.to_string_lossy());
    if to.exists() && !same {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

fn run(request: OpRequest, bin: &Path, out: &mut OpOutcome) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut note = |path: &Path, result: io::Result<OpRecord>| match result {
        Ok(record) => out.records.push(record),
        Err(e) => out.errors.push(OpError {
            path: path.into(),
            message: e.to_string(),
        }),
    };
    let leaf = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    match request {
        OpRequest::Copy {
            sources,
            dest_dir,
            keep_both,
        } => {
            for from in sources {
                let name = leaf(&from);
                let to = if keep_both {
                    free(&dest_dir, &name, from.is_dir())
                } else {
                    dest_dir.join(name)
                };
                let result = if to.exists() {
                    Err(io::ErrorKind::AlreadyExists.into())
                } else {
                    copy_tree(&from, &to)
                };
                note(
                    &from,
                    result.map(|()| OpRecord::Copied {
                        from: from.clone(),
                        to,
                        replaced: false,
                    }),
                );
            }
        }
        OpRequest::Move {
            sources,
            dest_dir,
            keep_both,
        } => {
            for from in sources {
                let name = leaf(&from);
                let to = if keep_both {
                    free(&dest_dir, &name, from.is_dir())
                } else {
                    dest_dir.join(name)
                };
                let result = rename_new(&from, &to);
                note(
                    &from,
                    result.map(|()| OpRecord::Moved {
                        from: from.clone(),
                        to,
                        replaced: false,
                    }),
                );
            }
        }
        OpRequest::Delete { paths, permanent } => {
            for path in paths {
                let result = if permanent {
                    let gone = if path.is_dir() {
                        fs::remove_dir_all(&path)
                    } else {
                        fs::remove_file(&path)
                    };
                    gone.map(|()| OpRecord::DeletedForever { path: path.clone() })
                } else {
                    let physical = bin.join(format!("$R{}", NEXT.fetch_add(1, Ordering::Relaxed)));
                    let moved = fs::rename(&path, &physical);
                    moved.map(|()| OpRecord::Recycled {
                        original: path.clone(),
                        physical,
                    })
                };
                note(&path, result);
            }
        }
        OpRequest::Restore { items } => {
            for (physical, to) in items {
                let result = rename_new(&physical, &to);
                note(
                    &physical,
                    result.map(|()| OpRecord::Restored {
                        physical: physical.clone(),
                        to,
                    }),
                );
            }
        }
        OpRequest::Rename { renames } => {
            for (from, name) in renames {
                let to = from.with_file_name(name);
                note(
                    &from,
                    rename_new(&from, &to).map(|()| OpRecord::Renamed {
                        from: from.clone(),
                        to,
                    }),
                );
            }
        }
        OpRequest::MoveExact { pairs } => {
            for (from, to) in pairs {
                let result = rename_new(&from, &to);
                note(
                    &from,
                    result.map(|()| OpRecord::Moved {
                        from: from.clone(),
                        to,
                        replaced: false,
                    }),
                );
            }
        }
        OpRequest::CreateFolder { parent, name } => {
            let path = free(&parent, &name, true);
            note(
                &path,
                fs::create_dir(&path).map(|()| OpRecord::Created { path: path.clone() }),
            );
        }
        OpRequest::CreateFile { parent, name } => {
            let path = free(&parent, &name, false);
            note(
                &path,
                fs::write(&path, "").map(|()| OpRecord::Created { path: path.clone() }),
            );
        }
        OpRequest::CreateShortcuts { targets, dest_dir } => {
            for target in targets {
                let path = free(
                    &dest_dir,
                    &format!("{} - Shortcut.lnk", leaf(&target)),
                    false,
                );
                note(
                    &target,
                    fs::write(&path, "").map(|()| OpRecord::Created { path: path.clone() }),
                );
            }
        }
        OpRequest::Batch(steps) => steps.into_iter().for_each(|s| run(s, bin, out)),
        OpRequest::RecycleCopies(groups) => {
            let copies = groups.into_iter().flat_map(|g| g.remove);
            let delete = OpRequest::Delete {
                paths: copies.map(|f| f.path).collect(),
                permanent: false,
            };
            run(delete, bin, out);
        }
        OpRequest::Sync(plan) => {
            for folder in plan.folders {
                fs::create_dir_all(folder).unwrap();
            }
            let recycle = |path| OpRequest::Delete {
                paths: vec![path],
                permanent: false,
            };
            let copy = |sources, dest_dir| OpRequest::Copy {
                sources,
                dest_dir,
                keep_both: false,
            };
            for (folder, sources) in plan.copies {
                run(copy(sources, folder), bin, out);
            }
            for file in plan.replace {
                run(recycle(file.target.path), bin, out);
                run(copy(vec![file.source.path], file.dest_dir), bin, out);
            }
            for surplus in plan.recycle {
                run(recycle(surplus.path), bin, out);
            }
        }
        OpRequest::EmptyRecycleBin
        | OpRequest::EmptyTrash { .. }
        | OpRequest::Compress { .. }
        | OpRequest::Extract { .. } => {
            note(Path::new(""), Err(io::ErrorKind::Unsupported.into()));
        }
    }
}
