//! Variants of a statement that put a name or a placeholder in each of its grammar positions, for
//! the sweep over the regression statements and the seeds of the fuzz targets.
//!
//! Our code mirrors pieces of Postgres' grammar by hand: the splitter's statement keywords, the
//! printer's quoting, the readers of templates and named parameters. A bug there sits in a rare
//! position, which byte-level fuzzing reaches rarely. The regression statements cover the
//! grammar; the variants put the rare tokens into each of its positions, and give each name
//! another number of parts.

use pgls_lexer::{KeywordCategory, SyntaxKind};
use pgls_statement_splitter::SplitResult;
use pgls_templating::Template;

/// The names put in place of each name of a statement, next to the statement and block keywords
/// of the splitter: names that need quotes, and names around the 63-byte limit of an identifier,
/// one with a two-byte character across the limit, which the parser cuts before it.
const NAMES: &[&str] = &[
    "\")\"",
    "\"MixedCase\"",
    "\"a\"\"b\"",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaé",
];

/// The qualifiers put in front of each name, a name with its qualifiers being a qualified name
/// like `s.t`: a name of `n` parts gets `n + 1` and `n + 2`, and one of several parts also loses
/// its qualifiers. Only the forms the parser reads in the name's position are kept, e.g. at most
/// three parts for a table, four for a column.
const QUALIFIERS: &[&str] = &["s.", "c.s."];

/// The placeholders put at each token boundary of a statement, and the template that reads them:
/// Go's and Rust's directives and escapes, and named and positional parameters.
const PLACEHOLDERS: &[(&str, Template)] = &[
    ("%s", Template::GoPrintf),
    ("%%", Template::GoPrintf),
    ("{}", Template::RustFmt),
    ("{{", Template::RustFmt),
    ("@p", Template::None),
    (":p", Template::None),
    ("$1", Template::None),
];

/// A statement with a name or a placeholder put in one of its positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub sql: String,
    /// The template whose placeholder was put in, [`Template::None`] for a parameter, or `None`
    /// if a name was.
    pub placeholder: Option<Template>,
}

impl Variant {
    /// The most candidates of one statement that are parsed, and so the most variants. A
    /// statement with more has every n-th of its name positions and token boundaries varied,
    /// spread evenly over it.
    pub const CANDIDATES_MAX: usize = 10_000;

    /// The variants of the statement `sql` that Postgres' parser reads: with each name, or
    /// unreserved keyword that may be one, replaced by each statement and block keyword of the
    /// splitter and each of [`NAMES`], with each qualified name, or name that may be one, given
    /// each of [`QUALIFIERS`] and stripped of its own, and with each of [`PLACEHOLDERS`] at the
    /// start and the end of each token. A variant with a placeholder is kept if it parses once rendered with its
    /// template's sample values, or, for a parameter, with its named parameters converted.
    ///
    /// At most [`Variant::CANDIDATES_MAX`]. Cost: a parse of `sql` per candidate, about 20 per
    /// token.
    pub fn of(sql: &str) -> Vec<Variant> {
        let keywords: Vec<String> = SplitResult::statement_keywords()
            .map(|kind| kind.description().trim_matches('"').to_ascii_lowercase())
            .collect();
        let lexed = pgls_lexer::lex(sql);
        let mut names = Vec::new();
        let mut boundaries = Vec::new();
        // The qualified names: the range of each and the start of its last part.
        let mut qualified: Vec<(std::ops::Range<usize>, usize)> = Vec::new();
        let mut previous = None;
        for (index, kind) in lexed.tokens().enumerate() {
            if kind == SyntaxKind::EOF || kind.is_trivia() || kind == SyntaxKind::LINE_ENDING {
                continue;
            }
            let range = std::ops::Range::<usize>::from(lexed.range(index));
            // An unreserved keyword may be a name, e.g. the column in `select name from t`.
            if kind == SyntaxKind::IDENT
                || kind.keyword_category() == Some(KeywordCategory::Unreserved)
            {
                names.push(range.clone());
            }
            // A qualified name starts with a name, or a keyword that may be one, e.g. `int4` or
            // `left`, and goes on with any keyword after a dot, e.g. `s.select`.
            let part = kind == SyntaxKind::IDENT || kind.keyword_category().is_some();
            match (qualified.last_mut(), previous) {
                (Some((name, last)), Some(SyntaxKind::DOT)) if part && name.end + 1 == range.start => {
                    name.end = range.end;
                    *last = range.start;
                }
                _ if part
                    && kind.keyword_category() != Some(KeywordCategory::Reserved)
                    && previous != Some(SyntaxKind::DOT) =>
                {
                    qualified.push((range.clone(), range.start));
                }
                _ => {}
            }
            previous = Some(kind);
            boundaries.extend([range.start, range.end]);
        }
        boundaries.dedup();

        // `sql` with `text` in place of `range`; the lexer's ranges are on char boundaries.
        let splice = |range: std::ops::Range<usize>, text: &str| {
            Some(format!(
                "{}{text}{}",
                sql.get(..range.start)?,
                sql.get(range.end..)?
            ))
        };
        let replacements = keywords
            .iter()
            .map(String::as_str)
            .chain(NAMES.iter().copied());
        let candidates = names.len() * replacements.clone().count()
            + qualified.len() * (QUALIFIERS.len() + 1)
            + boundaries.len() * PLACEHOLDERS.len();
        let step = candidates.div_ceil(Self::CANDIDATES_MAX).max(1);
        if step > 1 {
            eprintln!(
                "variants: varied one in {step} positions of a statement of {} bytes with \
                 {candidates} candidates",
                sql.len()
            );
        }
        let named = names.iter().step_by(step).flat_map(|range| {
            replacements.clone().filter_map(move |name| {
                Some(Variant {
                    sql: splice(range.clone(), name)?,
                    placeholder: None,
                })
            })
        });
        let requalified = qualified.iter().step_by(step).filter_map(|(range, last)| {
            let name = sql.get(range.clone())?;
            let unqualified = (*last > range.start).then(|| sql.get(*last..range.end)).flatten();
            let forms = QUALIFIERS
                .iter()
                .map(move |qualifier| format!("{qualifier}{name}"))
                .chain(unqualified.map(str::to_owned));
            Some(forms.filter_map(move |form| {
                Some(Variant {
                    sql: splice(range.clone(), &form)?,
                    placeholder: None,
                })
            }))
        });
        let requalified = requalified.flatten();
        let placed = boundaries.iter().step_by(step).flat_map(|&at| {
            PLACEHOLDERS
                .iter()
                .filter_map(move |&(placeholder, template)| {
                    Some(Variant {
                        sql: splice(at..at, placeholder)?,
                        placeholder: Some(template),
                    })
                })
        });
        // `step_by` rounds the positions up, which may go over the limit by a position.
        named
            .chain(requalified)
            .chain(placed)
            .take(Self::CANDIDATES_MAX)
            .filter(Variant::parses)
            .collect()
    }

    /// Whether Postgres' parser reads the variant, see [`Variant::of`].
    fn parses(&self) -> bool {
        match self.placeholder {
            None => pgls_query::parse(&self.sql).is_ok(),
            Some(Template::None) => {
                pgls_query::parse(&self.sql).is_ok()
                    || pgls_query::parse(&pgls_lexer::convert_to_positional_params(&self.sql))
                        .is_ok()
            }
            Some(template) => pgls_query::parse(&template.render(&self.sql)).is_ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Variant;

    #[test]
    fn qualifies_each_name_and_strips_the_qualifiers() {
        let variants: Vec<String> = Variant::of("comment on constraint k on s.t is null")
            .into_iter()
            .map(|variant| variant.sql)
            .collect();
        for qualified in [
            "comment on constraint k on t is null",
            "comment on constraint k on c.s.t is null",
        ] {
            assert!(variants.iter().any(|sql| sql == qualified), "{qualified}");
        }
        // A constraint's name has one part, and a table at most three.
        for unparsed in [
            "comment on constraint s.k on s.t is null",
            "comment on constraint k on c.s.s.t is null",
        ] {
            assert!(!variants.iter().any(|sql| sql == unparsed), "{unparsed}");
        }
    }
}
