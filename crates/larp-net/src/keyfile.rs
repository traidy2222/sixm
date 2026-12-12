//! The files a key is kept in. Whoever can read one can pose as its owner,
//! and a lost one can't be made again: so they are their owner's only, and
//! never replaced because one could not be read just then.

use std::io::{ErrorKind, Write};
use std::path::Path;

use crate::Error;

/// The file's bytes, or `None` only when there is no such file. A key others
/// may read (as older builds left them on Linux) is made its owner's only.
pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    match std::fs::read(path) {
        Ok(bytes) => {
            make_private(path);
            Ok(Some(bytes))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io(format!("the key is there but can't be read, and is left as it is: {e}"))),
    }
}

/// Writes a new file only its owner may read. `false`, with nothing written,
/// when there is one already.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<bool, Error> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(Error::Io(e.to_string())),
    };
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        // Half a key would be refused at every later start.
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(Error::Io(e.to_string()));
    }
    Ok(true)
}

/// Not every mount lets this be changed: the key still works then.
#[cfg(unix)]
fn make_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn make_private(_: &Path) {}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// An empty folder of the test's own.
    pub(crate) fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sixm-keyfile-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_key_is_written_once() {
        let file = folder("once").join("a.key");
        assert!(read(&file).unwrap().is_none());
        assert!(write_new(&file, b"first").unwrap());
        assert!(!write_new(&file, b"second").unwrap());
        assert_eq!(read(&file).unwrap().unwrap(), b"first");
    }

    #[test]
    fn unreadable_is_not_missing() {
        // A folder in its place: there, and no read of it works.
        let file = folder("unreadable").join("a.key");
        std::fs::create_dir(&file).unwrap();
        assert!(read(&file).is_err());
        assert!(file.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn only_its_owner_may_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let file = folder("private").join("a.key");
        let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        write_new(&file, b"key").unwrap();
        assert_eq!(mode(), 0o600);
        // As older builds left it.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read(&file).unwrap().unwrap(), b"key");
        assert_eq!(mode(), 0o600);
    }
}
