//! Replacing the expansions of a host with placeholders that parse.

use pgls_lexer::SyntaxKind;
use pgls_text_size::{TextRange, TextSize};

use std::collections::HashMap;

use crate::{Ambiguity, Argument, Expansion, Preprocessed, SharedName, Value};

impl Preprocessed {
    /// The characters of Postgres' operators, `op_chars` of
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l
    const OPERATOR_CHARS: [char; 17] = [
        '~', '!', '@', '#', '^', '&', '|', '`', '?', '+', '-', '*', '/', '%', '<', '>', '=',
    ];

    /// The text that the analysis reads for `text`, with placeholders for `expansions`, which
    /// are in file order and don't overlap.
    ///
    /// We don't know the values, so an identifier with expansions, like `${SCHEMA}`,
    /// `${PREFIX}_events`, `"${SCHEMA}"` or `app_%s`, becomes the named parameter `$SCHEMA`,
    /// `$PREFIX_events`, `$SCHEMA` or `$app_s`, padded with `_` to the same length, so that the
    /// whole identifier is one token with room for the index of a parameter. Named parameters
    /// are analysed like psql variables: as values, like in `where id = %d`, or as identifiers
    /// that aren't typechecked, like in `from %s.%s`. A [`Value::Known`] outside of identifiers
    /// and strings, like Go's `%%` in `a %% b`, becomes its text, padded with spaces. Expansions
    /// in string literals and comments stay as written, and those outside comments are
    /// [`Preprocessed::unknown_values`]. One with a line break in a comment is filled in, so
    /// that the comment ends where the host's does.
    ///
    /// Cost: one lex of the text, and one pass over the tokens and the expansions.
    pub fn substitute(text: &str, expansions: &[Expansion]) -> Preprocessed {
        Self::substitute_reading(text, expansions, |_, _| false)
    }

    /// [`Preprocessed::substitute`], with the identifiers with expansions that directly follow a
    /// token for which `ambiguous_after` holds in [`Preprocessed::ambiguous`].
    pub(crate) fn substitute_reading(
        text: &str,
        expansions: &[Expansion],
        ambiguous_after: impl Fn(SyntaxKind, &str) -> bool,
    ) -> Preprocessed {
        // Lex the text with each unknown value as an identifier of the same length, and each
        // known one as its text, to find the tokens that the expansions are part of.
        let mut filled = String::with_capacity(text.len());
        let mut end = 0;
        let mut rest = expansions.iter().peekable();
        while let Some(expansion) = rest.next() {
            let range = std::ops::Range::<usize>::from(expansion.range);
            filled.push_str(&text[end..range.start]);
            end = range.end;
            let Value::Known(written) = expansion.value else {
                filled.extend(std::iter::repeat_n('x', range.len()));
                continue;
            };
            // The known values written next to each other, like the two `%%` of Go's `%%%%`,
            // with the length of their text.
            let mut run = vec![(range.len(), written)];
            while let Some(next) = rest.next_if(|next| {
                usize::from(next.range.start()) == end && matches!(next.value, Value::Known(_))
            }) {
                if let Value::Known(written) = next.value {
                    run.push((usize::from(next.range.len()), written));
                }
                end = usize::from(next.range.end());
            }
            debug_assert!(run.iter().all(|(len, written)| written.len() <= *len));
            // An operator character after them continues the operator that the host writes,
            // like the `%++` of `%%++` or the `%%%` of `%%%%%`, so all of their padding goes
            // before them. A directive right after them is a value, like the `%d` of `%%%d`.
            let operator_follows = rest
                .peek()
                .is_none_or(|next| usize::from(next.range.start()) != end)
                && text
                    .get(end..)
                    .is_some_and(|after| after.starts_with(Self::OPERATOR_CHARS));
            if operator_follows {
                let padding = run
                    .iter()
                    .map(|(len, written)| len.saturating_sub(written.len()))
                    .sum();
                filled.extend(std::iter::repeat_n(' ', padding));
                run.iter().for_each(|(_, written)| filled.push_str(written));
            } else {
                for (len, written) in run {
                    filled.push_str(written);
                    filled.extend(std::iter::repeat_n(' ', len.saturating_sub(written.len())));
                }
            }
        }
        filled.push_str(&text[end..]);
        let lexed = pgls_lexer::Lexer::file(&filled).lex();

        // The identifiers with expansions, extended to whole expansions, and where each
        // expansion is.
        let mut identifiers: Vec<TextRange> = Vec::new();
        let mut places = vec![Place::AsWritten; expansions.len()];
        let mut ambiguous = Vec::new();
        // The token before the current one, without trivia.
        let mut previous: Option<(SyntaxKind, TextRange)> = None;
        for (index, kind) in lexed.tokens().enumerate() {
            // A space holds no expansion, but the padding of known values next to each other,
            // like that of the first `%%` of `%%%%%^`, which the text holds as filled in.
            if (kind.is_trivia() && kind != SyntaxKind::SPACE) || kind == SyntaxKind::EOF {
                continue;
            }
            let token = lexed.range(index);
            let first =
                expansions.partition_point(|expansion| expansion.range.end() <= token.start());
            let in_token = expansions
                .get(first..)
                .unwrap_or_default()
                .iter()
                .take_while(|expansion| expansion.range.start() < token.end())
                .count();
            let in_token = first..first + in_token;
            if kind == SyntaxKind::SPACE {
                for place in places.get_mut(in_token).unwrap_or_default() {
                    *place = Place::Written;
                }
                continue;
            }
            let before = previous.replace((kind, token));
            if kind != SyntaxKind::IDENT {
                let in_string = matches!(
                    kind,
                    SyntaxKind::STRING
                        | SyntaxKind::ESC_STRING
                        | SyntaxKind::BYTE_STRING
                        | SyntaxKind::BIT_STRING
                        | SyntaxKind::DOLLAR_QUOTED_STRING
                );
                for (expansion, place) in expansions
                    .get(in_token.clone())
                    .unwrap_or_default()
                    .iter()
                    .zip(places.get_mut(in_token).unwrap_or_default())
                {
                    *place = match expansion.value {
                        Value::Known(_) if !in_string => Place::Written,
                        _ => Place::Value,
                    };
                }
                continue;
            }
            let in_token = expansions.get(in_token).unwrap_or_default();
            let Some(range) = in_token
                .iter()
                .fold(None, |range: Option<TextRange>, expansion| {
                    Some(range.unwrap_or(token).cover(expansion.range))
                })
            else {
                continue;
            };
            // An identifier with only known values, like the `}}` of the quoted name `"}}"`, is
            // a name that the host writes, and stays as written: as a parameter, it would be a
            // value after `select a`, not an alias.
            if !in_token
                .iter()
                .any(|expansion| matches!(expansion.value, Value::Unknown { .. }))
            {
                continue;
            }
            if let Some((before_kind, before)) = before
                && ambiguous_after(before_kind, &filled[before])
            {
                ambiguous.push(Ambiguity {
                    placeholder: range,
                    after: before,
                });
            }
            match identifiers.last_mut() {
                Some(last) if last.end() > range.start() => *last = last.cover(range),
                _ => identifiers.push(range),
            }
        }

        let mut substitution = Substitution {
            text,
            filled: &filled,
            substituted: String::with_capacity(text.len()),
            placeholders: Vec::new(),
            unknown_values: Vec::new(),
            ambiguous,
            shared_names: Vec::new(),
            last_with_text: HashMap::new(),
            end: TextSize::from(0),
        };
        let mut next = 0;
        for identifier in identifiers {
            // Expansions outside of identifiers.
            while let Some((expansion, place)) = expansions
                .get(next)
                .zip(places.get(next))
                .filter(|(expansion, _)| expansion.range.start() < identifier.start())
            {
                substitution.outside(expansion.range, *place);
                next += 1;
            }
            let mut parameter = Parameter::default();
            let mut written = identifier.start();
            while let Some(expansion) = expansions
                .get(next)
                .filter(|expansion| expansion.range.start() < identifier.end())
            {
                parameter.push_text(&text[TextRange::new(written, expansion.range.start())]);
                parameter.push_value(expansion.value);
                written = expansion.range.end();
                next += 1;
            }
            parameter.push_text(&text[TextRange::new(written, identifier.end())]);
            substitution.identifier(identifier, parameter);
        }
        for (expansion, place) in expansions
            .get(next..)
            .unwrap_or_default()
            .iter()
            .zip(places.get(next..).unwrap_or_default())
        {
            substitution.outside(expansion.range, *place);
        }
        substitution.finish()
    }
}

/// Where an expansion is, which decides what the text holds there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// In a comment: the text holds it as written.
    AsWritten,
    /// In a value, like a string literal: the text holds it as written, and it is an unknown
    /// value.
    Value,
    /// A known value outside of strings: the text holds what the host writes.
    Written,
}

/// The text of a [`Preprocessed`] while it is written.
struct Substitution<'a> {
    text: &'a str,
    /// The text with each expansion filled in, see [`Preprocessed::substitute`].
    filled: &'a str,
    substituted: String,
    placeholders: Vec<TextRange>,
    unknown_values: Vec<TextRange>,
    ambiguous: Vec<Ambiguity>,
    shared_names: Vec<SharedName>,
    /// The last identifier placeholder with each text, and what it is to the host, see
    /// [`Parameter::key`].
    last_with_text: HashMap<String, (String, TextRange)>,
    /// Where the text is written up to.
    end: TextSize,
}

impl Substitution<'_> {
    /// Copies the text as written up to `offset`.
    fn copy_to(&mut self, offset: TextSize) {
        self.substituted
            .push_str(&self.text[TextRange::new(self.end, offset)]);
        self.end = offset;
    }

    /// An expansion outside of identifiers.
    fn outside(&mut self, range: TextRange, place: Place) {
        match place {
            // A line break ends a line comment, but the host replaces it with the value, like
            // that of Rust's `{\n}`: the comment goes on as filled in.
            Place::AsWritten if self.text[range].contains(['\n', '\r']) => {
                self.copy_to(range.start());
                self.substituted.push_str(&self.filled[range]);
                self.end = range.end();
            }
            Place::AsWritten => {}
            Place::Value => self.unknown_values.push(range),
            Place::Written => {
                self.copy_to(range.start());
                self.substituted.push_str(&self.filled[range]);
                self.end = range.end();
            }
        }
        self.placeholders.push(range);
    }

    /// An identifier with expansions, which becomes the named parameter `parameter`. If it has
    /// the text of the last such placeholder but another key, it is one of the
    /// [`Preprocessed::shared_names`].
    fn identifier(&mut self, identifier: TextRange, parameter: Parameter) {
        self.copy_to(identifier.start());
        let text = parameter.padded(usize::from(identifier.len()));
        self.substituted.push_str(&text);
        self.end = identifier.end();
        self.placeholders.push(identifier);
        if let Some((key, earlier)) = self.last_with_text.get(&text)
            && *key != parameter.key
        {
            self.shared_names.push(SharedName {
                placeholder: identifier,
                earlier: *earlier,
            });
        }
        self.last_with_text
            .insert(text, (parameter.key, identifier));
    }

    fn finish(mut self) -> Preprocessed {
        self.copy_to(TextSize::of(self.text));
        debug_assert_eq!(self.substituted.len(), self.text.len());
        Preprocessed {
            text: self.substituted,
            placeholders: self.placeholders,
            unknown_values: self.unknown_values,
            ambiguous: self.ambiguous,
            shared_names: self.shared_names,
        }
    }
}

/// The named parameter that replaces an identifier with expansions.
#[derive(Default)]
struct Parameter {
    name: String,
    /// What the identifier is to the host: its text, with the argument of each expansion. Two
    /// identifiers with the same key have the same value.
    key: String,
}

impl Parameter {
    /// Adds text of the identifier as written.
    fn push_text(&mut self, text: &str) {
        self.push_name(text);
        self.key.push_str(text);
    }

    /// Adds an expansion of the identifier.
    fn push_value(&mut self, value: Value) {
        self.push_name(value.name());
        match value {
            // Control characters, which an identifier can't hold, set the arguments apart.
            Value::Unknown {
                argument: Argument::Index(index),
                ..
            } => self.key.push_str(&format!("\u{0}{index}\u{0}")),
            Value::Unknown {
                argument: Argument::Named(name),
                ..
            } => self.key.push_str(&format!("\u{1}{name}\u{1}")),
            Value::Known(text) => self.key.push_str(text),
        }
    }

    /// Adds the characters of `text` that a named parameter can hold.
    fn push_name(&mut self, text: &str) {
        self.name.extend(
            text.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_'),
        );
    }

    /// The parameter, `$name`, cut or padded with `_` to `len` bytes.
    fn padded(&self, len: usize) -> String {
        let mut name = self.name.clone();
        if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            name.insert(0, 'e');
        }
        let mut parameter = format!("${name}");
        parameter.truncate(len);
        parameter.extend(std::iter::repeat_n('_', len - parameter.len()));
        parameter
    }
}
