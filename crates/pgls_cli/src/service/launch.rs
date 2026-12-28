//! Which daemon serves a process: the one that was launched in the same context.
//!
//! The server, sqlx and the operating system read the environment and the working directory of the
//! daemon's process, at any time and for more settings than this crate knows. So a daemon only serves
//! processes that have the same ones, and the same configuration path. Everybody else gets a daemon of
//! their own: a shared one would use the database of whoever started it.
//!
//! The context is part of the name of the socket, as a [DaemonKey]. A daemon computes the name from
//! its own process, so it can't listen for clients with another context.

use std::{
    env,
    ffi::OsString,
    fmt, io,
    path::PathBuf,
    process::{Command, Stdio},
    str::FromStr,
};

use pgls_fs::{FileSystem, OsFileSystem};

use super::secret::Secret;
use crate::commands::LogOptions;

const SECRET_FILE_NAME: &str = "pgls-daemon-secret";

/// The daemon of a process, and how to start it.
pub(crate) struct Launch {
    key: DaemonKey,
    /// Whether the key is that of the context. The daemon of another key serves one process.
    is_shared: bool,
    config_path: Option<PathBuf>,
}

impl Launch {
    /// The daemon for this process and `config_path`, which every process in the same context uses.
    ///
    /// Fails if the context can't be told, or there is no secret to hide it with.
    pub(crate) fn shared(config_path: Option<PathBuf>) -> io::Result<Self> {
        let config_path = config_path.map(std::path::absolute).transpose()?;
        let secret = Secret::load(&pgls_fs::ensure_cache_dir().join(SECRET_FILE_NAME))?;
        let context = Context::of_process(config_path.clone())?;
        Ok(Self {
            key: context.key(&secret),
            is_shared: true,
            config_path,
        })
    }

    /// Like [Self::shared], but if that fails, a daemon that no other process uses: whether a running
    /// one has the same context can't be known then.
    pub(crate) fn shared_or_own(config_path: Option<PathBuf>) -> io::Result<Self> {
        Self::shared(config_path.clone()).or_else(|error| {
            // Not logged with `tracing`, which only the daemon sets up.
            eprintln!("Starting a daemon that isn't shared with other editors: {error}");
            Self::own(DaemonKey::random()?, config_path)
        })
    }

    /// The daemon of one process, which made up `key`.
    pub(crate) fn own(key: DaemonKey, config_path: Option<PathBuf>) -> io::Result<Self> {
        Ok(Self {
            key,
            is_shared: false,
            config_path: config_path.map(std::path::absolute).transpose()?,
        })
    }

    pub(crate) fn key(&self) -> &DaemonKey {
        &self.key
    }

    pub(crate) fn config_path(&self) -> Option<PathBuf> {
        self.config_path.clone()
    }

    /// The command that runs the daemon. It inherits the environment and the working directory, from
    /// which it computes the same key.
    pub(super) fn command(
        &self,
        stop_on_disconnect: bool,
        log_options: Option<&LogOptions>,
    ) -> io::Result<Command> {
        let mut command = Command::new(env::current_exe()?);
        command.arg("__run_server");
        if !self.is_shared {
            command.arg(format!("--own-key={}", self.key));
        }
        if stop_on_disconnect {
            command.arg("--stop-on-disconnect");
        }
        if let Some(config_path) = &self.config_path {
            let mut argument = OsString::from("--config-path=");
            argument.push(config_path);
            command.arg(argument);
        }
        if let Some(log_options) = log_options {
            command.args(log_options.args());
        }
        // The daemon outlives the command that starts it, so it doesn't hold the command's input and
        // output: a reader of the output would wait for the daemon to stop. It logs to files.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(command)
    }
}

/// Everything outside of a client's messages that decides what the server answers.
struct Context {
    config_path: Option<PathBuf>,
    working_directory: PathBuf,
    /// Tells a folder from one that later has the same path. The daemon stays in the old one.
    working_directory_id: Option<String>,
    /// The variables for which [is_read] holds, sorted by their names.
    variables: Vec<(OsString, OsString)>,
    /// Where the password file and the user configuration are.
    folders: Vec<Option<PathBuf>>,
}

impl Context {
    fn of_process(config_path: Option<PathBuf>) -> io::Result<Self> {
        let working_directory = env::current_dir()?;
        #[cfg(unix)]
        let working_directory_id = {
            use std::os::unix::fs::MetadataExt;
            let metadata = working_directory.metadata()?;
            Some(format!("{}:{}", metadata.dev(), metadata.ino()))
        };
        #[cfg(not(unix))]
        let working_directory_id = None;

        let mut variables: Vec<_> = env::vars_os()
            .filter(|(name, _)| name.to_str().is_some_and(is_read))
            .collect();
        variables.sort();

        let mut folders = vec![env::home_dir()];
        let user_configurations = OsFileSystem::default().user_config_directories();
        folders.extend(user_configurations.into_iter().map(Some));
        if cfg!(windows) {
            folders.push(env::var_os("APPDATA").map(PathBuf::from));
        }
        Ok(Self {
            config_path,
            working_directory,
            working_directory_id,
            variables,
            folders,
        })
    }

    fn key(&self, secret: &Secret) -> DaemonKey {
        let path = |path: &Option<PathBuf>| path.clone().map(OsString::from);
        let mut values = vec![
            path(&self.config_path),
            Some(self.working_directory.clone().into()),
            self.working_directory_id.clone().map(OsString::from),
        ];
        // As many each time, so that no variable can be taken for a folder.
        values.extend(self.folders.iter().map(path));
        for (name, value) in &self.variables {
            values.extend([Some(name.clone()), Some(value.clone())]);
        }
        DaemonKey::of(&secret.authenticate(&values))
    }
}

/// Whether the variable `name` can change which database the server uses, or how.
///
/// All of Postgres' variables, not only those that the server and sqlx are known to read: one that is
/// missed would connect to another database. One too many only costs a daemon.
fn is_read(name: &str) -> bool {
    /// Where glibc looks up the name of a host: <https://man7.org/linux/man-pages/man7/hostname.7.html>
    /// and <https://man7.org/linux/man-pages/man5/resolv.conf.5.html>.
    const RESOLVER: [&str; 3] = ["HOSTALIASES", "LOCALDOMAIN", "RES_OPTIONS"];

    // Windows ignores the case.
    let name = if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    };
    // The server's own variables are the configuration path, which the context has, and those of the
    // logs, which change no answer: a daemon keeps the logs of the process that started it.
    let is_postgres = name.starts_with("PG") && !name.starts_with("PGLS_");
    is_postgres || name == pgls_env::DATABASE_URL.name() || RESOLVER.contains(&name.as_str())
}

/// 80 bits: the keys of a million contexts all differ, except with a probability of 1 in 10^12. Not
/// longer because it is part of the path of a socket, whose length is limited.
pub(super) const KEY_LENGTH_CHARS: usize = 16;

/// Lowercase only, as the file systems of macOS and Windows ignore the case.
const KEY_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// Names a daemon in the name of its socket.
///
/// Anyone who can list the folder of the socket, or the pipes of Windows, sees it, and it depends on
/// passwords. So it is an HMAC with a random secret that only the user can read: without the secret,
/// guessed passwords can't be compared with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonKey(String);

impl DaemonKey {
    fn of(bytes: &[u8; 32]) -> Self {
        let characters = bytes
            .iter()
            .filter_map(|byte| KEY_ALPHABET.get(usize::from(byte % 32)))
            .map(|&character| char::from(character));
        Self(characters.take(KEY_LENGTH_CHARS).collect())
    }

    fn random() -> io::Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self::of(&bytes))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn context() -> Context {
        Context {
            config_path: None,
            working_directory: "/a".into(),
            working_directory_id: Some("1:2".into()),
            variables: vec![],
            folders: vec![Some("/home".into())],
        }
    }

    #[test]
    fn every_part_of_the_context_changes_the_key() {
        let folder = tempfile::tempdir().unwrap();
        let secret = Secret::load(&folder.path().join("secret")).unwrap();
        let with = |change: &dyn Fn(&mut Context)| {
            let mut context = context();
            change(&mut context);
            context.key(&secret).to_string()
        };
        let variable = |name: &str, value: &str| {
            let variables = vec![(name.into(), value.into())];
            with(&|context| context.variables.clone_from(&variables))
        };

        assert_eq!(with(&|_| {}), with(&|_| {}));
        let keys = BTreeSet::from([
            with(&|_| {}),
            with(&|context| context.config_path = Some("/a".into())),
            with(&|context| context.working_directory = "/b".into()),
            with(&|context| context.working_directory_id = Some("1:3".into())),
            with(&|context| context.folders = vec![None]),
            variable("PGHOST", ""),
            variable("PGHOST", "a"),
            variable("PGHOSTADDR", "a"),
        ]);
        assert_eq!(keys.len(), 8);
    }

    #[test]
    fn the_context_has_what_can_change_the_database() {
        for name in [
            "DATABASE_URL",
            "PGHOST",
            "PGHOSTADDR",
            "PGPASSFILE",
            "PGOPTIONS",
            "PGSSLROOTCERT",
            "PG_OF_A_LATER_SQLX",
            "HOSTALIASES",
        ] {
            assert!(is_read(name), "{name}");
        }
        for name in ["PATH", "TERM", "OLDPWD"] {
            assert!(!is_read(name), "{name}");
        }
        assert_eq!(is_read("pghost"), cfg!(windows));

        // A new variable of the server has to be in the context, unless it only concerns logs.
        for variable in pgls_env::VARIABLES {
            let name = variable.name();
            let is_exempt = name.starts_with("PGLS_LOG_") || name == "PGLS_CONFIG_PATH";
            assert!(is_read(name) != is_exempt, "{name}");
        }
    }

    #[test]
    fn only_a_key_parses_as_one() {
        let [key, other] = [(); 2].map(|()| DaemonKey::random().unwrap());
        assert_ne!(key, other);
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
}
