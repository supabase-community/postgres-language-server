//! A stand-in for a PgBouncer with default settings.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::thread;

/// The code of an `SSLRequest`, in place of the protocol version of a startup message.
const SSL_REQUEST: [u8; 4] = 80_877_103_u32.to_be_bytes();

/// The longest startup message that Postgres accepts, `MAX_STARTUP_PACKET_LENGTH`.
const STARTUP_SIZE_MAX: usize = 10_000;

/// Listens on the returned port of `127.0.0.1` until the process ends. A login with the startup
/// parameter `extra_float_digits` gets the error that PgBouncer 1.26.1 sends. Any other connection
/// is forwarded to the Postgres at `host` and `port`, which is closest to the session mode.
pub fn spawn(host: &str, port: u16) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let listening_on = listener.local_addr()?.port();
    let host = host.to_string();
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let host = host.clone();
            // An error is a side that closed the connection, which ends it for the other too.
            thread::spawn(move || serve(client, &host, port));
        }
    });
    Ok(listening_on)
}

fn serve(mut client: TcpStream, host: &str, port: u16) -> io::Result<()> {
    let mut startup = read_startup(&mut client)?;
    if startup == SSL_REQUEST {
        client.write_all(b"N")?;
        startup = read_startup(&mut client)?;
    }
    if startup
        .split(|byte| *byte == 0)
        .any(|field| field == b"extra_float_digits")
    {
        let fields = b"SFATAL\0C08P01\0Munsupported startup parameter: extra_float_digits\0\0";
        let length = u32::try_from(fields.len() + 4).map_err(io::Error::other)?;
        client.write_all(b"E")?;
        client.write_all(&length.to_be_bytes())?;
        return client.write_all(fields);
    }

    let mut server = TcpStream::connect((host, port))?;
    let length = u32::try_from(startup.len() + 4).map_err(io::Error::other)?;
    server.write_all(&length.to_be_bytes())?;
    server.write_all(&startup)?;
    let (mut from_server, mut to_client) = (server.try_clone()?, client.try_clone()?);
    thread::spawn(move || {
        let _ = io::copy(&mut from_server, &mut to_client);
        let _ = to_client.shutdown(Shutdown::Both);
    });
    let copied = io::copy(&mut client, &mut server);
    let _ = server.shutdown(Shutdown::Both);
    copied.map(drop)
}

/// Reads a startup message without its length, which comes first and counts itself.
fn read_startup(client: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    client.read_exact(&mut length)?;
    let size = u32::from_be_bytes(length) as usize;
    if !(8..=STARTUP_SIZE_MAX).contains(&size) {
        return Err(io::Error::other(format!(
            "a startup message of {size} bytes"
        )));
    }
    let mut message = vec![0; size - 4];
    client.read_exact(&mut message)?;
    Ok(message)
}
