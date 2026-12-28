//! A fake Postgres server that rejects every login. Tests of rejected passwords use it instead of
//! the shared test database, and can count the logins.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};

/// The longest message that the server reads. A startup message and a password are far shorter.
const MESSAGE_BYTES_MAX: usize = 10_000;

/// The code of an `SSLRequest`, which has no protocol version.
const SSL_REQUEST: [u8; 4] = 80_877_103_u32.to_be_bytes();

/// See the module documentation. It runs until the process of the test ends.
pub struct RejectingServer {
    pub port: u16,
    passwords: Arc<Mutex<Vec<String>>>,
}

impl RejectingServer {
    /// Starts a server that asks for the password, and then rejects it with `code` and `message`.
    pub fn start(code: &'static str, message: &'static str) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let passwords = Arc::<Mutex<Vec<String>>>::default();
        let received = Arc::clone(&passwords);
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let received = Arc::clone(&received);
                std::thread::spawn(move || reject(connection, &received, code, message));
            }
        });
        Ok(Self { port, passwords })
    }

    /// The passwords of the logins so far, oldest first. A connection that sends none, e.g. one
    /// that only checks the port, isn't a login.
    pub fn passwords(&self) -> Vec<String> {
        self.passwords
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn reject(
    mut connection: TcpStream,
    passwords: &Mutex<Vec<String>>,
    code: &str,
    message: &str,
) -> io::Result<()> {
    let mut startup = read_message(&mut connection)?;
    if startup == SSL_REQUEST {
        connection.write_all(b"N")?;
        startup = read_message(&mut connection)?;
    }
    drop(startup);

    // `AuthenticationCleartextPassword`
    connection.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 3])?;
    connection.read_exact(&mut [0])?;
    let password = read_message(&mut connection)?;
    let password = String::from_utf8_lossy(&password)
        .trim_end_matches('\0')
        .to_string();
    passwords
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(password);

    let fields = format!("SFATAL\0VFATAL\0C{code}\0M{message}\0\0");
    let length = u32::try_from(fields.len() + 4).map_err(io::Error::other)?;
    connection.write_all(b"E")?;
    connection.write_all(&length.to_be_bytes())?;
    connection.write_all(fields.as_bytes())
}

/// Reads the length of a message and what follows it.
fn read_message(connection: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    connection.read_exact(&mut length)?;
    let length = usize::try_from(u32::from_be_bytes(length))
        .ok()
        .and_then(|length| length.checked_sub(4))
        .filter(|length| *length <= MESSAGE_BYTES_MAX)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut message = vec![0; length];
    connection.read_exact(&mut message)?;
    Ok(message)
}
