use std::{
    fmt::{self, Write as _},
    io,
};

use termcolor::{Color, ColorSpec, WriteColor};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{MarkupElement, fmt::MarkupElements};

use super::Write;

/// Adapter struct implementing [Write] over types implementing [WriteColor]
pub struct Termcolor<W>(pub W);

impl<W> Write for Termcolor<W>
where
    W: WriteColor,
{
    fn write_str(&mut self, elements: &MarkupElements, content: &str) -> io::Result<()> {
        with_format(&mut self.0, elements, |writer| {
            let mut adapter = SanitizeAdapter {
                writer,
                error: Ok(()),
            };

            match adapter.write_str(content) {
                Ok(()) => Ok(()),
                Err(..) => {
                    if adapter.error.is_err() {
                        adapter.error
                    } else {
                        // SanitizeAdapter can only fail if the underlying
                        // writer returns an error
                        unreachable!()
                    }
                }
            }
        })
    }

    fn write_fmt(&mut self, elements: &MarkupElements, content: fmt::Arguments) -> io::Result<()> {
        with_format(&mut self.0, elements, |writer| {
            let mut adapter = SanitizeAdapter {
                writer,
                error: Ok(()),
            };

            match adapter.write_fmt(content) {
                Ok(()) => Ok(()),
                Err(..) => {
                    if adapter.error.is_err() {
                        adapter.error
                    } else {
                        Err(io::Error::other("a Display formatter returned an error"))
                    }
                }
            }
        })
    }
}

/// Applies the current format in `state` to `writer`, calls `func` to
/// print a piece of text, then reset the printing format
fn with_format<W>(
    writer: &mut W,
    state: &MarkupElements,
    func: impl FnOnce(&mut W) -> io::Result<()>,
) -> io::Result<()>
where
    W: WriteColor,
{
    let mut color = ColorSpec::new();
    let mut link = None;
    let mut inverse = false;

    state.for_each(&mut |elements| {
        for element in elements {
            match element {
                MarkupElement::Inverse => {
                    inverse = !inverse;
                }
                MarkupElement::Hyperlink { href } => {
                    link = Some(href);
                }
                _ => {
                    element.update_color(&mut color);
                }
            }
        }

        Ok(())
    })?;

    if inverse {
        let fg = color.fg().map_or(Color::White, |c| *c);
        let bg = color.bg().map_or(Color::Black, |c| *c);
        color.set_bg(Some(fg));
        color.set_fg(Some(bg));
    }

    if let Err(err) = writer.set_color(&color) {
        writer.reset()?;
        return Err(err);
    }

    let mut reset_link = false;
    if let Some(href) = link {
        // `is_synchronous` is used to check if the underlying writer
        // is using the Windows Console API, that does not support ANSI
        // escape codes. Generally this would only be true when running
        // in the legacy `cmd.exe` terminal emulator, since in modern
        // clients like the Windows Terminal ANSI is used instead
        if writer.supports_color() && !writer.is_synchronous() {
            write!(writer, "\x1b]8;;{href}\x1b\\")?;
            reset_link = true;
        }
    }

    let result = func(writer);

    if reset_link {
        write!(writer, "\x1b]8;;\x1b\\")?;
    }

    writer.reset()?;
    result
}

/// Adapter [fmt::Write] calls to [io::Write] with sanitization,
/// implemented as an internal struct to avoid exposing [fmt::Write] on
/// [Termcolor]
struct SanitizeAdapter<W> {
    writer: W,
    error: io::Result<()>,
}

impl<W> SanitizeAdapter<W>
where
    W: WriteColor,
{
    fn write_bytes(&mut self, bytes: &[u8]) -> fmt::Result {
        if let Err(err) = self.writer.write_all(bytes) {
            self.error = Err(err);
            return Err(fmt::Error);
        }
        Ok(())
    }

    fn write_grapheme(&mut self, grapheme: &str) -> fmt::Result {
        let mut buffer = [0; 4];
        let width = UnicodeWidthStr::width(grapheme);
        let is_whitespace = grapheme_is_whitespace(grapheme);

        // A control character like the `ESC` that starts an escape sequence would let the
        // text, e.g. a quoted identifier, control the terminal.
        if !is_whitespace && (width == 0 || grapheme.chars().any(char::is_control)) {
            let encoded = char::REPLACEMENT_CHARACTER.encode_utf8(&mut buffer);
            return self.write_bytes(encoded.as_bytes());
        }

        // Unicode is currently poorly supported on most Windows
        // terminal clients, so we always strip emojis in Windows
        if (cfg!(windows) || !self.writer.supports_color())
            && !grapheme.is_ascii()
            && let Some(first) = grapheme.chars().next()
        {
            let encoded = unicode_to_ascii(first).encode_utf8(&mut buffer);
            return self.write_bytes(encoded.as_bytes());
        }

        self.write_bytes(grapheme.as_bytes())
    }
}

/// The length of the run of printable ASCII at the start of `text` that can be written as is:
/// each of its characters is a grapheme of width 1 that's neither a control character nor
/// changed on Windows. The last one is left out when a non-ASCII character follows it, as a
/// combining mark joins the grapheme of the character before it.
fn printable_ascii_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let len = bytes
        .iter()
        .position(|byte| !matches!(byte, b' '..=b'~'))
        .unwrap_or(bytes.len());
    match bytes.get(len) {
        Some(next) if !next.is_ascii() => len.saturating_sub(1),
        _ => len,
    }
}

impl<W> fmt::Write for SanitizeAdapter<W>
where
    W: WriteColor,
{
    /// Cost: O(content), with one write per run of printable ASCII and per other grapheme. One
    /// write per grapheme made printing the 45 MB of diagnostics of `format` on 20,000 files
    /// take most of its time.
    fn write_str(&mut self, content: &str) -> fmt::Result {
        let mut rest = content;
        while !rest.is_empty() {
            let ascii_len = printable_ascii_len(rest);
            if ascii_len > 0 {
                let (ascii, after) = rest.split_at(ascii_len);
                self.write_bytes(ascii.as_bytes())?;
                rest = after;
                continue;
            }
            // `rest` starts at a grapheme boundary: after the start of `content`, after a
            // printable ASCII character followed by another one, or after a grapheme.
            let Some(grapheme) = rest.graphemes(true).next() else {
                break;
            };
            self.write_grapheme(grapheme)?;
            rest = rest.get(grapheme.len()..).unwrap_or_default();
        }

        Ok(())
    }
}

/// Determines if a unicode grapheme consists only of code points
/// which are considered whitespace characters in ASCII
fn grapheme_is_whitespace(grapheme: &str) -> bool {
    grapheme.chars().all(|c| c.is_whitespace())
}

/// Replace emoji characters with similar but more widely supported ASCII
/// characters
fn unicode_to_ascii(c: char) -> char {
    match c {
        '\u{2714}' => '\u{221a}',
        '\u{2139}' => 'i',
        '\u{26a0}' => '!',
        '\u{2716}' => '\u{00d7}',
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use std::{fmt::Write, str::from_utf8};

    use super::SanitizeAdapter;

    #[test]
    fn test_printing_complex_emojis() {
        const INPUT: &str = "⚠️1️⃣ℹ️";
        const OUTPUT: &str = "⚠️1️⃣ℹ️";
        const WINDOWS_OUTPUT: &str = "!1i";

        let mut buffer = Vec::new();

        {
            let writer = termcolor::Ansi::new(&mut buffer);
            let mut adapter = SanitizeAdapter {
                writer,
                error: Ok(()),
            };

            adapter.write_str(INPUT).unwrap();
            adapter.error.unwrap();
        }

        if cfg!(windows) {
            assert_eq!(from_utf8(&buffer).unwrap(), WINDOWS_OUTPUT);
        } else {
            assert_eq!(from_utf8(&buffer).unwrap(), OUTPUT);
        }
    }

    #[test]
    fn test_replacing_control_characters() {
        const INPUT: &str = "\"a\x1b[2J\x1b]8;;x\x07\u{9b}31m\u{7f}\"\tb\r\nc";
        const OUTPUT: &str = "\"a\u{fffd}[2J\u{fffd}]8;;x\u{fffd}\u{fffd}31m\u{fffd}\"\tb\r\nc";

        let mut buffer = Vec::new();

        {
            let writer = termcolor::Ansi::new(&mut buffer);
            let mut adapter = SanitizeAdapter {
                writer,
                error: Ok(()),
            };

            adapter.write_str(INPUT).unwrap();
            adapter.error.unwrap();
        }

        assert_eq!(from_utf8(&buffer).unwrap(), OUTPUT);
    }

    /// The previous implementation, which wrote every grapheme on its own.
    fn write_per_grapheme(writer: &mut impl termcolor::WriteColor, content: &str) {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;

        for grapheme in content.graphemes(true) {
            let width = UnicodeWidthStr::width(grapheme);
            let is_whitespace = super::grapheme_is_whitespace(grapheme);
            if !is_whitespace && (width == 0 || grapheme.chars().any(char::is_control)) {
                write!(writer, "{}", char::REPLACEMENT_CHARACTER).unwrap();
                continue;
            }
            if (cfg!(windows) || !writer.supports_color())
                && !grapheme.is_ascii()
                && let Some(first) = grapheme.chars().next()
            {
                write!(writer, "{}", super::unicode_to_ascii(first)).unwrap();
                continue;
            }
            writer.write_all(grapheme.as_bytes()).unwrap();
        }
    }

    /// Writing runs of printable ASCII at once writes the same bytes as writing every grapheme,
    /// also where a combining mark or a joiner follows an ASCII character.
    #[test]
    fn runs_of_ascii_write_the_same_bytes() {
        let inputs = [
            "",
            "select 1 from t;",
            "e\u{301}",
            "abe\u{301}cd",
            "a\u{200d}b",
            "1\u{fe0f}\u{20e3} 1",
            "x\u{1f1e9}\u{1f1ea}\u{1f1e9}y",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} family",
            "ab\r\ncd\n\te\x1b[31m",
            "a\u{9b}b\u{7f}c~",
            "\u{0915}\u{094d}\u{0937}a",
            "\u{301}leading mark",
            "⚠️ warning ℹ️ info ✖ \u{2714}",
            "a\u{a0}b\u{2028}c",
        ];
        for input in inputs {
            for color in [true, false] {
                let mut expected = Vec::new();
                let mut actual = Vec::new();
                if color {
                    write_per_grapheme(&mut termcolor::Ansi::new(&mut expected), input);
                    let mut adapter = SanitizeAdapter {
                        writer: termcolor::Ansi::new(&mut actual),
                        error: Ok(()),
                    };
                    adapter.write_str(input).unwrap();
                } else {
                    write_per_grapheme(&mut termcolor::NoColor::new(&mut expected), input);
                    let mut adapter = SanitizeAdapter {
                        writer: termcolor::NoColor::new(&mut actual),
                        error: Ok(()),
                    };
                    adapter.write_str(input).unwrap();
                }
                assert_eq!(
                    from_utf8(&actual).unwrap(),
                    from_utf8(&expected).unwrap(),
                    "{input:?}, color: {color}"
                );
            }
        }
    }
}
