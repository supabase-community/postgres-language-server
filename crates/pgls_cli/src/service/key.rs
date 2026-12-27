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
use pgls_fs::{FileSystem, OsFileSystem};
use sha2::Sha256;
use tracing::warn;

/// The variables that the server reads, besides those in [PATH_VARIABLES] and those that only lead to
/// the [folders].
///
/// Not the `PGLS_LOG_*` ones: they don't change what the server answers, so the daemon keeps the
/// logs of the process that started it. `PGLS_CONFIG_PATH` is part of the key as the configuration
/// path.
const VARIABLES: &[&str] = &[
    DATABASE_URL,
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
];

const DATABASE_URL: &str = "DATABASE_URL";

/// The variables with the path of a file, which the server reads relative to its working directory:
/// that of the process that started it.
const PATH_VARIABLES: &[&str] = &["PGPASSFILE", "PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY"];

/// The folders in which the server looks for the password file and the user configuration.
fn folders() -> Vec<Option<PathBuf>> {
    let mut folders = vec![env::home_dir()];
    folders.extend(
        (OsFileSystem::default()
            .user_config_directories()
            .into_iter())
        .map(Some),
    );
    if cfg!(windows) {
        folders.push(env::var_os("APPDATA").map(PathBuf::from));
    }
    folders
}

/// Whether the connection string `url` has the path of a certificate or key that is relative to the
/// working directory of the server.
fn has_relative_path(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        url.query_pairs().any(|(name, value)| {
            name.starts_with("ssl")
                && !matches!(&*name, "sslmode" | "ssl-mode")
                && Path::new(&*value).is_relative()
        })
    })
}

const SECRET_FILE_NAME: &str = "pgls-daemon-secret";
const SECRET_LENGTH_BYTES: usize = 32;

/// How many times [Secret::create] tries to take the lock of the file, 10 ms apart. Another process
/// holds it for as long as it takes to write 32 bytes.
const SECRET_LOCK_ATTEMPTS_MAX: usize = 500;

/// The length of the part of a key that is the same for equal environments. 50 bits: the keys of a
/// thousand environments are all different, except with a probability of 1 in 10^9. Not longer
/// because it is part of the path of a socket, whose length is limited.
const ENVIRONMENT_LENGTH_CHARS: usize = 10;

/// The length of the rest of a key: 40 bits, as there are fewer places than environments.
const PLACE_LENGTH_CHARS: usize = 8;

pub(super) const KEY_LENGTH_CHARS: usize = ENVIRONMENT_LENGTH_CHARS + PLACE_LENGTH_CHARS;

/// Lowercase only, as the file systems of macOS and Windows ignore the case.
const KEY_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// What a daemon has in common with the processes it serves, as a part of the name of its socket:
/// first their environment, then their place, i.e. the configuration path and the working directory.
///
/// Anyone who can list the folder of the socket, the pipes of Windows or the processes sees it, and
/// it depends on passwords. So it is an HMAC with a random secret that only the user can read:
/// without the secret, guessed passwords can't be compared with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonKey(String);

impl DaemonKey {
    /// The key of the environment of this process and of `config_path`, which is absolute (see
    /// [absolute]). Fails without a secret: there is no safe key then, except [DaemonKey::random].
    ///
    /// The working directory is part of the key if the server uses its own: to look for the
    /// configuration of a client that `names_no_folder`, and with a configuration path to find the
    /// packages that the file extends. That the file extends none now doesn't matter: it can change
    /// while the daemon runs.
    pub(crate) fn new(config_path: Option<&Path>, names_no_folder: bool) -> io::Result<Self> {
        let secret = Secret::load(&pgls_fs::ensure_cache_dir().join(SECRET_FILE_NAME))?;
        // Empty if it was deleted, which differs from a directory that doesn't matter.
        let directory = env::current_dir().unwrap_or_default();
        let environment = Environment {
            variable: |name: &str| env::var_os(name),
            folders: folders(),
            working_directory: &directory,
        };
        let uses_directory = names_no_folder || config_path.is_some();
        Ok(Self::with(
            &secret,
            &environment,
            config_path,
            uses_directory.then_some(&directory),
        ))
    }

    /// A key that no other process has, for a daemon that serves only this one.
    pub(crate) fn random() -> io::Result<Self> {
        let mut bytes = [0; KEY_LENGTH_CHARS];
        getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self(characters(&bytes).collect()))
    }

    /// Whether the processes of both keys have the same environment. Their place can differ.
    pub(crate) fn has_environment_of(&self, other: &Self) -> bool {
        let environment = |key: &Self| key.0.get(..ENVIRONMENT_LENGTH_CHARS).map(str::to_owned);
        environment(self) == environment(other)
    }

    fn with(
        secret: &Secret,
        environment: &Environment<impl Fn(&str) -> Option<OsString>>,
        config_path: Option<&Path>,
        working_directory: Option<&PathBuf>,
    ) -> Self {
        let place = [config_path, working_directory.map(PathBuf::as_path)];
        let place = place.map(|path| path.map(OsString::from));
        let environment = secret.authenticate("environment", environment.values());
        let place = secret.authenticate("place", place);
        Self(
            characters(&environment)
                .take(ENVIRONMENT_LENGTH_CHARS)
                .chain(characters(&place).take(PLACE_LENGTH_CHARS))
                .collect(),
        )
    }
}

fn characters(bytes: &[u8]) -> impl Iterator<Item = char> {
    (bytes.iter())
        .filter_map(|byte| KEY_ALPHABET.get(usize::from(byte % 32)))
        .map(|&character| char::from(character))
}

/// What the server reads from its environment.
struct Environment<'a, F> {
    variable: F,
    folders: Vec<Option<PathBuf>>,
    working_directory: &'a Path,
}

impl<F: Fn(&str) -> Option<OsString>> Environment<'_, F> {
    fn values(&self) -> impl Iterator<Item = Option<OsString>> {
        let path_variable = |name: &&str| {
            let path = PathBuf::from((self.variable)(name)?);
            Some(self.working_directory.join(path).into_os_string())
        };
        let url_directory = (self.variable)(DATABASE_URL)
            .is_some_and(|url| url.to_str().is_some_and(has_relative_path))
            .then(|| self.working_directory.as_os_str().to_owned());
        (VARIABLES.iter().map(|name| (self.variable)(name)))
            .chain(PATH_VARIABLES.iter().map(path_variable))
            .chain([url_directory])
            .chain(
                (self.folders.iter()).map(|folder| folder.as_ref().map(|path| path.clone().into())),
            )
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
    /// The HMAC of `values`, which differs for every `purpose`.
    fn authenticate(
        &self,
        purpose: &str,
        values: impl IntoIterator<Item = Option<OsString>>,
    ) -> [u8; 32] {
        #[allow(clippy::expect_used, reason = "HMAC takes a key of any length")]
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("a valid key length");
        for value in [Some(purpose.into())].into_iter().chain(values) {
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
        mac.finalize().into_bytes().into()
    }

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

    const SECRET: Secret = Secret([7; SECRET_LENGTH_BYTES]);

    fn key_in(directory: &str, variables: &[(&str, &str)]) -> DaemonKey {
        let environment = Environment {
            variable: |name: &str| {
                let (_, value) = variables.iter().find(|(variable, _)| *variable == name)?;
                Some(OsString::from(value))
            },
            folders: vec![],
            working_directory: Path::new(directory),
        };
        DaemonKey::with(&SECRET, &environment, None, None)
    }

    fn key(variables: &[(&str, &str)]) -> DaemonKey {
        key_in("/work", variables)
    }

    fn key_with(
        secret: &Secret,
        folders: Vec<Option<PathBuf>>,
        config_path: Option<&str>,
        directory: Option<&str>,
    ) -> DaemonKey {
        let environment = Environment {
            variable: |_: &str| None,
            folders,
            working_directory: Path::new("/work"),
        };
        DaemonKey::with(
            secret,
            &environment,
            config_path.map(Path::new),
            directory.map(PathBuf::from).as_ref(),
        )
    }

    #[test]
    fn every_input_changes_the_key() {
        let mut environments = BTreeSet::from([key(&[]).to_string()]);
        let mut insert = |key: DaemonKey, name: &str| {
            assert!(environments.insert(key.to_string()), "{name}");
            assert!(!key.has_environment_of(&super::tests::key(&[])), "{name}");
        };
        for name in VARIABLES.iter().chain(PATH_VARIABLES) {
            insert(key(&[(name, "a")]), name);
            insert(key(&[(name, "b")]), name);
            assert_eq!(key(&[(name, "a")]), key(&[(name, "a")]));
        }
        insert(key(&[("PGHOST", "")]), "empty");
        insert(
            key_with(&SECRET, vec![Some("/home".into())], None, None),
            "folder",
        );
        // Without the secret, a guessed password can't be compared with the key.
        insert(key_with(&Secret([8; 32]), vec![], None, None), "secret");

        let mut places = BTreeSet::from([key(&[]).to_string()]);
        for (config_path, directory) in [
            (Some("/a"), None),
            (None, Some("/a")),
            (None, Some("")),
            (Some("/a"), Some("/a")),
        ] {
            let key = key_with(&SECRET, vec![], config_path, directory);
            assert!(places.insert(key.to_string()));
            assert!(key.has_environment_of(&super::tests::key(&[])));
        }
    }

    #[test]
    fn a_value_does_not_run_into_the_next() {
        assert_ne!(
            key(&[("PGHOST", "ab"), ("PGPORT", "c")]),
            key(&[("PGHOST", "a"), ("PGPORT", "bc")])
        );
    }

    #[test]
    fn a_relative_file_is_relative_to_the_working_directory() {
        let absolute = if cfg!(windows) { r"C:\a" } else { "/a" };
        for name in PATH_VARIABLES {
            assert_ne!(key_in("/a", &[(name, "b")]), key_in("/c", &[(name, "b")]));
            assert_eq!(
                key_in("/c", &[(name, absolute)]),
                key_in("/d", &[(name, absolute)])
            );
        }
        for (parameter, is_relative) in [
            ("sslrootcert=ca.pem".to_owned(), true),
            ("sslmode=require&ssl-key=certs%2Fkey".to_owned(), true),
            ("sslmode=require".to_owned(), false),
            (format!("sslcert={absolute}"), false),
        ] {
            let url = format!("postgres://localhost/db?{parameter}");
            let variables = [("DATABASE_URL", url.as_str())];
            assert_eq!(
                key_in("/a", &variables) != key_in("/c", &variables),
                is_relative,
                "{url}"
            );
        }
    }

    #[test]
    fn random_keys_differ() {
        let [a, b] = [(); 2].map(|()| DaemonKey::random().unwrap());
        assert_ne!(a, b);
        assert_eq!(a.to_string().parse(), Ok(a));
    }

    /// The caller then uses a random key.
    #[test]
    fn there_is_no_key_without_a_secret() {
        let folder = tempfile::tempdir().unwrap();
        assert!(Secret::load(folder.path()).is_err());
        assert!(Secret::load(&folder.path().join("missing/secret")).is_err());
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
            key.to_string().to_uppercase(),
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
