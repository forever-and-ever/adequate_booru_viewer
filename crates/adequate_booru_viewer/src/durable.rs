//! One commit boundary for user files. The media cache needs no fsync.
use std::{
    fs::{self, File},
    io,
    path::Path,
};

use anyhow::{Context as _, Result, ensure};

pub(super) fn replace(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<()> {
    // Like the settings ledger, follow a configured symlink rather than
    // detaching it. Never replace a broken link or a non-file.
    let resolved;
    let target = match fs::symlink_metadata(path) {
        Ok(info) if info.is_symlink() => {
            resolved = path
                .canonicalize()
                .with_context(|| format!("resolve {}", path.display()))?;
            ensure!(
                resolved.is_file(),
                "{} does not point to a file",
                path.display()
            );
            resolved.as_path()
        }
        Ok(info) => {
            ensure!(info.is_file(), "{} is not a file", path.display());
            path
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => path,
        Err(err) => return Err(err).with_context(|| format!("inspect {}", path.display())),
    };

    #[cfg(unix)]
    let options = {
        use std::os::unix::fs::OpenOptionsExt as _;

        let mut options = atomic_write_file::OpenOptions::new();
        let _ = options.mode(0o600);
        options
    };
    #[cfg(not(unix))]
    let options = atomic_write_file::OpenOptions::new();
    let mut file = options
        .open(target)
        .with_context(|| format!("stage {}", target.display()))?;
    write(file.as_file_mut()).with_context(|| format!("write {}", target.display()))?;
    file.commit()
        .with_context(|| format!("commit {}", target.display()))
}
