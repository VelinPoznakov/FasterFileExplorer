//! Extracting and compressing write files. On macOS nothing is written before it has passed the same safety tests as on
//! Windows, so until then both only say so.
pub(super) mod extract {
    use crate::archive::job::Job;
    use std::path::Path;

    pub(in crate::archive) fn run(job: &Job, zip: &Path, _: &Path, _: Option<&[String]>) {
        job.error(zip, "Extracting archives is not supported on macOS yet");
    }
}

pub(super) mod compress {
    use crate::archive::job::Job;
    use std::path::{Path, PathBuf};

    pub(in crate::archive) fn run(job: &Job, _: &[PathBuf], zip: &Path) {
        job.error(zip, "Creating archives is not supported on macOS yet");
    }
}
