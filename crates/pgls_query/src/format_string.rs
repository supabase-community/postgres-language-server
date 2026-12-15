//! The format strings of Postgres' `format()` function.

use crate::{
    NodeEnum, QualifiedName,
    protobuf::{Node, a_const},
};
use std::borrow::Cow;
use std::ops::Range;

/// The format string of a call of `format()`, like `'%s = %L'` in `format('%s = %L', k, v)`.
///
/// Port of the parser of [`text_format`], which scans the string each time the function runs,
/// and raises the first error it meets.
///
/// [`text_format`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L5899
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatString<'a> {
    /// Borrowed if a single string literal spells the string.
    text: Cow<'a, str>,
}

/// What [`FormatString::check`] finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatCheck {
    /// The error that `format()` raises with the format string, if any.
    pub error: Option<FormatError>,
    /// For each argument after the format string, whether a conversion reads it, up to the
    /// error. Empty if the number of arguments is unknown.
    pub read: Vec<bool>,
    /// For each argument after the format string, whether a `%s` inserts it as it is, without
    /// quoting, up to the error. Empty if the number of arguments is unknown.
    pub unquoted: Vec<bool>,
}

/// An error that `format()` raises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError {
    pub kind: FormatErrorKind,
    /// The bytes of the format string from the `%` of the specifier to where Postgres stops.
    pub specifier: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatErrorKind {
    /// `unterminated format() type specifier`: the string ends inside a specifier, like `'%'`
    /// or `'%1$'`.
    Unterminated,
    /// `unrecognized format() type specifier "%c"`: the type of the specifier is not `s`, `I`
    /// or `L`, like in `'%d'`.
    UnrecognizedType(char),
    /// `format specifies argument 0, but arguments are numbered from 1`, like `'%0$s'`.
    ArgumentZero,
    /// `width argument position must be ended by "$"`, like `'%*1s'`.
    WidthPositionWithoutDollar,
    /// `number is out of range`: a position or width doesn't fit an `int4`.
    NumberOutOfRange,
    /// `too few arguments for format()`: the specifier reads this argument, counted from 1 after
    /// the format string, and the call has fewer.
    TooFewArguments(u32),
}

/// What [`text_format_parse_format`] reads between the `%` and the type of a specifier.
///
/// [`text_format_parse_format`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L6225
struct Specifier {
    /// The explicit position of the value, like `2` in `%2$s`.
    argument: Option<u32>,
    /// The argument with the width, like `*` (the next one) or `*2$`.
    width: Option<Width>,
}

enum Width {
    Next,
    At(u32),
}

/// The scan of a format string, at the byte `at`.
struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    /// The `%` of the current specifier.
    start: usize,
}

impl<'a> FormatString<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text: Cow::Borrowed(text),
        }
    }

    /// The value of a string literal expression: a literal, also cast to `text` or with a
    /// `COLLATE`, or a concatenation of them with `||`, which [`text_format`] gets as `text`.
    ///
    /// Cost: a walk over the expression, and a copy of the string so far for each `||`.
    ///
    /// [`text_format`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L5899
    pub(crate) fn of(expr: &'a Node) -> Option<Self> {
        match expr.node.as_ref()? {
            NodeEnum::AConst(constant) => match constant.val.as_ref()? {
                a_const::Val::Sval(text) => Some(Self::new(&text.sval)),
                _ => None,
            },
            NodeEnum::TypeCast(cast) => {
                let type_name = cast.type_name.as_ref()?;
                if QualifiedName::of_type_name(type_name)?.builtin()? != "text"
                    || !type_name.array_bounds.is_empty()
                {
                    return None;
                }
                Self::of(cast.arg.as_deref()?)
            }
            NodeEnum::CollateClause(collate) => Self::of(collate.arg.as_deref()?),
            NodeEnum::AExpr(expr) if expr.is_concatenation() => {
                let left = Self::of(expr.lexpr.as_deref()?)?;
                let right = Self::of(expr.rexpr.as_deref()?)?;
                let mut text = left.text.into_owned();
                text.push_str(&right.text);
                Some(Self {
                    text: Cow::Owned(text),
                })
            }
            _ => None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The string, if a single string literal spells it, unlike `'%s' || ' %s'`.
    pub fn literal(&self) -> Option<&'a str> {
        match self.text {
            Cow::Borrowed(text) => Some(text),
            Cow::Owned(_) => None,
        }
    }

    /// Scans the format string like `format()` does when it is called with `arguments` arguments
    /// after it. With `None`, a `VARIADIC` array whose length we don't know, only the errors of
    /// the string itself are reported, which Postgres raises whatever the arguments, if no other
    /// error comes first.
    ///
    /// Cost: O(length of the string).
    pub fn check(&self, arguments: Option<usize>) -> FormatCheck {
        let mut read = vec![false; arguments.unwrap_or(0)];
        let mut unquoted = vec![false; arguments.unwrap_or(0)];
        let error = self.scan(arguments, &mut read, &mut unquoted).err();
        FormatCheck {
            error,
            read,
            unquoted,
        }
    }

    /// The main loop of [`text_format`].
    ///
    /// [`text_format`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L5899
    fn scan(
        &self,
        arguments: Option<usize>,
        read: &mut [bool],
        unquoted: &mut [bool],
    ) -> Result<(), FormatError> {
        let mut scanner = Scanner {
            text: &self.text,
            bytes: self.text.as_bytes(),
            at: 0,
            start: 0,
        };
        // The next argument to read, counted from 1 after the format string.
        let mut next: u64 = 1;
        let mut read_argument = |scanner: &Scanner, argument: u64, as_is: bool| {
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L6082
            if arguments.is_none() {
                return Ok(());
            }
            let index = usize::try_from(argument - 1).ok();
            if as_is && let Some(unquoted) = index.and_then(|index| unquoted.get_mut(index)) {
                *unquoted = true;
            }
            match index.and_then(|index| read.get_mut(index)) {
                Some(read) => {
                    *read = true;
                    Ok(())
                }
                None => Err(scanner.error(FormatErrorKind::TooFewArguments(
                    u32::try_from(argument).unwrap_or(u32::MAX),
                ))),
            }
        };

        while let Some(&byte) = scanner.bytes.get(scanner.at) {
            if byte != b'%' {
                scanner.at += 1;
                continue;
            }
            scanner.start = scanner.at;
            scanner.advance()?;
            if scanner.current() == Some(b'%') {
                scanner.at += 1;
                continue;
            }

            let specifier = scanner.specifier()?;

            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L6024
            if !matches!(scanner.current(), Some(b's' | b'I' | b'L')) {
                let found = scanner
                    .text
                    .get(scanner.at..)
                    .and_then(|rest| rest.chars().next())
                    .unwrap_or_default();
                return Err(scanner.error(FormatErrorKind::UnrecognizedType(found)));
            }

            if let Some(width) = specifier.width {
                if let Width::At(argument) = width {
                    next = u64::from(argument);
                }
                read_argument(&scanner, next, false)?;
                next += 1;
            }
            if let Some(argument) = specifier.argument {
                next = u64::from(argument);
            }
            // `%s` inserts the value as it is, `%I` and `%L` quote it.
            read_argument(&scanner, next, scanner.current() == Some(b's'))?;
            next += 1;

            scanner.at += 1;
        }
        Ok(())
    }
}

impl Scanner<'_> {
    fn current(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// The error at the current byte, which ends the specifier with the character it starts.
    fn error(&self, kind: FormatErrorKind) -> FormatError {
        let mut end = (self.at + 1).min(self.bytes.len());
        while !self.text.is_char_boundary(end) {
            end += 1;
        }
        debug_assert!(self.start < end, "a specifier starts with its %");
        FormatError {
            kind,
            specifier: self.start..end,
        }
    }

    /// `ADVANCE_PARSE_POINTER`: the next byte, which must exist.
    ///
    /// <https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L5885>
    fn advance(&mut self) -> Result<(), FormatError> {
        self.at += 1;
        if self.at >= self.bytes.len() {
            self.at = self.bytes.len().saturating_sub(1);
            return Err(self.error(FormatErrorKind::Unterminated));
        }
        Ok(())
    }

    /// Port of [`text_format_parse_digits`]: the number at the current byte, if there is one.
    ///
    /// [`text_format_parse_digits`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L6176
    fn digits(&mut self) -> Result<Option<u32>, FormatError> {
        let mut value: Option<i32> = None;
        while let Some(digit @ b'0'..=b'9') = self.current() {
            let number = value
                .unwrap_or(0)
                .checked_mul(10)
                .and_then(|number| number.checked_add(i32::from(digit - b'0')));
            let Some(number) = number else {
                return Err(self.error(FormatErrorKind::NumberOutOfRange));
            };
            value = Some(number);
            self.advance()?;
        }
        Ok(value.map(|value| value.unsigned_abs()))
    }

    /// Port of [`text_format_parse_format`]: `[argpos][flags][width]` after the `%`, up to the
    /// type, which it doesn't read.
    ///
    /// [`text_format_parse_format`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L6225
    fn specifier(&mut self) -> Result<Specifier, FormatError> {
        let mut specifier = Specifier {
            argument: None,
            width: None,
        };

        if let Some(number) = self.digits()? {
            if self.current() != Some(b'$') {
                // Just a width.
                return Ok(specifier);
            }
            if number == 0 {
                return Err(self.error(FormatErrorKind::ArgumentZero));
            }
            specifier.argument = Some(number);
            self.advance()?;
        }

        while self.current() == Some(b'-') {
            self.advance()?;
        }

        if self.current() == Some(b'*') {
            self.advance()?;
            match self.digits()? {
                Some(number) => {
                    if self.current() != Some(b'$') {
                        return Err(self.error(FormatErrorKind::WidthPositionWithoutDollar));
                    }
                    if number == 0 {
                        return Err(self.error(FormatErrorKind::ArgumentZero));
                    }
                    specifier.width = Some(Width::At(number));
                    self.advance()?;
                }
                None => specifier.width = Some(Width::Next),
            }
        } else {
            self.digits()?;
        }

        Ok(specifier)
    }
}

#[cfg(test)]
mod tests {
    use super::{FormatErrorKind, FormatString};

    /// The error and the specifier it is on.
    fn error(format: &str, arguments: Option<usize>) -> Option<(FormatErrorKind, &str)> {
        let error = FormatString::new(format).check(arguments).error?;
        Some((error.kind, &format[error.specifier]))
    }

    fn read(format: &str, arguments: usize) -> Vec<bool> {
        let check = FormatString::new(format).check(Some(arguments));
        assert_eq!(check.error, None, "{format}");
        check.read
    }

    // The calls of Postgres' regression test of `format()` that fail.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/test/regress/sql/text.sql#L61-L80
    #[test]
    fn errors_of_the_regression_suite() {
        use FormatErrorKind::*;
        assert_eq!(
            error("Hello %s %s", Some(1)),
            Some((TooFewArguments(2), "%s"))
        );
        assert_eq!(error("Hello %s", Some(0)), Some((TooFewArguments(1), "%s")));
        assert_eq!(
            error("Hello %x", Some(1)),
            Some((UnrecognizedType('x'), "%x"))
        );
        assert_eq!(
            error("%1$s %4$s", Some(3)),
            Some((TooFewArguments(4), "%4$s"))
        );
        assert_eq!(
            error("%1$s %13$s", Some(12)),
            Some((TooFewArguments(13), "%13$s"))
        );
        assert_eq!(error("%0$s", Some(1)), Some((ArgumentZero, "%0$")));
        assert_eq!(error("%*0$s", Some(1)), Some((ArgumentZero, "%*0$")));
        assert_eq!(error("%1$", Some(1)), Some((Unterminated, "%1$")));
        assert_eq!(error("%1$1", Some(1)), Some((Unterminated, "%1$1")));
    }

    #[test]
    fn other_errors() {
        use FormatErrorKind::*;
        assert_eq!(error("%", Some(0)), Some((Unterminated, "%")));
        assert_eq!(error("100%", Some(0)), Some((Unterminated, "%")));
        assert_eq!(error("%*s", Some(1)), Some((TooFewArguments(2), "%*s")));
        assert_eq!(
            error("%*1s", Some(1)),
            Some((WidthPositionWithoutDollar, "%*1s"))
        );
        assert_eq!(
            error("%-2147483648s", Some(1)),
            Some((NumberOutOfRange, "%-2147483648"))
        );
        assert_eq!(
            error("%2147483648$s", Some(1)),
            Some((NumberOutOfRange, "%2147483648"))
        );
    }

    #[test]
    fn the_first_error_wins() {
        use FormatErrorKind::*;
        assert_eq!(error("%s %d", Some(0)), Some((TooFewArguments(1), "%s")));
        assert_eq!(error("%s %d", Some(1)), Some((UnrecognizedType('d'), "%d")));
        // The type is checked before the arguments are.
        assert_eq!(
            error("%3$d", Some(1)),
            Some((UnrecognizedType('d'), "%3$d"))
        );
        // Multibyte types.
        assert_eq!(error("%ä", Some(1)), Some((UnrecognizedType('ä'), "%ä")));
    }

    #[test]
    fn without_the_number_of_arguments_only_the_string_is_checked() {
        assert_eq!(error("%s %s %3$s %*s", None), None);
        assert_eq!(
            error("%s %d", None),
            Some((FormatErrorKind::UnrecognizedType('d'), "%d"))
        );
    }

    #[test]
    fn valid_strings() {
        for format in [
            "",
            "no specifiers",
            "100%%",
            "%%s",
            "%s %I %L",
            "%-10s|%10s",
            "%1$s %1$I",
            "%*2$s",
            "%-*s",
            "%2147483647s",
        ] {
            assert_eq!(error(format, Some(3)), None, "{format}");
        }
    }

    #[test]
    fn arguments_that_are_read() {
        assert_eq!(read("%s", 2), [true, false]);
        assert_eq!(read("%2$s", 2), [false, true]);
        // After a position, the next specifier reads the argument after it.
        assert_eq!(read("%2$s %s", 3), [false, true, true]);
        assert_eq!(read("%*s", 3), [true, true, false]);
        // The value of `%*3$s` is the argument after its width.
        assert_eq!(read("%*3$s", 4), [false, false, true, true]);
        assert_eq!(read("%1$*3$s %s", 3), [true, true, true]);
        assert_eq!(read("%10s %%", 1), [true]);
    }

    #[test]
    fn arguments_inserted_as_they_are() {
        let unquoted = |format: &str, arguments: usize| {
            FormatString::new(format).check(Some(arguments)).unquoted
        };
        assert_eq!(unquoted("%s %I %L", 3), [true, false, false]);
        // The width isn't inserted.
        assert_eq!(unquoted("%*s", 2), [false, true]);
        assert_eq!(unquoted("%2$I %1$s", 2), [true, false]);
    }
}
