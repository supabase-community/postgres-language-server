//! Fails a request at once when the database refuses connections.
//!
//! sqlx's pool takes a refused connection for a database that is starting up, and tries again
//! until its acquire timeout, `connTimeoutSecs`. A refusal arrives after a single round trip
//! though, and usually means that the database isn't running, so the requests shouldn't wait: the
//! reconnect backoff tries again later.
//!
//! A database that is reached but still starts up (57P03) doesn't refuse the connection. The pool
//! keeps retrying it, as it's about to accept connections.

use std::{
    fmt,
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    pin::pin,
};

use futures::future::{self, Either};
use sqlx::postgres::PgConnectOptions;
use tokio::net::TcpStream;

/// Where sqlx connects to for some [`PgConnectOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DatabaseAddress {
    Ip(SocketAddr),
    /// A host name, which may resolve to several addresses.
    Host(String, u16),
    /// A Unix socket.
    Socket(PathBuf),
}

impl DatabaseAddress {
    /// The address of `options`, whose `hostaddr` sqlx doesn't expose.
    pub(super) fn new(options: &PgConnectOptions, hostaddr: Option<IpAddr>) -> Self {
        let (host, port) = (options.get_host(), options.get_port());
        let directory = match options.get_socket() {
            Some(directory) => Some(directory.clone()),
            None => host.starts_with('/').then(|| PathBuf::from(host)),
        };
        if let Some(directory) = directory {
            return Self::Socket(directory.join(format!(".s.PGSQL.{port}")));
        }
        // An IPv6 address of a connection string is in brackets.
        match hostaddr.or_else(|| host.trim_matches(['[', ']']).parse().ok()) {
            Some(ip) => Self::Ip(SocketAddr::new(ip, port)),
            None => Self::Host(host.to_string(), port),
        }
    }

    /// Opens a connection and closes it without sending anything. Like sqlx, it tries each address
    /// of a host name, and fails only if none of them accepts the connection.
    async fn connect(&self) -> io::Result<()> {
        match self {
            Self::Ip(address) => TcpStream::connect(address).await.map(drop),
            Self::Host(host, port) => TcpStream::connect((host.as_str(), *port)).await.map(drop),
            #[cfg(unix)]
            Self::Socket(path) => tokio::net::UnixStream::connect(path).await.map(drop),
            #[cfg(not(unix))]
            Self::Socket(_) => Ok(()),
        }
    }

    /// Runs `work`, which uses a pool for this address, but fails as soon as the address refuses a
    /// connection. That drops `work`, so it must not change the database.
    ///
    /// The connection that finds that out is opened next to those of the pool, so `work` never
    /// waits for it. It's opened even if the pool has idle connections: once the database is
    /// stopped they are closed, which the pool only notices when it uses them.
    pub(crate) async fn unless_refused<T>(
        &self,
        work: impl Future<Output = Result<T, sqlx::Error>>,
    ) -> Result<T, sqlx::Error> {
        let work = pin!(work);
        match future::select(work, pin!(self.connect())).await {
            Either::Left((result, _)) => result,
            Either::Right((Err(error), _)) if error.kind() == io::ErrorKind::ConnectionRefused => {
                Err(sqlx::Error::Io(io::Error::new(
                    error.kind(),
                    format!("{self} refused the connection"),
                )))
            }
            // The pool doesn't retry any other error, but returns it.
            Either::Right((_, work)) => work.await,
        }
    }
}

impl fmt::Display for DatabaseAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ip(address) => address.fmt(f),
            Self::Host(host, port) => write!(f, "{host}:{port}"),
            Self::Socket(path) => path.display().fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        str::FromStr,
        time::{Duration, Instant},
    };

    use sqlx::{PgPool, postgres::PgPoolOptions};

    use super::*;

    /// Far longer than a refusal takes, also on a loaded machine.
    const TIMEOUT: Duration = Duration::from_secs(60);

    fn address(uri: &str) -> DatabaseAddress {
        DatabaseAddress::new(&PgConnectOptions::from_str(uri).unwrap(), None)
    }

    /// Acquires a connection of a new pool for `uri`, and returns the error.
    async fn acquire_error(uri: &str, timeout: Duration) -> sqlx::Error {
        let options = PgConnectOptions::from_str(uri).unwrap();
        let address = DatabaseAddress::new(&options, None);
        let pool = PgPoolOptions::new()
            .acquire_timeout(timeout)
            .connect_lazy_with(options);
        address.unless_refused(pool.acquire()).await.unwrap_err()
    }

    /// A port that refuses connections.
    fn closed_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    #[test]
    fn addresses_are_those_that_sqlx_connects_to() {
        let ip = |ip: &str| DatabaseAddress::Ip(ip.parse().unwrap());
        assert_eq!(address("postgres://u@127.0.0.1:1/d"), ip("127.0.0.1:1"));
        assert_eq!(address("postgres://u@[::1]:1/d"), ip("[::1]:1"));
        assert_eq!(
            address("postgres://u@localhost:1/d"),
            DatabaseAddress::Host("localhost".to_string(), 1)
        );
        let socket = DatabaseAddress::Socket("/run/pg/.s.PGSQL.1".into());
        assert_eq!(address("postgres://u@%2Frun%2Fpg:1/d"), socket);
        assert_eq!(address("postgres:///d?port=1&host=/run/pg"), socket);
        let options = PgConnectOptions::new_without_pgpass().port(1);
        assert_eq!(
            DatabaseAddress::new(&options.clone().host("/run/pg"), None),
            socket
        );
        assert_eq!(
            DatabaseAddress::new(&options.host("db.test"), Some([10, 0, 0, 1].into())),
            ip("10.0.0.1:1")
        );
    }

    #[tokio::test]
    async fn a_refused_connection_fails_at_once() {
        for host in ["127.0.0.1", "localhost"] {
            let port = closed_port();
            let start = Instant::now();
            let error = acquire_error(&format!("postgres://u@{host}:{port}/d"), TIMEOUT).await;
            assert!(start.elapsed() < TIMEOUT / 2, "{:?}", start.elapsed());
            assert_eq!(
                error.to_string(),
                format!("error communicating with database: {host}:{port} refused the connection")
            );
        }
    }

    /// The socket file that a crashed server leaves behind refuses connections.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_unix_socket_without_a_server_fails_at_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(".s.PGSQL.1");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());

        let start = Instant::now();
        let uri = format!("postgres:///d?port=1&host={}", directory.path().display());
        let error = acquire_error(&uri, TIMEOUT).await;
        assert!(start.elapsed() < TIMEOUT / 2, "{:?}", start.elapsed());
        assert!(
            error.to_string().ends_with("refused the connection"),
            "{error}"
        );
    }

    /// A database that starts up accepts the connection and rejects the session, so the pool tries
    /// again until the timeout.
    #[tokio::test]
    async fn a_database_that_starts_up_is_tried_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let sessions = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = sessions.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                // The connection that looks for a refusal sends nothing.
                if stream.read(&mut [0; 1024]).is_ok_and(|read| read > 0) {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let fields = b"SFATAL\0VFATAL\0C57P03\0Mthe database system is starting up\0\0";
                    let length = u32::try_from(fields.len() + 4).unwrap();
                    let _ = stream.write_all(&[b"E", &length.to_be_bytes()[..], fields].concat());
                }
            }
        });

        let uri = format!("postgres://u@127.0.0.1:{port}/d?sslmode=disable");
        let error = acquire_error(&uri, Duration::from_secs(1)).await;
        assert!(matches!(error, sqlx::Error::PoolTimedOut), "{error}");
        assert!(sessions.load(std::sync::atomic::Ordering::SeqCst) > 1);
    }

    /// The pool finds out that its idle connections are closed only when it uses them, and then
    /// opens new ones, which a database that was stopped refuses.
    #[pgls_test_utils::db_test]
    async fn a_database_that_was_stopped_fails_at_once(test_db: PgPool) {
        let upstream = test_db.connect_options();
        let server = (upstream.get_host().to_string(), upstream.get_port());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut server = TcpStream::connect(server).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        });
        let options = upstream.as_ref().clone().host("127.0.0.1").port(port);
        let address = DatabaseAddress::new(&options, None);
        let pool = PgPoolOptions::new()
            .acquire_timeout(TIMEOUT)
            .connect_lazy_with(options);
        drop(pool.acquire().await.unwrap());
        while pool.num_idle() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        // Closes the listener and the connection.
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());
        let start = Instant::now();
        let error = address.unless_refused(pool.acquire()).await.unwrap_err();
        assert!(start.elapsed() < TIMEOUT / 2, "{:?}", start.elapsed());
        assert!(
            error.to_string().ends_with("refused the connection"),
            "{error}"
        );
    }
}
