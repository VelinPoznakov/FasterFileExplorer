use super::NO_CHANGES_YET;
use crossbeam_channel::bounded;
use fx_core::ops::{OpError, OpHandle, OpOutcome, OpRequest, Wake};
use std::path::PathBuf;

/// Answers every request with an error, without touching anything.
pub fn start(_: OpRequest, _: isize, wake: Wake) -> OpHandle {
    let (tx, outcome) = bounded(1);
    let error = OpError {
        path: PathBuf::new(),
        message: NO_CHANGES_YET.into(),
    };
    let _ = tx.send(OpOutcome {
        errors: vec![error],
        ..Default::default()
    });
    wake();
    OpHandle {
        progress: Default::default(),
        control: Default::default(),
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn nothing_is_changed() {
        let dir = tempfile::tempdir().unwrap();
        let (file, other) = (dir.path().join("a.txt"), dir.path().join("other"));
        std::fs::write(&file, "content").unwrap();
        std::fs::create_dir(&other).unwrap();
        let requests = [
            OpRequest::Copy {
                sources: vec![file.clone()],
                dest_dir: other.clone(),
                keep_both: true,
            },
            OpRequest::Move {
                sources: vec![file.clone()],
                dest_dir: other.clone(),
                keep_both: true,
            },
            OpRequest::Delete {
                paths: vec![file.clone()],
                permanent: true,
            },
            OpRequest::Rename {
                renames: vec![(file.clone(), "b.txt".into())],
            },
            OpRequest::CreateFolder {
                parent: other.clone(),
                name: "new".into(),
            },
        ];
        let all = requests
            .iter()
            .cloned()
            .chain([OpRequest::Batch(requests.to_vec())]);
        for request in all {
            let outcome = start(request, 0, Arc::new(|| ())).outcome.recv().unwrap();
            assert_eq!(outcome.errors.len(), 1);
            assert!(outcome.records.is_empty() && !outcome.not_undoable);
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "content");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
    }
}
