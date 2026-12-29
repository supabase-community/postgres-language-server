//! `lsp-proxy`, the process that an editor starts: it forwards the messages between the editor and
//! the daemon.

use std::cell::RefCell;
use std::future::pending;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::sleep;

use crate::CliDiagnostic;
use crate::commands::LogOptions;
use crate::service::{Launch, ensure_daemon, open_socket};

pub(crate) fn lsp_proxy(
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
) -> Result<(), CliDiagnostic> {
    let launch = Launch::shared_or_own(config_path)?;
    let rt = crate::runtime()?;
    let result = rt.block_on(start_lsp_proxy(&launch, log_options));
    // A read of stdin can't be cancelled. Dropping the runtime would wait for it, i.e. for the client
    // to send something or to close, although the daemon is gone.
    rt.shutdown_background();
    result
}

/// How often the proxy connects until a daemon answers. A daemon that is about to stop, as its last
/// client left, closes the connection without an answer; the next one is usually new.
const DAEMON_ATTEMPTS_MAX: u32 = 20;

/// The pause after the first of these attempts, in which a daemon that stops closes its socket. Each
/// pause is longer by as much, so that they are two seconds together on a machine short of CPU time.
const DAEMON_ATTEMPT_INTERVAL: Duration = Duration::from_millis(10);

/// Start a proxy process.
/// Receives a process via `stdin` and then copy the content to the LSP socket.
/// Copy to the process on `stdout` when the LSP responds to a message
///
/// Ends when the daemon closes the connection, so that the client can start the server again.
async fn start_lsp_proxy(launch: &Launch, log_options: &LogOptions) -> Result<(), CliDiagnostic> {
    let mut client = Client {
        input: io::stdin(),
        output: io::stdout(),
        unanswered: Some(Vec::new()),
        is_closed: false,
    };
    for attempt in 0..DAEMON_ATTEMPTS_MAX {
        sleep(DAEMON_ATTEMPT_INTERVAL * attempt).await;
        ensure_daemon(launch, true, Some(log_options)).await?;
        let Some((read, write)) = open_socket(launch.key()).await? else {
            continue;
        };
        client.forward(read, write).await?;
        if client.unanswered.is_none() || client.is_closed {
            return Ok(());
        }
    }
    let message = format!("the daemon closed {DAEMON_ATTEMPTS_MAX} connections without an answer");
    Err(io::Error::new(io::ErrorKind::ConnectionAborted, message).into())
}

/// How long the proxy waits on Windows for answers after the client closed its input. A pipe can't
/// be closed in one direction, so the daemon isn't told, and doesn't close it.
const PIPE_DRAIN_DURATION_MAX: Duration = Duration::from_secs(5);

const FORWARD_BUFFER_BYTES: usize = 8 * 1024;

/// The most bytes of a client that are kept until the daemon answers. A client waits for the answer
/// to `initialize`, which takes kilobytes, before it sends anything else.
const UNANSWERED_BYTES_MAX: usize = 16 * 1024 * 1024;

/// The client of the proxy.
struct Client<I, O> {
    input: I,
    output: O,
    /// What the client sent, until the first answer of a daemon. It is sent to the next daemon if
    /// this one closes the connection before it. `None` since the answer: what follows is never sent
    /// twice.
    unanswered: Option<Vec<u8>>,
    /// Whether the client closed its input.
    is_closed: bool,
}

impl<I: AsyncRead + Unpin, O: AsyncWrite + Unpin> Client<I, O> {
    /// Forwards the messages between the client and a daemon until the daemon closes the connection.
    /// Fails if the client can't be written to.
    async fn forward(
        &mut self,
        mut read: impl AsyncRead + Unpin,
        mut write: impl AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let Self {
            input,
            output,
            unanswered,
            is_closed,
        } = self;
        let start = unanswered.clone().unwrap_or_default();
        let unanswered = RefCell::new(unanswered);

        let copy_input = async {
            // Ends when the client closes its input, or the daemon the connection.
            let copied = async {
                write.write_all(&start).await?;
                let mut buffer = vec![0; FORWARD_BUFFER_BYTES];
                while !*is_closed {
                    let length = input.read(&mut buffer).await?;
                    let bytes = buffer.get(..length).unwrap_or_default();
                    *is_closed = bytes.is_empty();
                    // Before the write: this can be cancelled there.
                    remember(&mut unanswered.borrow_mut(), bytes);
                    write.write_all(bytes).await?;
                }
                io::Result::Ok(())
            };
            // The daemon closed the connection, which ends the other direction, or the input failed.
            let _ = copied.await;
            // Tells the daemon that there is no more input. It closes the connection.
            let _ = write.shutdown().await;
            if cfg!(windows) {
                sleep(PIPE_DRAIN_DURATION_MAX).await;
            } else {
                pending::<()>().await;
            }
        };
        let copy_output = async {
            let mut buffer = vec![0; FORWARD_BUFFER_BYTES];
            loop {
                // An error is a closed connection too, e.g. a reset one.
                let length = read.read(&mut buffer).await.unwrap_or_default();
                let bytes = buffer.get(..length).unwrap_or_default();
                if bytes.is_empty() {
                    return io::Result::Ok(());
                }
                unanswered.borrow_mut().take();
                output.write_all(bytes).await?;
                output.flush().await?;
            }
        };
        tokio::select! {
            result = copy_output => result,
            () = copy_input => Ok(()),
        }
    }
}

/// Adds `bytes` to what the client sent and no daemon answered. Beyond [UNANSWERED_BYTES_MAX], it is
/// dropped, and the proxy ends if the daemon closes the connection.
fn remember(unanswered: &mut Option<Vec<u8>>, bytes: &[u8]) {
    if let Some(sent) = unanswered {
        if sent.len().saturating_add(bytes.len()) > UNANSWERED_BYTES_MAX {
            // Not logged with `tracing`, which only the daemon sets up.
            eprintln!("The client sent more than {UNANSWERED_BYTES_MAX} bytes before an answer");
            *unanswered = None;
        } else {
            sent.extend_from_slice(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that stops closes the connection. What the client sent goes to the next one, until
    /// one answers.
    #[tokio::test]
    async fn a_client_is_served_by_the_next_daemon() {
        let (mut editor, input) = io::duplex(1024);
        let mut client = Client {
            input,
            output: Vec::new(),
            unanswered: Some(Vec::new()),
            is_closed: false,
        };

        // It stops before the client sent anything.
        let (proxy, daemon) = io::duplex(1024);
        let (read, write) = io::split(proxy);
        drop(daemon);
        client.forward(read, write).await.unwrap();
        assert_eq!(client.unanswered.as_deref(), Some(&b""[..]));

        // It stops after it got a message.
        let (proxy, mut daemon) = io::duplex(1024);
        let (read, write) = io::split(proxy);
        let mut received = [0; 7];
        let (forwarded, ()) = tokio::join!(client.forward(read, write), async {
            editor.write_all(b"message").await.unwrap();
            daemon.read_exact(&mut received).await.unwrap();
            drop(daemon);
        });
        forwarded.unwrap();
        assert_eq!(&received, b"message");
        assert_eq!(client.unanswered.as_deref(), Some(&b"message"[..]));

        let (proxy, mut daemon) = io::duplex(1024);
        let (read, write) = io::split(proxy);
        let mut received = [0; 11];
        let (forwarded, ()) = tokio::join!(client.forward(read, write), async {
            daemon.read_exact(&mut received[..7]).await.unwrap();
            daemon.write_all(b"answer").await.unwrap();
            editor.write_all(b"next").await.unwrap();
            daemon.read_exact(&mut received[7..]).await.unwrap();
            drop(daemon);
        });
        forwarded.unwrap();
        assert_eq!(&received, b"messagenext");
        assert_eq!(client.output, b"answer");
        // It ends now, rather than to send answered messages again.
        assert_eq!(client.unanswered, None);
    }
}
