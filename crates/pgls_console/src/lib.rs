//! # pgls_console

use std::io;
use std::io::{IsTerminal, Read, Write};
use std::panic::RefUnwindSafe;
use termcolor::{Ansi, BufferedStandardStream, ColorChoice, NoColor, WriteColor};
use write::Termcolor;

pub mod fmt;
mod markup;
mod utils;
mod write;

pub use self::markup::{Markup, MarkupBuf, MarkupElement, MarkupNode};
pub use pgls_markup::markup;
pub use utils::*;

/// Determines the "output stream" a message should get printed to
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    /// Print the message to the `Error` stream of the console, for instance
    /// "stderr" for the [EnvConsole]
    Error,
    /// Print the message to the `Log` stream of the console, for instance
    /// "stdout" for the [EnvConsole]
    Log,
}

/// Generic abstraction over printing markup and diagnostics to an output,
/// which can be a terminal, a file, a memory buffer ...
pub trait Console: Send + Sync + RefUnwindSafe {
    /// Prints a message (formatted using [markup!]) to the console.
    ///
    /// It adds a new line at the end.
    fn println(&mut self, level: LogLevel, args: Markup);

    /// Prints a message (formatted using [markup!]) to the console.
    fn print(&mut self, level: LogLevel, args: Markup);

    /// Reads the whole input, or `None` if there is none to read, like a terminal.
    fn read(&mut self) -> io::Result<Option<String>>;

    /// How [render_line] renders a message for `level` ahead of time, so that
    /// [Console::write_bytes] prints it as [Console::println] would: `Some(true)` with escape
    /// codes for the colors, `Some(false)` without colors, and `None` when a message can't be
    /// rendered to bytes, e.g. because colors are calls to the legacy Windows console API.
    fn byte_colors(&self, level: LogLevel) -> Option<bool> {
        let _ = level;
        None
    }

    /// Prints `bytes` that [render_line] rendered with the colors of [Console::byte_colors] as
    /// they are.
    fn write_bytes(&mut self, level: LogLevel, bytes: &[u8]);
}

/// Renders `args` and a new line to `bytes`, as [Console::println] prints them to a console
/// whose [Console::byte_colors] is `colors`, so that work like rendering diagnostics can run
/// on other threads than the one that owns the console.
pub fn render_line(bytes: &mut Vec<u8>, colors: bool, args: Markup) -> io::Result<()> {
    fn render(out: &mut impl WriteColor, args: Markup) -> io::Result<()> {
        fmt::Formatter::new(&mut Termcolor(&mut *out)).write_markup(args)?;
        writeln!(out)
    }
    if colors {
        render(&mut Ansi::new(bytes), args)
    } else {
        render(&mut NoColor::new(bytes), args)
    }
}

/// Extension trait for [Console] providing convenience printing methods
pub trait ConsoleExt: Console {
    /// Prints a piece of markup with level [LogLevel::Error]
    fn error(&mut self, args: Markup);

    /// Prints a piece of markup with level [LogLevel::Log]
    ///
    /// Logs a message, adds a new line at the end.
    fn log(&mut self, args: Markup);

    /// Prints a piece of markup with level [LogLevel::Log]
    ///
    /// It doesn't add any line
    fn append(&mut self, args: Markup);
}

impl<T: Console + ?Sized> ConsoleExt for T {
    fn error(&mut self, args: Markup) {
        self.println(LogLevel::Error, args);
    }

    fn log(&mut self, args: Markup) {
        self.println(LogLevel::Log, args);
    }

    fn append(&mut self, args: Markup) {
        self.print(LogLevel::Log, args);
    }
}

/// Implementation of [Console] printing messages to the standard output and standard error
///
/// Both streams are buffered and flushed after every message, so a message costs a few `write`
/// calls instead of one per character, and nothing is left in a buffer when the process exits,
/// panics or reads stdin.
pub struct EnvConsole {
    /// Channel to print messages
    out: BufferedStandardStream,
    /// Channel to print errors
    err: BufferedStandardStream,
    /// Channel to read arbitrary input
    r#in: io::Stdin,
    /// Whether the reader of `out` has gone away
    out_closed: bool,
    /// Whether the reader of `err` has gone away
    err_closed: bool,
}

#[derive(Debug, Clone)]
pub enum ColorMode {
    /// Always print color using either ANSI or the Windows Console API
    Enabled,
    /// Never print colors
    Disabled,
    /// Print colors if stdout / stderr are determined to be TTY / Console
    /// streams, and the `TERM=dumb` and `NO_COLOR` environment variables are
    /// not set
    Auto,
}

impl EnvConsole {
    fn compute_color(colors: ColorMode) -> (ColorChoice, ColorChoice) {
        match colors {
            ColorMode::Enabled => (ColorChoice::Always, ColorChoice::Always),
            ColorMode::Disabled => (ColorChoice::Never, ColorChoice::Never),
            ColorMode::Auto => {
                let stdout = if io::stdout().is_terminal() {
                    ColorChoice::Auto
                } else {
                    ColorChoice::Never
                };

                let stderr = if io::stderr().is_terminal() {
                    ColorChoice::Auto
                } else {
                    ColorChoice::Never
                };

                (stdout, stderr)
            }
        }
    }

    pub fn new(colors: ColorMode) -> Self {
        let (out_mode, err_mode) = Self::compute_color(colors);

        Self {
            out: BufferedStandardStream::stdout(out_mode),
            err: BufferedStandardStream::stderr(err_mode),
            r#in: io::stdin(),
            out_closed: false,
            err_closed: false,
        }
    }

    pub fn set_color(&mut self, colors: ColorMode) {
        let (out_mode, err_mode) = Self::compute_color(colors);
        self.out = BufferedStandardStream::stdout(out_mode);
        self.err = BufferedStandardStream::stderr(err_mode);
    }

    /// Runs `func` on the stream for `level`, then flushes it, even if `func` failed halfway.
    ///
    /// A broken pipe means nobody reads the stream anymore, e.g. when the output is piped into
    /// `head`, so the stream is marked as closed and later output to it is dropped instead of
    /// panicking. Ported from biome's `EnvConsole::write_with`.
    fn write_with(
        &mut self,
        level: LogLevel,
        func: impl FnOnce(&mut BufferedStandardStream) -> io::Result<()>,
    ) {
        let (stream, closed) = match level {
            LogLevel::Error => (&mut self.err, &mut self.err_closed),
            LogLevel::Log => (&mut self.out, &mut self.out_closed),
        };

        if *closed {
            return;
        }

        let written = func(stream);
        match written.and(stream.flush()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => *closed = true,
            Err(error) => panic!("failed to write to the console: {error}"),
        }
    }
}

impl Default for EnvConsole {
    fn default() -> Self {
        Self::new(ColorMode::Auto)
    }
}

impl Console for EnvConsole {
    fn println(&mut self, level: LogLevel, args: Markup) {
        self.write_with(level, |out| {
            fmt::Formatter::new(&mut Termcolor(&mut *out)).write_markup(args)?;
            writeln!(out)
        });
    }

    fn print(&mut self, level: LogLevel, args: Markup) {
        self.write_with(level, |out| {
            fmt::Formatter::new(&mut Termcolor(&mut *out)).write_markup(args)?;
            write!(out, "")
        });
    }

    fn byte_colors(&self, level: LogLevel) -> Option<bool> {
        let stream = match level {
            LogLevel::Error => &self.err,
            LogLevel::Log => &self.out,
        };
        // A synchronous stream sets colors with calls to the Windows console API.
        match (stream.supports_color(), stream.is_synchronous()) {
            (false, _) => Some(false),
            (true, false) => Some(true),
            (true, true) => None,
        }
    }

    fn write_bytes(&mut self, level: LogLevel, bytes: &[u8]) {
        self.write_with(level, |out| out.write_all(bytes));
    }

    fn read(&mut self) -> io::Result<Option<String>> {
        // Here we check if stdin is redirected. If not, we bail.
        //
        // Doing this check allows us to pipe stdin to rome, without expecting
        // user content when we call `read_to_string`
        if io::stdin().is_terminal() {
            return Ok(None);
        }
        let mut handle = self.r#in.lock();
        let mut buffer = String::new();
        handle.read_to_string(&mut buffer)?;
        Ok(Some(buffer))
    }
}

/// Implementation of [Console] storing all printed messages to a memory buffer
#[derive(Default, Debug)]
pub struct BufferConsole {
    pub out_buffer: Vec<Message>,
    pub in_buffer: Vec<String>,
    pub print_json: bool,
}

impl BufferConsole {
    pub fn with_json(mut self) -> Self {
        self.print_json = true;
        self
    }
}

/// Individual message entry printed to a [BufferConsole]
#[derive(Debug)]
pub struct Message {
    pub level: LogLevel,
    pub content: MarkupBuf,
}

impl Console for BufferConsole {
    fn println(&mut self, level: LogLevel, args: Markup) {
        self.out_buffer.push(Message {
            level,
            content: args.to_owned(),
        });
    }

    fn print(&mut self, level: LogLevel, args: Markup) {
        self.out_buffer.push(Message {
            level,
            content: args.to_owned(),
        });
    }
    fn write_bytes(&mut self, level: LogLevel, bytes: &[u8]) {
        // Only reached if `byte_colors` returns `Some`, which it doesn't: the bytes are kept as
        // text so that a test still sees them.
        self.out_buffer.push(Message {
            level,
            content: MarkupBuf(vec![markup::MarkupNodeBuf {
                elements: Vec::new(),
                content: String::from_utf8_lossy(bytes).into_owned(),
            }]),
        });
    }

    fn read(&mut self) -> io::Result<Option<String>> {
        // for the time being we simple return the first message, as we don't
        // particular use case for multiple prompts
        Ok(self.in_buffer.first().cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::{Markup, MarkupElement, MarkupNode, render_line, write::Termcolor};
    use std::io::Write;
    use termcolor::Buffer;

    /// Writes `args` and a new line to `buffer` as [super::EnvConsole::println] writes them to
    /// its stream.
    fn println_to(mut buffer: Buffer, args: Markup) -> Vec<u8> {
        super::fmt::Formatter::new(&mut Termcolor(&mut buffer))
            .write_markup(args)
            .unwrap();
        writeln!(buffer).unwrap();
        buffer.into_inner()
    }

    #[test]
    fn render_line_renders_like_the_console_prints() {
        let nodes = [
            MarkupNode {
                elements: &[MarkupElement::Error, MarkupElement::Emphasis],
                content: &"error",
            },
            MarkupNode {
                elements: &[MarkupElement::Hyperlink {
                    href: "https://example.com".into(),
                }],
                content: &" link",
            },
        ];

        let mut colored = Vec::new();
        render_line(&mut colored, true, Markup(&nodes)).unwrap();
        assert_eq!(colored, println_to(Buffer::ansi(), Markup(&nodes)));
        assert!(colored.contains(&0x1b));

        let mut plain = Vec::new();
        render_line(&mut plain, false, Markup(&nodes)).unwrap();
        assert_eq!(plain, println_to(Buffer::no_color(), Markup(&nodes)));
        assert_eq!(plain, b"error link\n");
    }
}
