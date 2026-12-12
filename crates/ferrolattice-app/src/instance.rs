//! Hold a per-user lock for the entire backend lifetime. Secondary processes
//! signal activation by creating a marker. No socket or message parser needed.
use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
};

pub struct Instance {
    _lock: File,
    activate: PathBuf,
}

impl Instance {
    pub fn acquire(mock: bool) -> io::Result<Option<Self>> {
        let dirs = directories::ProjectDirs::from("org", "Ferrolattice", "Ferrolattice")
            .ok_or_else(|| io::Error::other("no application directory"))?;
        let root = dirs.runtime_dir().unwrap_or_else(|| dirs.data_local_dir());
        Self::at(&root.join(if mock { "mock-instance" } else { "instance" }))
    }

    fn at(dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let lock = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(dir.join("lock"))?;
        let activate = dir.join("activate");
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                _lock: lock,
                activate,
            })),
            Err(TryLockError::WouldBlock) => {
                match File::create_new(activate) {
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(e),
                }
                Ok(None)
            }
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    pub fn activation_requested(&self) -> bool {
        self.activate.exists() && fs::remove_file(&self.activate).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_until_drop_and_coalesces_activation() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let first = Instance::at(dir.path())?.ok_or_else(|| io::Error::other("lock"))?;
        assert!(!first.activation_requested());
        for _ in 0..2 {
            assert!(Instance::at(dir.path())?.is_none());
        }
        assert!(first.activation_requested());
        assert!(!first.activation_requested());
        drop(first);
        assert!(Instance::at(dir.path())?.is_some());
        Ok(())
    }
}
