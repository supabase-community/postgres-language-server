//! Semantic tokens for a single statement: what the names in it refer to, as in
//! `public.users` (a schema and a table), `make_point` (a function), or `'happy'` (a member of
//! an enum).
//!
//! Tokens only come from the names that the catalog resolver resolves to exactly one object, so
//! they follow Postgres' name resolution rather than guessing from the name alone. Names that
//! match no object or several, and constructs the resolver doesn't model, get no token and keep
//! the highlighting of the editor's grammar.

use pgls_catalog::{Catalog, Schema};
use pgls_line_index::{LineBreak, Lines};
use pgls_query::protobuf::{KeywordKind, ScanToken, Token};
use pgls_query::{Identifier, NodeEnum};
use pgls_resolve::{
    ColumnSource, FunctionContext, PlpgsqlNames, Reference, ResolveParams, resolve,
};
use pgls_text_size::{TextRange, TextSize};

pub struct SemanticTokensParams<'a> {
    pub stmt: &'a NodeEnum,
    /// The statement text. The AST's locations point into it.
    pub sql: &'a str,
    pub catalog: &'a Catalog,
    /// The explicit search path of the session.
    pub search_path: &'a [String],
    /// Set when the statement is the body of a SQL function.
    pub function: Option<&'a FunctionContext>,
}

/// What a token refers to. The names follow the standard token types of the language server
/// protocol, which editor themes color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticTokenKind {
    /// A schema.
    Namespace,
    /// A table, view, or other relation, or a common table expression.
    Class,
    /// A column, or a field of a record.
    Property,
    Function,
    Type,
    /// A parameter of the function whose body the statement is in.
    Parameter,
    /// A string literal that is coerced to an enum type.
    EnumMember,
    /// The alias of a FROM item, like `u` in `from users u` and in `u.name`, `old` and `new` in
    /// RETURNING, a role, or a variable of a PL/pgSQL function.
    Variable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticToken {
    /// The range in the statement.
    pub range: TextRange,
    pub kind: SemanticTokenKind,
    /// Whether the object is built into Postgres: it is in `pg_catalog` or `information_schema`.
    pub default_library: bool,
}

/// The semantic tokens of a statement, ordered by their start. Tokens don't overlap, and each is
/// on a single line.
pub fn semantic_tokens(params: SemanticTokensParams<'_>) -> Vec<SemanticToken> {
    let references = resolve(ResolveParams {
        stmt: params.stmt,
        catalog: params.catalog,
        search_path: params.search_path,
        function: params.function,
        transition_tables: None,
        sql: Some(params.sql),
        collect_references: true,
        collect_lookups: false,
    })
    .references;
    semantic_tokens_of_references(&references, params.sql)
}

/// The semantic tokens of the statement `sql` from its `references`, which
/// [`pgls_resolve::resolve`] collected. Ordered by their start. Tokens don't overlap,
/// and each is on a single line.
pub fn semantic_tokens_of_references(references: &[Reference], sql: &str) -> Vec<SemanticToken> {
    let Some(scanned) = scan(sql) else {
        return Vec::new();
    };

    let labels = labelled_names(references);
    let mut tokens = Vec::new();
    for reference in references {
        if let Reference::EnumLiteral {
            span, type_info, ..
        } = reference
        {
            if let Some(span) = span {
                tokens.push(SemanticToken {
                    range: *span,
                    kind: SemanticTokenKind::EnumMember,
                    default_library: Schema::is_builtin(&type_info.schema),
                });
            }
            continue;
        }
        let Some((mut parts, next)) = name_parts(&scanned, reference.location()) else {
            continue;
        };
        // Only the names of the reference, like `r` but not the field `f` of `r.f`, which has a
        // reference of its own.
        if let Some(span) = reference.span() {
            parts.retain(|part| span.contains_range(*part));
        }
        let mut push = |range: Option<&TextRange>, kind, schema: Option<&str>| {
            if let Some(range) = range {
                tokens.push(SemanticToken {
                    range: *range,
                    kind,
                    default_library: schema.is_some_and(Schema::is_builtin),
                });
            }
        };
        // The schema qualifier of a name, like `public` in `public.users`.
        let qualifier = |parts: &[TextRange]| parts.iter().rev().nth(1).copied();
        match reference {
            Reference::Relation { relation, .. } => {
                let schema = Some(relation.schema.as_str());
                push(
                    qualifier(&parts).as_ref(),
                    SemanticTokenKind::Namespace,
                    schema,
                );
                push(parts.last(), SemanticTokenKind::Class, schema);
            }
            Reference::Function { function, .. } => {
                let schema = Some(function.schema.as_str());
                push(
                    qualifier(&parts).as_ref(),
                    SemanticTokenKind::Namespace,
                    schema,
                );
                push(parts.last(), SemanticTokenKind::Function, schema);
            }
            Reference::Type { type_info, .. } => {
                let schema = Some(type_info.schema.as_str());
                push(
                    qualifier(&parts).as_ref(),
                    SemanticTokenKind::Namespace,
                    schema,
                );
                push(parts.last(), SemanticTokenKind::Type, schema);
                // The other words of multi-word types like `double precision`, without
                // modifiers like `(3)` in `timestamp(3) with time zone`.
                let end = reference
                    .span()
                    .map_or(TextSize::default(), |span| span.end());
                for token in scanned
                    .get(next..)
                    .unwrap_or_default()
                    .iter()
                    .take_while(|token| token.range().is_some_and(|range| range.end() <= end))
                {
                    if token.keyword_kind() != KeywordKind::NoKeyword {
                        push(token.range().as_ref(), SemanticTokenKind::Type, schema);
                    }
                }
            }
            Reference::Column { source, .. } => {
                let relation = match source {
                    ColumnSource::Relation { schema, name } => Some((schema.as_str(), name)),
                    ColumnSource::Cte { .. } | ColumnSource::Subquery { .. } => None,
                };
                let schema = relation.map(|(schema, _)| schema);
                match parts.as_slice() {
                    // `schema.table.column`
                    [schema_part, table, _] => {
                        push(Some(schema_part), SemanticTokenKind::Namespace, schema);
                        push(Some(table), SemanticTokenKind::Class, schema);
                    }
                    // `table.column` or `cte.column`, and otherwise `alias.column`: the qualifier
                    // is the name of the FROM item the column comes from.
                    [qualifier, _] => {
                        let qualifier_name = Identifier::new(&sql[*qualifier]).name();
                        let is_own_name = match source {
                            ColumnSource::Relation { name, .. } | ColumnSource::Cte { name } => {
                                qualifier_name == *name
                            }
                            ColumnSource::Subquery { .. } => false,
                        };
                        if is_own_name {
                            push(Some(qualifier), SemanticTokenKind::Class, schema);
                        } else {
                            push(Some(qualifier), SemanticTokenKind::Variable, None);
                        }
                    }
                    _ => {}
                }
                push(parts.last(), SemanticTokenKind::Property, schema);
            }
            Reference::Parameter { location, .. } => {
                // `function_name.parameter`, unless the label has a reference of its own.
                if parts.len() == 2 && !labels.contains(location) {
                    push(parts.first(), SemanticTokenKind::Function, None);
                }
                push(parts.last(), SemanticTokenKind::Parameter, None);
            }
            Reference::Variable { location, .. } => {
                // `label.variable`, unless the label has a reference of its own.
                if parts.len() == 2 && !labels.contains(location) {
                    push(parts.first(), SemanticTokenKind::Namespace, None);
                }
                push(parts.last(), SemanticTokenKind::Variable, None);
            }
            Reference::Field { .. } => push(parts.last(), SemanticTokenKind::Property, None),
            // The label of `label.variable`, the first of its names.
            Reference::Label { .. } => push(parts.first(), SemanticTokenKind::Namespace, None),
            Reference::Cte { .. } => push(parts.last(), SemanticTokenKind::Class, None),
            Reference::Alias { .. } => push(parts.last(), SemanticTokenKind::Variable, None),
            Reference::Schema { name, .. } => {
                push(parts.last(), SemanticTokenKind::Namespace, Some(name))
            }
            Reference::Role { .. } => push(parts.last(), SemanticTokenKind::Variable, None),
            // An operator is not a name.
            Reference::EnumLiteral { .. } | Reference::Operator { .. } => {}
            // A `*` is not a name, and its qualifier is a table or alias that has a reference of
            // its own where it is defined.
            Reference::Star { .. } => {}
        }
    }

    tokens.sort_by_key(|token| (token.range.start(), token.range.end()));
    let mut end = TextSize::default();
    tokens.retain(|token| {
        let keep = !token.range.is_empty() && token.range.start() >= end;
        if keep {
            end = token.range.end();
        }
        keep
    });
    tokens
        .into_iter()
        .flat_map(|token| split_lines(sql, token))
        .collect()
}

/// The semantic tokens of the names that the PL/pgSQL function `names` declares, in the
/// statement that creates it, see [`PlpgsqlNames::declarations`]: its parameters in the
/// signature, the variables of its blocks and of its `FOR` loops, and the labels of its blocks and
/// loops, like the label of `label.variable`. Ordered by their start.
///
/// Cost: O(parameters + variables + labels).
pub fn semantic_tokens_of_declarations(names: &PlpgsqlNames) -> Vec<SemanticToken> {
    let mut tokens: Vec<SemanticToken> = names
        .declarations()
        .filter_map(|reference| {
            let kind = match reference {
                Reference::Label { .. } => SemanticTokenKind::Namespace,
                Reference::Parameter { .. } => SemanticTokenKind::Parameter,
                _ => SemanticTokenKind::Variable,
            };
            Some(SemanticToken {
                range: reference.span()?,
                kind,
                default_library: false,
            })
        })
        .collect();
    tokens.sort_by_key(|token| token.range.start());
    tokens
}

/// The semantic tokens of the names that the statements of the PL/pgSQL function `names` name
/// without an expression for them, in the statement `sql` that creates it, see
/// [`PlpgsqlNames::targets`]: `x` of `x := ...`, `blk` and `x` of `INTO blk.x`, `r` and `f` of
/// `r.f := ...`, and `blk` of `EXIT blk`. The scan of the statement sees the body as one string
/// constant, so the parts of a name are read from its text. Ordered by their start.
///
/// Cost: O(length of the names).
pub fn semantic_tokens_of_targets(names: &PlpgsqlNames, sql: &str) -> Vec<SemanticToken> {
    let labels = labelled_names(names.targets());
    let mut tokens = Vec::new();
    for reference in names.targets() {
        let Some(span) = reference.span() else {
            continue;
        };
        let Some(text) = sql.get(std::ops::Range::<usize>::from(span)) else {
            continue;
        };
        // The parts of the name, split at the dots outside of quoted identifiers.
        let mut parts = Vec::new();
        let (mut start, mut quoted) = (0, false);
        for (offset, byte) in text.bytes().enumerate() {
            match byte {
                b'"' => quoted = !quoted,
                b'.' if !quoted => {
                    parts.push(start..offset);
                    start = offset + 1;
                }
                _ => {}
            }
        }
        parts.push(start..text.len());
        // Without the whitespace around a part.
        let range = |part: &std::ops::Range<usize>| {
            let part_text = text.get(part.clone())?;
            let trimmed = part_text.trim_start();
            let start = part.start + part_text.len() - trimmed.len();
            Some(TextRange::at(
                span.start() + TextSize::try_from(start).ok()?,
                TextSize::of(trimmed.trim_end()),
            ))
        };
        // `label.variable` and `function_name.parameter`, as in an expression.
        let (qualifier, kind) = match reference {
            Reference::Parameter { .. } => {
                (SemanticTokenKind::Function, SemanticTokenKind::Parameter)
            }
            Reference::Label { .. } => (SemanticTokenKind::Namespace, SemanticTokenKind::Namespace),
            Reference::Field { .. } => (SemanticTokenKind::Namespace, SemanticTokenKind::Property),
            _ => (SemanticTokenKind::Namespace, SemanticTokenKind::Variable),
        };
        let mut push = |part: Option<&std::ops::Range<usize>>, kind| {
            if let Some(range) = part.and_then(range) {
                tokens.push(SemanticToken {
                    range,
                    kind,
                    default_library: false,
                });
            }
        };
        // A label with a reference of its own has its token from it.
        if parts.len() == 2 && !labels.contains(&reference.location()) {
            push(parts.first(), qualifier);
        }
        push(parts.last(), kind);
    }
    tokens
}

/// The locations of the qualified names among `references` whose label has a reference of its
/// own, [`Reference::Label`], at the location of the name: its token, rather than the qualifier
/// of the variable's, is the label's, so that the two don't overlap.
fn labelled_names(references: &[Reference]) -> Vec<i32> {
    references
        .iter()
        .filter(|reference| matches!(reference, Reference::Label { .. }))
        .map(Reference::location)
        .collect()
}

/// Splits a token that spans several lines, like a string constant continued on the next line
/// (`'a'` newline `'b'`), into one token per line, since clients only support tokens on a single
/// line by default. A lone `\r` ends a line too, as in the LSP. Each part leaves out the
/// whitespace at the start and end of its line.
fn split_lines(sql: &str, token: SemanticToken) -> Vec<SemanticToken> {
    let Some(text) = sql.get(std::ops::Range::<usize>::from(token.range)) else {
        return vec![token];
    };
    if !LineBreak::is_in(text) {
        return vec![token];
    }
    let mut parts = Vec::new();
    for (line_start, line) in Lines::new(text) {
        let trimmed = line.trim_start();
        let start =
            token.range.start() + line_start + TextSize::of(&line[..line.len() - trimmed.len()]);
        let trimmed = trimmed.trim_end();
        if !trimmed.is_empty() {
            parts.push(SemanticToken {
                range: TextRange::at(start, TextSize::of(trimmed)),
                ..token.clone()
            });
        }
    }
    parts
}

/// The tokens of the statement, without comments.
fn scan(sql: &str) -> Option<Vec<ScanToken>> {
    let scan = pgls_query::scan(sql).ok()?;
    Some(
        scan.tokens
            .into_iter()
            .filter(|token| !matches!(token.token(), Token::SqlComment | Token::CComment))
            .collect(),
    )
}

/// The ranges of the identifiers of the (possibly qualified) name that starts at `location`, like
/// `public . "My Table"`, without the dots, whitespace, and comments between them. Also returns
/// the index of the token after the name.
fn name_parts(tokens: &[ScanToken], location: i32) -> Option<(Vec<TextRange>, usize)> {
    let mut index = tokens.partition_point(|token| token.start < location);
    let first = tokens.get(index).filter(|token| token.start == location)?;
    let mut parts = vec![first.range()?];
    index += 1;
    // `$1` is never qualified.
    if first.token() == Token::Param {
        return Some((parts, index));
    }
    if !is_name(first) {
        return None;
    }
    while let Some([dot, name, ..]) = tokens.get(index..)
        && dot.token() == Token::Ascii46
        && is_name(name)
    {
        parts.push(name.range()?);
        index += 2;
    }
    Some((parts, index))
}

/// Whether the token can be (a part of) a name: an identifier or a keyword.
fn is_name(token: &ScanToken) -> bool {
    matches!(token.token(), Token::Ident | Token::Uident)
        || token.keyword_kind() != KeywordKind::NoKeyword
}

#[cfg(test)]
mod tests {
    use pgls_text_size::{TextRange, TextSize};

    use super::{SemanticToken, SemanticTokenKind, name_parts, scan, split_lines};

    /// The parts of the name at the start of `sql`.
    fn parts(sql: &str) -> Vec<&str> {
        name_parts(&scan(sql).unwrap(), 0)
            .map(|(parts, _)| parts.into_iter().map(|range| &sql[range]).collect())
            .unwrap_or_default()
    }

    #[test]
    fn splits_qualified_names() {
        assert_eq!(parts("users"), ["users"]);
        assert_eq!(parts("public.users"), ["public", "users"]);
        assert_eq!(parts("public . users"), ["public", "users"]);
        assert_eq!(
            parts("public /* c */ . -- c\n users x"),
            ["public", "users"]
        );
        assert_eq!(
            parts(r#""My.Schema"."a ""b"" c".id"#),
            [r#""My.Schema""#, r#""a ""b"" c""#, "id"]
        );
        assert_eq!(parts("größe.ölstand + 1"), ["größe", "ölstand"]);
        assert_eq!(parts("current.name"), ["current", "name"]);
        assert_eq!(parts("$1"), ["$1"]);
        assert_eq!(parts("f(x).y"), ["f"]);
        assert!(parts("(u).name").is_empty());
    }

    /// The text of each part of a token that covers all of `sql`.
    fn lines(sql: &str) -> Vec<&str> {
        let token = SemanticToken {
            range: TextRange::up_to(TextSize::of(sql)),
            kind: SemanticTokenKind::EnumMember,
            default_library: false,
        };
        split_lines(sql, token)
            .into_iter()
            .map(|part| &sql[part.range])
            .collect()
    }

    #[test]
    fn splits_tokens_into_lines() {
        assert_eq!(lines("'happy'"), ["'happy'"]);
        assert_eq!(lines("'hap'\n'py'"), ["'hap'", "'py'"]);
        assert_eq!(lines("'hap'  \r\n\n   'py'"), ["'hap'", "'py'"]);
        assert_eq!(lines("e'ä'\n\t'ö'"), ["e'ä'", "'ö'"]);
        assert_eq!(lines("$$a\n  b$$"), ["$$a", "b$$"]);
        assert_eq!(lines("'hap'\r'p'\r\n'y'"), ["'hap'", "'p'", "'y'"]);
    }
}
