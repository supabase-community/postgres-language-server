//! Which daemon serves a process: the one with the same [DaemonKey].
//!
//! The server, and sqlx in it, read the environment of their process. So a daemon only serves the
//! processes whose environment gives the server the same settings as its own, and the others get a
//! daemon of theirs. A daemon that served them all would use the database of the first.

use std::{
    env,
    ffi::OsString,
    fmt,
    fs::{File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    str::FromStr,
    thread,
    time::Duration,
};

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use tracing::warn;

/// The variables that the server reads, besides those in [PATH_VARIABLES].
///
/// Not the `PGLS_LOG_*` ones: they don't change what the server answers, so the daemon keeps the
/// logs of the process that started it. `PGLS_CONFIG_PATH` is part of the key as the configuration
/// path.
const VARIABLES: &[&str] = &[
    "DATABASE_URL",
    "PGHOST",
    "PGPORT",
    "PGUSER",
    "PGPASSWORD",
    "PGDATABASE",
    // Read by sqlx:
    // https://github.com/launchbadge/sqlx/blob/v0.9.1/sqlx-postgres/src/options/mod.rs
    "PGHOSTADDR",
    "PGSSLMODE",
    "PGAPPNAME",
    "PGOPTIONS",
    // The folders of the password file and of the user configuration.
    "HOME",
    "XDG_CONFIG_HOME",
    "APPDATA",
    "USERPROFILE",
];

/// The variables with the path of a file, which the server reads relative to its working directory:
/// that of the process that started it.
const PATH_VARIABLES: &[&str] = &["PGPASSFILE", "PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY"];

const SECRET_FILE_NAME: &str = "pgls-daemon-secret";
const SECRET_LENGTH_BYTES: usize = 32;

/// How many times [Secret::create] tries to take the lock of the file, 10 ms apart. Another process
/// holds it for as long as it takes to write 32 bytes.
const SECRET_LOCK_ATTEMPTS_MAX: usize = 500;

/// The length of a key. 60 bits: the keys of a thousand environments are all different, except with
/// a probability of 1 in 10^12. Not longer because it is part of the path of a socket, which macOS
/// limits to 103 bytes, 51 of which are the cache folder without the name of the user.
const KEY_LENGTH_CHARS: usize = 12;

/// Lowercase only, as the file systems of macOS and Windows ignore the case.
const KEY_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// What a daemon has in common with the processes it serves, as a part of the name of its socket.
///
/// Anyone who can list the folder of the socket, the pipes of Windows or the processes sees it, and
/// it depends on passwords. So it is an HMAC with a random secret that only the user can read:
/// without the secret, guessed passwords can't be compared with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonKey(String);

impl DaemonKey {
    /// The key of the environment of this process and of `config_path`, which is absolute (see
    /// [absolute]).
    ///
    /// The working directory is part of the key if the server uses its own: to look for the
    /// configuration of a client that `names_no_folder`, and with a configuration path to find the
    /// packages that the file extends.
    pub(crate) fn new(config_path: Option<&Path>, names_no_folder: bool) -> io::Result<Self> {
        // Empty if it was deleted, which differs from a directory that doesn't matter.
        let working_directory = (names_no_folder || config_path.is_some())
            .then(|| env::current_dir().unwrap_or_default());
        let secret = Secret::load(&pgls_fs::ensure_cache_dir().join(SECRET_FILE_NAME))?;
        Ok(Self::with(
            &secret,
            |name| env::var_os(name),
            config_path,
            working_directory.as_deref(),
        ))
    }

    fn with(
        secret: &Secret,
        variable: impl Fn(&str) -> Option<OsString>,
        config_path: Option<&Path>,
        working_directory: Option<&Path>,
    ) -> Self {
        let path_variable = |name: &&str| variable(name).map(|path| absolute(path.into()).into());
        let values = (VARIABLES.iter().map(|name| variable(name)))
            .chain(PATH_VARIABLES.iter().map(path_variable))
            .chain([config_path, working_directory].map(|path| path.map(OsString::from)));

        #[allow(clippy::expect_used, reason = "HMAC takes a key of any length")]
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret.0).expect("a valid key length");
        for value in values {
            // The length keeps the values apart, and an empty one differs from none.
            match value {
                Some(value) => {
                    let bytes = value.as_encoded_bytes();
                    mac.update(&[1]);
                    mac.update(&(bytes.len() as u64).to_le_bytes());
                    mac.update(bytes);
                }
                None => mac.update(&[0]),
            }
        }
        let key = (mac.finalize().into_bytes().iter())
            .take(KEY_LENGTH_CHARS)
            .filter_map(|byte| KEY_ALPHABET.get(usize::from(byte % 32)))
            .map(|&character| char::from(character))
            .collect();
        Self(key)
    }
}

impl fmt::Display for DaemonKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for DaemonKey {
    type Err = &'static str;

    fn from_str(key: &str) -> Result<Self, Self::Err> {
        if key.len() == KEY_LENGTH_CHARS && key.bytes().all(|byte| KEY_ALPHABET.contains(&byte)) {
            Ok(Self(key.to_owned()))
        } else {
            Err("not the key of a daemon")
        }
    }
}

/// `path` relative to the working directory of this process: that of the daemon can be another.
pub(crate) fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// The secret of the user that the keys are made with, from a file in the cache folder.
struct Secret([u8; SECRET_LENGTH_BYTES]);

impl Secret {
    /// Reads the secret, or creates it if there is none that only the user can read.
    fn load(path: &Path) -> io::Result<Self> {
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

    const SECRET: Secret = Secret([7; SECRET_LENGTH_BYTES]);

    fn key(variables: &[(&str, &str)]) -> DaemonKey {
        let variable = |name: &str| {
            let (_, value) = variables.iter().find(|(variable, _)| *variable == name)?;
            Some(OsString::from(value))
        };
        DaemonKey::with(&SECRET, variable, None, None)
    }

    #[test]
    fn every_variable_and_path_changes_the_key() {
        let mut keys = BTreeSet::from([key(&[]).to_string()]);
        for name in VARIABLES.iter().chain(PATH_VARIABLES) {
            assert!(keys.insert(key(&[(name, "a")]).to_string()), "{name}");
            assert!(keys.insert(key(&[(name, "b")]).to_string()), "{name}");
            assert_eq!(key(&[(name, "a")]), key(&[(name, "a")]));
        }
        assert!(keys.insert(key(&[("PGHOST", "")]).to_string()));
        for (config_path, directory) in [(Some("/a"), None), (None, Some("/a"))] {
            let key = DaemonKey::with(
                &SECRET,
                |_| None,
                config_path.map(Path::new),
                directory.map(Path::new),
            );
            assert!(keys.insert(key.to_string()));
        }
    }

    #[test]
    fn a_value_does_not_run_into_the_next() {
        assert_ne!(
            key(&[("PGHOST", "ab"), ("PGPORT", "c")]),
            key(&[("PGHOST", "a"), ("PGPORT", "bc")])
        );
    }

    /// Without the secret, a guessed password can't be compared with the key.
    #[test]
    fn the_key_depends_on_the_secret() {
        let other = DaemonKey::with(&Secret([8; 32]), |_| None, None, None);
        assert_ne!(other, key(&[]));
    }

    #[test]
    fn a_relative_file_is_relative_to_the_working_directory() {
        let absolute = env::current_dir().unwrap().join("pgpass");
        assert_eq!(
            key(&[("PGPASSFILE", "pgpass")]),
            key(&[("PGPASSFILE", absolute.to_str().unwrap())])
        );
    }

    /// A new variable of the server has to become a part of the key, unless it only concerns logs.
    #[test]
    fn the_key_covers_the_variables_of_the_server() {
        for variable in pgls_env::VARIABLES {
            let name = variable.name();
            let is_covered = VARIABLES.contains(&name) || PATH_VARIABLES.contains(&name);
            let is_exempt = name.starts_with("PGLS_LOG_") || name == "PGLS_CONFIG_PATH";
            assert!(is_covered != is_exempt, "{name}");
        }
    }

    #[test]
    fn only_a_key_parses_as_one() {
        let key = key(&[]);
        assert_eq!(key.to_string().parse(), Ok(key.clone()));
        for other in [
            String::new(),
            format!("{key}a"),
            format!("{key}.lock"),
            "ABCDEFGHIJKL".to_owned(),
        ] {
            assert!(other.parse::<DaemonKey>().is_err(), "{other}");
        }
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
