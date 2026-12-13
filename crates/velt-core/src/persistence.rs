//! Exclusive staging for atomic data-file replacement.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Writes through an exclusive sibling file, then atomically replaces the destination.
pub fn atomic_write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let (temp, mut file) = loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}.{sequence}.tmp", std::process::id()));
        let temp = PathBuf::from(name);
        match File::create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_replacements_are_whole_and_leave_no_staging_files() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("velt-atomic-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("data.bin");
        atomic_write_file(&path, b"old")?;
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)?;
        assert!(atomic_write_file(&path, b"new").is_err());
        assert_eq!(fs::read(&path)?, b"old");
        drop(held);
        let barrier = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8_u8)
            .map(|id| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    atomic_write_file(&path, &vec![id; 4096])
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap()?;
        }
        let bytes = fs::read(&path)?;
        assert_eq!(bytes.len(), 4096);
        assert!(bytes.iter().all(|b| *b == bytes[0]));
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        fs::remove_dir_all(dir)
    }
}
