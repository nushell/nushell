use crate::JobId;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Temporary files that Nushell deletes itself, for each job that made them.
///
/// Shared with every job that clones the engine state, so that all files can be deleted when Nu
/// exits.
#[derive(Debug, Default)]
pub struct TempFiles(Mutex<HashMap<JobId, Vec<PathBuf>>>);

impl TempFiles {
    fn lock(&self) -> MutexGuard<'_, HashMap<JobId, Vec<PathBuf>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Delete `path` once `job` is done.
    pub fn add(&self, job: JobId, path: PathBuf) {
        self.lock().entry(job).or_default().push(path);
    }

    /// Delete the files that `job` made.
    pub fn delete(&self, job: JobId) {
        let files = self.lock().remove(&job);
        delete(files.into_iter().flatten());
    }

    /// Delete the files of all jobs.
    pub fn delete_all(&self) {
        let files = std::mem::take(&mut *self.lock());
        delete(files.into_values().flatten());
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        self.delete_all();
    }
}

/// A file that is gone already or can't be deleted, such as one that a program on Windows still
/// has open, isn't worth an error.
fn delete(files: impl Iterator<Item = PathBuf>) {
    for file in files {
        if let Err(err) = std::fs::remove_file(&file) {
            log::debug!("could not delete {}: {err}", file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_the_files_of_a_job() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let [one, two] = ["one", "two"].map(|name| dir.path().join(name));
        let files = TempFiles::default();
        for (job, path) in [(0, &one), (1, &two)] {
            std::fs::write(path, "")?;
            files.add(JobId::new(job), path.clone());
        }

        files.delete(JobId::new(1));
        assert!(one.exists() && !two.exists());
        drop(files);
        assert!(!one.exists());
        Ok(())
    }
}
