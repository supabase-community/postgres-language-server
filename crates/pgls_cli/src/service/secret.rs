//! The secret that the names of the daemons' sockets are made with.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    path::Path,
    thread,
    time::Duration,
};

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use tracing::warn;

const SECRET_LENGTH_BYTES: usize = 32;

/// How many times [Secret::create] tries to take the lock of the file, 10 ms apart. Another process
/// holds it for as long as it takes to write 32 bytes.
const SECRET_LOCK_ATTEMPTS_MAX: usize = 500;

/// Random bytes that only the user can read, from a file in the cache folder.
pub(super) struct Secret([u8; SECRET_LENGTH_BYTES]);

impl Secret {
    /// The HMAC of `values`. An empty value differs from none.
    pub(super) fn authenticate(&self, values: &[Option<OsString>]) -> [u8; 32] {
        #[allow(clippy::expect_used, reason = "HMAC takes a key of any length")]
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("a valid key length");
        for value in values {
            match value {
                Some(value) => {
                    let bytes = value.as_encoded_bytes();
                    mac.update(&[1]);
                    // Keeps the value apart from the next one.
                    mac.update(&(bytes.len() as u64).to_le_bytes());
                    mac.update(bytes);
                }
                None => mac.update(&[0]),
            }
        }
        mac.finalize().into_bytes().into()
    }

    /// Reads the secret, or creates it if there is none that only the user can read.
    pub(super) fn load(path: &Path) -> io::Result<Self> {
        let loaded = match OpenOptions::new().read(true).open(path) {
            Ok(mut file) => Self::read(&mut file),
            Err(error) => Err(error),
        };
        match loaded {
            Ok(Some(secret)) => Ok(secret),
            // Another process may be creating it, which on Windows also fails the read.
            Ok(None) | Err(_) => Self::create(path),
        }
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "could not read or create {}, which the name of the daemon's socket depends on: {error}",
                    path.display()
                ),
            )
        })
    }

    /// `None` if the file doesn't hold a secret, or others may have read it.
    fn read(file: &mut File) -> io::Result<Option<Self>> {
        if !is_private(file)? {
            return Ok(None);
        }
        let mut bytes = Vec::with_capacity(SECRET_LENGTH_BYTES + 1);
        file.take(SECRET_LENGTH_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes.try_into().ok().map(Self))
    }

    /// Several processes can do this at once: the first one that gets the lock writes the secret,
    /// and the others read it.
    fn create(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Without a cache folder, the file is in the temporary folder, where another user could
            // have placed a link.
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(unix)]
        refuse_folder_of_another_user(path)?;
        let mut file = options.open(path)?;
        lock(&file)?;
        if let Some(secret) = Self::read(&mut file)? {
            return Ok(secret);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        let mut secret = [0; SECRET_LENGTH_BYTES];
        getrandom::fill(&mut secret).map_err(|error| io::Error::other(error.to_string()))?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&secret)?;
        Ok(Self(secret))
    }
}

/// Locks `file` until it is closed.
fn lock(file: &File) -> io::Result<()> {
    for _ in 0..SECRET_LOCK_ATTEMPTS_MAX {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(10)),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    warn!("Another process held the secret for {SECRET_LOCK_ATTEMPTS_MAX} attempts");
    Err(io::Error::new(
        ErrorKind::TimedOut,
        "another process holds its lock",
    ))
}

/// Fails if root would create the secret in the folder of another user, who couldn't read it then.
#[cfg(unix)]
fn refuse_folder_of_another_user(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: takes no arguments and can't fail.
    let is_root = unsafe { libc::geteuid() } == 0;
    let owner = path.parent().map(Path::metadata).transpose()?;
    if is_root && !path.exists() && owner.is_some_and(|folder| folder.uid() != 0) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "the folder belongs to another user than root",
        ));
    }
    Ok(())
}

/// Whether only the user can read `file`. Fails if it belongs to another user, who knows its content.
#[cfg(unix)]
fn is_private(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata()?;
    // SAFETY: takes no arguments and can't fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "it belongs to another user",
        ));
    }
    Ok(metadata.mode() & 0o077 == 0)
}

/// On Windows, the folder of the user keeps others out.
#[cfg(windows)]
fn is_private(_file: &File) -> io::Result<bool> {
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn the_digest_depends_on_each_value_and_the_secret() {
        let digest = |secret: u8, values: &[Option<&str>]| {
            let values: Vec<_> = values
                .iter()
                .map(|value| value.map(OsString::from))
                .collect();
            Secret([secret; SECRET_LENGTH_BYTES]).authenticate(&values)
        };
        let digests = BTreeSet::from([
            digest(7, &[Some("ab"), Some("c")]),
            digest(7, &[Some("a"), Some("bc")]),
            digest(7, &[Some("abc"), None]),
            digest(7, &[Some("abc"), Some("")]),
            // Without the secret, a guessed password can't be compared with the digest.
            digest(8, &[Some("ab"), Some("c")]),
        ]);
        assert_eq!(digests.len(), 5);
    }

    #[test]
    fn a_file_that_cannot_be_a_secret_fails() {
        let folder = tempfile::tempdir().unwrap();
        assert!(Secret::load(folder.path()).is_err());
        assert!(Secret::load(&folder.path().join("missing/secret")).is_err());
    }

    #[test]
    fn processes_that_start_at_once_agree_on_the_secret() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("secret");
        let secrets: BTreeSet<_> = thread::scope(|scope| {
            let loads: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| Secret::load(&path).unwrap().0))
                .collect();
            loads.into_iter().map(|load| load.join().unwrap()).collect()
        });
        assert_eq!(secrets.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap().len(), SECRET_LENGTH_BYTES);
    }

    #[test]
    fn a_damaged_secret_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("secret");
        for content in [&[1; 31][..], &[1; 33], &[]] {
            std::fs::write(&path, content).unwrap();
            let secret = Secret::load(&path).unwrap().0;
            assert_eq!(std::fs::read(&path).unwrap(), secret);
            assert_eq!(Secret::load(&path).unwrap().0, secret);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_secret_that_others_can_read_is_replaced() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("secret");
        let secret = Secret::load(&path).unwrap().0;
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_ne!(Secret::load(&path).unwrap().0, secret);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    }
}
