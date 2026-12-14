use std::collections::{HashMap, HashSet};

use pgls_text_size::TextRange;

use crate::{Lexed, Lexer, SyntaxKind};

// Keywords that, when preceding a named parameter, indicate that the parameter should be treated
// as an identifier rather than a positional parameter. `ON` does too, unless it introduces a
// condition, see [`on_introduces_condition`].
const IDENTIFIER_CONTEXT: [SyntaxKind; 27] = [
    // An alias or a type, like `select 1 as :alias` or `cast(x as :type)`.
    SyntaxKind::AS_KW,
    SyntaxKind::TO_KW,
    SyntaxKind::FROM_KW,
    SyntaxKind::INTO_KW,
    SyntaxKind::JOIN_KW,
    SyntaxKind::UPDATE_KW,
    SyntaxKind::TRUNCATE_KW,
    SyntaxKind::REFERENCES_KW,
    SyntaxKind::EXISTS_KW,
    SyntaxKind::VIEW_KW,
    SyntaxKind::SEQUENCE_KW,
    SyntaxKind::EXTENSION_KW,
    SyntaxKind::FUNCTION_KW,
    SyntaxKind::TRIGGER_KW,
    SyntaxKind::SCHEMA_KW,
    SyntaxKind::TABLE_KW,
    SyntaxKind::INDEX_KW,
    SyntaxKind::CONSTRAINT_KW,
    SyntaxKind::OWNER_KW,
    SyntaxKind::ROLE_KW,
    SyntaxKind::USER_KW,
    SyntaxKind::DATABASE_KW,
    SyntaxKind::TYPE_KW,
    SyntaxKind::CAST_KW,
    SyntaxKind::ALTER_KW,
    SyntaxKind::DROP_KW,
    // for schema.table style identifiers
    SyntaxKind::DOT,
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedParameterConversion {
    pub sql: String,
    pub has_identifier_parameters: bool,
    /// Placeholder identifier to the source text it replaced, for instance
    /// `raw_data` to `:raw_data`.
    pub identifier_replacements: HashMap<String, String>,
    /// Positional index to the source text it replaced, for instance `1` to `:id`.
    pub value_replacements: HashMap<usize, String>,
    /// Placeholder string constant to the source text it replaced, for instance `':fname'` to
    /// `:'fname'`. Its value is only known when psql runs the statement.
    pub string_replacements: HashMap<String, String>,
    /// Where the psql variables are, like `:name` or `:'name'`, in text order. Without psql,
    /// Postgres receives them as written.
    pub psql_variables: Vec<TextRange>,
    /// False when a placeholder collides with a real identifier of the same statement, in which
    /// case the substitution cannot be undone and the caller must not rewrite the statement.
    pub restorable: bool,
}

impl NamedParameterConversion {
    /// Whether the parameter `$number` of the converted text replaces a named parameter, like
    /// `:id`, and isn't written as such.
    pub fn replaces_value(&self, number: i32) -> bool {
        usize::try_from(number).is_ok_and(|index| self.value_replacements.contains_key(&index))
    }

    /// The source text of the string placeholder that the string constant `text` of the kind
    /// `kind` is. A printer may write the placeholder `':name'` dollar-quoted, like `$$:name$$`
    /// as the body of a DO statement.
    pub fn string_replacement(&self, kind: SyntaxKind, text: &str) -> Option<&String> {
        match kind {
            SyntaxKind::STRING => self.string_replacements.get(text),
            SyntaxKind::DOLLAR_QUOTED_STRING => {
                // The tag is `$$` or `$tag$`, at both ends.
                let tag_len = text.get(1..)?.find('$')? + 2;
                let body = text.get(tag_len..text.len().checked_sub(tag_len)?)?;
                self.string_replacements.get(&format!("'{body}'"))
            }
            _ => None,
        }
    }
}

/// Converts named parameters in a SQL query string to parser-compatible placeholders.
///
/// Replacements preserve the source byte length so parser diagnostics can be mapped directly
/// back to the original query. A raw colon inside brackets is left untouched because it may be
/// PostgreSQL array-slice syntax rather than a named parameter. The query holds no COPY data, see
/// [`Lexer::without_copy_data`].
pub fn convert_to_positional_params_with_metadata(text: &str) -> NamedParameterConversion {
    NamedParameterConversion::of(&Lexer::new(text).without_copy_data().lex())
}

impl NamedParameterConversion {
    /// [`convert_to_positional_params_with_metadata`] of the text of `lexed`, for a caller that
    /// has lexed it already.
    pub fn of(lexed: &Lexed<'_>) -> Self {
        let text = lexed.text;
        let mut result = String::with_capacity(text.len());
        let mut value_params: HashMap<&str, usize> = HashMap::new();
        let mut value_index = 1;
        let mut bracket_depth = 0_usize;
        let mut has_identifier_parameters = false;

        // Identifiers written as such in the source. A placeholder equal to one of them cannot be
        // told apart from it after formatting, so the conversion is flagged as not restorable.
        let plain_identifiers: HashSet<&str> = lexed
            .tokens()
            .enumerate()
            .filter(|(idx, kind)| *kind == SyntaxKind::IDENT && !lexed.text(*idx).is_empty())
            .map(|(idx, _)| lexed.text(idx))
            .collect();

        // String constants written as such in the source, see `plain_identifiers`.
        let plain_strings: HashSet<&str> = lexed
            .tokens()
            .enumerate()
            .filter(|(_, kind)| *kind == SyntaxKind::STRING)
            .map(|(idx, _)| lexed.text(idx))
            .collect();

        let mut identifier_replacements: HashMap<String, String> = HashMap::new();
        let mut value_replacements: HashMap<usize, String> = HashMap::new();
        let mut string_replacements: HashMap<String, String> = HashMap::new();
        let mut psql_variables = Vec::new();
        let mut restorable = true;
        let mut from_lists = FromLists::default();

        for (token_idx, kind) in lexed.tokens().enumerate() {
            if kind == SyntaxKind::EOF {
                break;
            }
            let in_from_list = from_lists.is_open();
            from_lists.advance(kind);

            let token_text = lexed.text(token_idx);

            if matches!(kind, SyntaxKind::NAMED_PARAM) {
                let flavor = NamedParamFlavor::from_text(token_text);
                let previous = previous_non_trivia_kind(lexed, token_idx);
                // An `@` after an operand is an operator, like in `a @b` or `jsonb_@path`. So is one
                // right after a keyword, like in `left@n`: a parameter there would run into it,
                // `left$1`, one identifier. Right after an operator, like in `@@a`, it is part of it.
                let is_operator = flavor == Some(NamedParamFlavor::AtPrefix)
                    && (token_idx
                        .checked_sub(1)
                        .is_some_and(|before| lexed.kind(before).is_keyword())
                        || lexed.is_at_param_after_operator(token_idx)
                        || previous.is_some_and(|kind| {
                            matches!(
                                kind,
                                SyntaxKind::IDENT
                                    | SyntaxKind::INT_NUMBER
                                    | SyntaxKind::FLOAT_NUMBER
                                    | SyntaxKind::STRING
                                    | SyntaxKind::ESC_STRING
                                    | SyntaxKind::BYTE_STRING
                                    | SyntaxKind::BIT_STRING
                                    | SyntaxKind::DOLLAR_QUOTED_STRING
                                    | SyntaxKind::POSITIONAL_PARAM
                                    | SyntaxKind::NAMED_PARAM
                                    | SyntaxKind::R_PAREN
                                    | SyntaxKind::R_BRACK
                            )
                        }));
                if is_operator || flavor == Some(NamedParamFlavor::ColonRaw) && bracket_depth > 0 {
                    result.push_str(token_text);
                    continue;
                }
                if flavor.is_some_and(NamedParamFlavor::is_psql) {
                    psql_variables.push(lexed.range(token_idx));
                }
                let next = next_non_trivia_kind(lexed, token_idx);
                let is_identifier = match flavor {
                    // psql replaces `:'name'` with a string constant, which also goes where `$n`
                    // doesn't parse, like `COPY t FROM :'file'`. Swapping the colon and the quote
                    // makes one of the same length.
                    Some(NamedParamFlavor::ColonString) => {
                        let placeholder = token_text.replacen(":'", "':", 1);
                        restorable &= !plain_strings.contains(placeholder.as_str());
                        result.push_str(&placeholder);
                        string_replacements.insert(placeholder, token_text.to_string());
                        continue;
                    }
                    // psql replaces `:"name"` with a quoted identifier. Swapping the colon and the
                    // quote makes one of the same length, which no name of the statement collides
                    // with unless it is written that way too.
                    Some(NamedParamFlavor::ColonIdentifier) => {
                        let placeholder = token_text.replacen(":\"", "\":", 1);
                        has_identifier_parameters = true;
                        restorable &= !plain_identifiers.contains(placeholder.as_str());
                        result.push_str(&placeholder);
                        identifier_replacements.insert(placeholder, token_text.to_string());
                        continue;
                    }
                    Some(NamedParamFlavor::ColonDefined) => false,
                    _ if next == Some(SyntaxKind::DOT) => true,
                    // A relation of a FROM list, like `$b` in `from a, $b`.
                    _ if previous == Some(SyntaxKind::COMMA) && in_from_list => true,
                    _ if previous == Some(SyntaxKind::ON_KW) => {
                        !on_introduces_condition(lexed, token_idx)
                    }
                    _ if previous == Some(SyntaxKind::EQ) => {
                        assigns_database_option(lexed, token_idx)
                    }
                    _ if previous.is_some_and(|kind| IDENTIFIER_CONTEXT.contains(&kind)) => true,
                    _ => false,
                };
                // A value parameter whose index doesn't fit in its text, like a tenth `:a`, is read
                // as an identifier instead: the statement still parses, and isn't typechecked.
                let index = value_params.get(token_text).copied().unwrap_or(value_index);
                let is_identifier = is_identifier || format!("${index}").len() > token_text.len();

                if is_identifier {
                    has_identifier_parameters = true;
                }

                let replacement = if is_identifier {
                    let replacement = identifier_replacement(token_text, token_text.len());

                    // Two different parameters landing on the same placeholder, which happens when a
                    // name yields no usable identifier and both fall back, cannot be told apart on the
                    // way back.
                    if plain_identifiers.contains(replacement.as_str())
                        || identifier_replacements
                            .get(&replacement)
                            .is_some_and(|existing| existing != token_text)
                    {
                        restorable = false;
                    }

                    identifier_replacements.insert(replacement.clone(), token_text.to_string());
                    replacement
                } else {
                    let index = *value_params.entry(token_text).or_insert_with(|| {
                        let index = value_index;
                        value_index += 1;
                        index
                    });
                    value_replacements.insert(index, token_text.to_string());
                    format!("${index}")
                };

                // The padding of a shorter replacement separates it from a name or a parameter right
                // after it, like the `:R` of `$t:R`, which the parameter runs into as written: the
                // conversion reads two tokens where psql writes one name, and can't be undone.
                let runs_into_next = matches!(
                    lexed.kind(token_idx + 1),
                    SyntaxKind::IDENT
                        | SyntaxKind::INT_NUMBER
                        | SyntaxKind::FLOAT_NUMBER
                        | SyntaxKind::NAMED_PARAM
                        | SyntaxKind::POSITIONAL_PARAM
                ) || lexed.kind(token_idx + 1).is_keyword();
                if replacement.len() < token_text.len() && runs_into_next {
                    restorable = false;
                }
                push_padded_replacement(&mut result, &replacement, token_text.len());
            } else {
                result.push_str(token_text);
            }

            match kind {
                SyntaxKind::L_BRACK => bracket_depth += 1,
                SyntaxKind::R_BRACK => bracket_depth = bracket_depth.saturating_sub(1),
                _ => {}
            }
        }

        debug_assert_eq!(result.len(), text.len());
        NamedParameterConversion {
            sql: result,
            has_identifier_parameters,
            identifier_replacements,
            value_replacements,
            string_replacements,
            psql_variables,
            restorable,
        }
    }
}

/// The FROM lists that a token is in, by the depth of the parentheses they are at. A comma at the
/// depth of the innermost one separates its relations.
#[derive(Default)]
struct FromLists {
    /// The depths of the open FROM lists, innermost last.
    depths: Vec<usize>,
    /// The depth of the parentheses of the token.
    depth: usize,
}

impl FromLists {
    /// Whether a comma here separates the relations of a FROM list.
    fn is_open(&self) -> bool {
        self.depths.last() == Some(&self.depth)
    }

    /// Moves past a token of `kind`. A FROM list ends with its parentheses, or at a clause after
    /// it, like `WHERE`.
    fn advance(&mut self, kind: SyntaxKind) {
        match kind {
            SyntaxKind::L_PAREN => self.depth += 1,
            SyntaxKind::R_PAREN => {
                self.depth = self.depth.saturating_sub(1);
                while self.depths.last().is_some_and(|depth| *depth > self.depth) {
                    self.depths.pop();
                }
            }
            SyntaxKind::FROM_KW if !self.is_open() => self.depths.push(self.depth),
            SyntaxKind::WHERE_KW
            | SyntaxKind::GROUP_KW
            | SyntaxKind::HAVING_KW
            | SyntaxKind::WINDOW_KW
            | SyntaxKind::ORDER_KW
            | SyntaxKind::LIMIT_KW
            | SyntaxKind::OFFSET_KW
            | SyntaxKind::FETCH_KW
            | SyntaxKind::FOR_KW
            | SyntaxKind::UNION_KW
            | SyntaxKind::INTERSECT_KW
            | SyntaxKind::EXCEPT_KW
            | SyntaxKind::RETURNING_KW
            | SyntaxKind::SEMICOLON
                if self.is_open() =>
            {
                self.depths.pop();
            }
            _ => {}
        }
    }
}

pub fn convert_to_positional_params(text: &str) -> String {
    convert_to_positional_params_with_metadata(text).sql
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NamedParamFlavor {
    AtPrefix,
    DollarRaw,
    ColonRaw,
    ColonString,
    ColonIdentifier,
    ColonDefined,
}

impl NamedParamFlavor {
    /// Whether psql replaces the parameter, unlike `@name` or `$name`.
    fn is_psql(self) -> bool {
        matches!(
            self,
            Self::ColonRaw | Self::ColonString | Self::ColonIdentifier | Self::ColonDefined
        )
    }

    fn from_text(text: &str) -> Option<Self> {
        match text.as_bytes().first()? {
            b'@' => Some(Self::AtPrefix),
            b'$' => Some(Self::DollarRaw),
            b':' if text.starts_with(":'") => Some(Self::ColonString),
            b':' if text.starts_with(":\"") => Some(Self::ColonIdentifier),
            b':' if text.starts_with(":{") => Some(Self::ColonDefined),
            b':' => Some(Self::ColonRaw),
            _ => None,
        }
    }
}

/// Whether the `ON` before the named parameter at `token_idx` introduces a condition, like in
/// `join customers on :enabled` or `merge into items using :source on :condition`, rather than
/// an object, like in `create index on :items (id)` or `grant select on :items to app`.
fn on_introduces_condition(lexed: &crate::Lexed<'_>, token_idx: usize) -> bool {
    let mut first = None;
    for kind in (0..token_idx)
        .rev()
        .map(|idx| lexed.kind(idx))
        .take_while(|kind| *kind != SyntaxKind::SEMICOLON)
        .filter(|kind| !kind.is_trivia())
    {
        if kind == SyntaxKind::JOIN_KW {
            return true;
        }
        first = Some(kind);
    }
    first == Some(SyntaxKind::MERGE_KW)
}

/// Whether the `=` before the named parameter at `token_idx` assigns an option of CREATE or ALTER
/// DATABASE, like in `create database d with owner = :owner` or `alter database d set x = :x`. Its
/// value is a word or a string constant, never an expression, like after `TO`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11405
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1667
fn assigns_database_option(lexed: &crate::Lexed<'_>, token_idx: usize) -> bool {
    let (mut first, mut second) = (None, None);
    for kind in (0..token_idx)
        .rev()
        .map(|idx| lexed.kind(idx))
        .take_while(|kind| *kind != SyntaxKind::SEMICOLON)
        .filter(|kind| !kind.is_trivia())
    {
        second = first;
        first = Some(kind);
    }
    matches!(first, Some(SyntaxKind::CREATE_KW | SyntaxKind::ALTER_KW))
        && second == Some(SyntaxKind::DATABASE_KW)
}

fn previous_non_trivia_kind(lexed: &crate::Lexed<'_>, token_idx: usize) -> Option<SyntaxKind> {
    (0..token_idx)
        .rev()
        .map(|idx| lexed.kind(idx))
        .find(|kind| !kind.is_trivia())
}

fn next_non_trivia_kind(lexed: &crate::Lexed<'_>, token_idx: usize) -> Option<SyntaxKind> {
    (token_idx + 1..lexed.len())
        .map(|idx| lexed.kind(idx))
        .find(|kind| !kind.is_trivia() && *kind != SyntaxKind::EOF)
}

fn push_padded_replacement(result: &mut String, replacement: &str, original_len: usize) {
    assert!(
        replacement.len() <= original_len,
        "named parameter replacement must preserve source length"
    );
    result.push_str(replacement);
    result.push_str(&" ".repeat(original_len - replacement.len()));
}

/// Builds the identifier that stands in for a named parameter used in identifier position.
///
/// Deriving it from the parameter name is what makes the substitution reversible: `:raw_data`
/// becomes `raw_data`, which the formatter can map back. Dropping the leading colon always frees
/// at least one byte, so the replacement fits in the source span, underscore included.
///
/// The name is lowercased because PostgreSQL folds unquoted identifiers, so that is the spelling
/// the printer will emit and the one the reverse map has to be keyed on. A name that happens to be
/// a SQL keyword gets an underscore: `:table` would otherwise yield `table`, which does not parse
/// in identifier position.
fn identifier_replacement(token_text: &str, max_len: usize) -> String {
    let name: String = token_text
        .trim_start_matches([':', '@', '$'])
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase();

    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return "a".to_string();
    }

    let candidate = if SyntaxKind::from_keyword(&name).is_some() {
        format!("{name}_")
    } else {
        name
    };

    if candidate.len() <= max_len {
        candidate
    } else {
        "a".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_convert_to_positional_params() {
        let input = "select * from users where id = @one and name = :two and email = :'three';";
        let result = convert_to_positional_params(input);
        assert_eq!(
            result,
            "select * from users where id = $1   and name = $2   and email = ':three';"
        );
    }

    #[test]
    fn test_convert_to_positional_params_with_duplicates() {
        let input = "select * from users where first_name = @one and starts_with(email, @one) and created_at > @two;";
        let result = convert_to_positional_params(input);
        assert_eq!(
            result,
            "select * from users where first_name = $1   and starts_with(email, $1  ) and created_at > $2  ;"
        );
    }

    #[test]
    fn classifies_named_parameter_contexts() {
        let cases = [
            (
                "select * from :schema.items where id = :id",
                "select * from schema_.items where id = $1 ",
            ),
            (
                "select * from @schema.items where id = $id",
                "select * from schema_.items where id = $1 ",
            ),
            (
                "select * from $schema.items where id = @id",
                "select * from schema_.items where id = $1 ",
            ),
            (
                "select * from :\"schema\".items",
                "select * from \":schema\".items",
            ),
            (
                "cross join :raw_data.migration_infos",
                "cross join raw_data .migration_infos",
            ),
        ];

        for (input, expected) in cases {
            let normalized = convert_to_positional_params(input);
            assert_eq!(normalized, expected);
            assert_eq!(normalized.len(), input.len());
        }
    }

    #[test]
    fn parameters_after_keywords_that_name_objects_are_identifiers() {
        for input in [
            "alter table orders add foreign key (parent_id) references $parent",
            "insert into :items values (1)",
            "create index on $items (id)",
            "create index orders_idx on :rel using btree (id)",
            "grant select on :items to app",
            "create trigger audit after insert on :items for each row execute function audit()",
            "create policy own on :items using (owner = current_user)",
            "drop view if exists $report",
            "select * from orders join :customers using (id)",
            "update :items set id = 1",
            "select total as :alias from orders",
            "select cast(total as $type) from orders",
            "select * from orders, :items",
            "select * from orders o join items i on o.id = i.id, $more where o.id = 1",
            "select * from (select * from a, b) s, $more",
        ] {
            let conversion = convert_to_positional_params_with_metadata(input);
            assert!(conversion.has_identifier_parameters, "{input}");
            assert!(!conversion.sql.contains('$'), "{}", conversion.sql);
            assert_eq!(conversion.sql.len(), input.len());
        }
    }

    #[test]
    fn database_options_after_an_equals_sign_are_words() {
        for (input, expected) in [
            (
                "create database d with owner = :owner",
                "create database d with owner = owner_",
            ),
            (
                "alter database d set search_path = $tenant",
                "alter database d set search_path = tenant ",
            ),
            (
                "select * from t where owner = :owner",
                "select * from t where owner = $1    ",
            ),
        ] {
            assert_eq!(convert_to_positional_params(input), expected);
        }
    }

    #[test]
    fn parameters_after_commas_outside_of_from_lists_are_values() {
        for input in [
            "select :a, :b from t",
            "select f(a, :x) from t",
            "select * from t where a in (1, :x)",
            "select * from t group by a, :x",
            "select * from (select 1, :x) s",
            "select * from t, u where a in (select b from v, w where c = 1, :x)",
            "select * from a, b; select 1, :x",
        ] {
            let conversion = convert_to_positional_params_with_metadata(input);
            assert!(!conversion.has_identifier_parameters, "{input}");
        }
    }

    #[test]
    fn an_at_sign_after_an_operand_is_an_operator() {
        for input in [
            "select jsonb_@path_matci('{}', '$')",
            "select a @b from t",
            "select 1 @b, (a) @b, a[1] @b, 'x' @b",
            // Found by the `formatter_roundtrip` fuzz target.
            "select 1+left@n",
            "select@a",
            "select @@a@@t, 1+@j",
        ] {
            let conversion = convert_to_positional_params_with_metadata(input);
            assert_eq!(conversion.sql, input);
        }
        assert_eq!(
            convert_to_positional_params_with_metadata("select @a, f(@b), x = @c").sql,
            "select $1, f($2), x = $3"
        );
    }

    #[test]
    fn parameters_after_on_of_a_condition_are_values() {
        for input in [
            "select * from orders join customers on :enabled",
            "select * from orders o join :customers c on :enabled",
            "merge into items using source on :matched when matched then delete",
        ] {
            let conversion = convert_to_positional_params_with_metadata(input);
            assert!(conversion.sql.contains("$1"), "{}", conversion.sql);
        }
        assert!(
            !convert_to_positional_params_with_metadata(
                "select * from orders join customers on :enabled"
            )
            .has_identifier_parameters
        );
        // The `JOIN` of an earlier statement doesn't count.
        assert!(
            convert_to_positional_params_with_metadata(
                "select * from a join b on true; create index on :items (id)"
            )
            .has_identifier_parameters
        );
    }

    #[test]
    fn value_parameters_whose_index_does_not_fit_are_identifiers() {
        let input = "select :a, :b, :c, :d, :e, :f, :g, :h, :i, :j, :long_name";
        let conversion = convert_to_positional_params_with_metadata(input);

        assert_eq!(
            conversion.sql,
            "select $1, $2, $3, $4, $5, $6, $7, $8, $9, j , $10       "
        );
        assert!(conversion.has_identifier_parameters);
    }

    #[test]
    fn preserves_array_slices_and_keeps_parameter_indexes_contiguous() {
        let input = "select arr[3:array_upper(arr, 1)], :value from :schema.items where id = :id";
        let normalized = convert_to_positional_params(input);

        assert!(normalized.contains("arr[3:array_upper(arr, 1)]"));
        assert!(normalized.contains("$1    "));
        assert!(normalized.contains("$2 "));
        assert_eq!(normalized.len(), input.len());
    }

    #[test]
    fn preserves_quoted_and_at_parameters_in_brackets() {
        let input = "select arr[:'value'], arr[@value], arr[$value]";
        let normalized = convert_to_positional_params(input);

        assert_eq!(normalized, "select arr[':value'], arr[$1    ], arr[$2    ]");
        assert_eq!(normalized.len(), input.len());
    }

    #[test]
    fn reports_identifier_parameter_conversion_metadata() {
        let input = "select * from :raw_data.documents where id = :id";
        let conversion = convert_to_positional_params_with_metadata(input);

        assert_eq!(
            conversion.sql,
            "select * from raw_data .documents where id = $1 "
        );
        assert!(conversion.has_identifier_parameters);
        assert_eq!(conversion.sql.len(), input.len());
        assert_eq!(convert_to_positional_params(input), conversion.sql);
    }

    #[test]
    fn value_parameters_and_array_slices_do_not_report_identifier_metadata() {
        let value_input = "select :id, @name, $email, :'status'";
        let value_conversion = convert_to_positional_params_with_metadata(value_input);

        assert!(!value_conversion.has_identifier_parameters);
        assert_eq!(value_conversion.sql.len(), value_input.len());

        let slice_input = "select arr[3:array_upper(arr, 1)]";
        let slice_conversion = convert_to_positional_params_with_metadata(slice_input);

        assert!(!slice_conversion.has_identifier_parameters);
        assert_eq!(slice_conversion.sql, slice_input);
        assert_eq!(slice_conversion.sql.len(), slice_input.len());
    }

    #[test]
    fn identifier_placeholder_is_derived_from_the_name() {
        let conversion = convert_to_positional_params_with_metadata("SELECT x FROM :raw_data.t");

        assert_eq!(conversion.sql, "SELECT x FROM raw_data .t");
        assert_eq!(conversion.sql.len(), "SELECT x FROM :raw_data.t".len());
        assert!(conversion.restorable);
        assert_eq!(
            conversion.identifier_replacements.get("raw_data"),
            Some(&":raw_data".to_string())
        );
    }

    #[test]
    fn value_placeholders_are_mapped_back_to_their_source_text() {
        let conversion =
            convert_to_positional_params_with_metadata("SELECT 1 WHERE a = :agen_code");

        assert_eq!(
            conversion.value_replacements.get(&1),
            Some(&":agen_code".to_string())
        );
        assert!(conversion.restorable);
    }

    #[test]
    fn string_variables_are_string_constants() {
        // psql replaces `:'name'` with a string constant, so it parses where only one does.
        for (input, expected) in [
            ("COPY t FROM :'fname'", "COPY t FROM ':fname'"),
            ("LOAD :'lib'", "LOAD ':lib'"),
            (
                "CREATE FUNCTION f() RETURNS int AS :'regresslib', 'f' LANGUAGE C",
                "CREATE FUNCTION f() RETURNS int AS ':regresslib', 'f' LANGUAGE C",
            ),
            ("SET x.y = :'v'", "SET x.y = ':v'"),
            (
                "SELECT * FROM t WHERE a = :'a'",
                "SELECT * FROM t WHERE a = ':a'",
            ),
        ] {
            let conversion = convert_to_positional_params_with_metadata(input);
            assert_eq!(conversion.sql, expected);
            assert!(pgls_query::parse(&conversion.sql).is_ok(), "{input}");
            assert!(!conversion.has_identifier_parameters, "{input}");
            assert!(conversion.restorable, "{input}");
        }

        let conversion = convert_to_positional_params_with_metadata("LOAD :'lib'");
        assert_eq!(
            conversion.string_replacements.get("':lib'"),
            Some(&":'lib'".to_string())
        );
    }

    #[test]
    fn a_string_placeholder_colliding_with_a_real_string_is_not_restorable() {
        let conversion = convert_to_positional_params_with_metadata("SELECT ':a', :'a'");

        assert!(!conversion.restorable);
    }

    /// A shorter replacement is padded with spaces, which would separate it from what the
    /// parameter runs into as written. Found by the `formatter_roundtrip` fuzz target.
    #[test]
    fn a_parameter_running_into_the_next_token_is_not_restorable() {
        for input in ["select J.$x:i", "select :ab:c"] {
            assert!(
                !convert_to_positional_params_with_metadata(input).restorable,
                "{input}"
            );
        }
        for input in ["select :a::int", "select :a, :b", "select J.$x, :i"] {
            assert!(
                convert_to_positional_params_with_metadata(input).restorable,
                "{input}"
            );
        }
    }

    #[test]
    fn finds_string_placeholders_in_either_quoting() {
        let conversion = convert_to_positional_params_with_metadata("DO LANGUAGE plpgsql :'body'");
        let found = |kind, text| {
            conversion
                .string_replacement(kind, text)
                .map(String::as_str)
        };

        assert_eq!(found(SyntaxKind::STRING, "':body'"), Some(":'body'"));
        assert_eq!(
            found(SyntaxKind::DOLLAR_QUOTED_STRING, "$$:body$$"),
            Some(":'body'")
        );
        assert_eq!(
            found(SyntaxKind::DOLLAR_QUOTED_STRING, "$b$:body$b$"),
            Some(":'body'")
        );
        assert_eq!(found(SyntaxKind::DOLLAR_QUOTED_STRING, "$$:other$$"), None);
        assert_eq!(found(SyntaxKind::DOLLAR_QUOTED_STRING, "$$"), None);
        assert_eq!(found(SyntaxKind::IDENT, "':body'"), None);
    }

    #[test]
    fn identifier_variables_stay_identifiers() {
        let conversion = convert_to_positional_params_with_metadata("COPY :\"t\" FROM :'fname'");

        assert_eq!(conversion.sql, "COPY \":t\" FROM ':fname'");
        assert!(conversion.has_identifier_parameters);
    }

    #[test]
    fn finds_the_psql_variables() {
        let input = "select arr[1:n], :a, :'b', @c, $d from :\"e\" where :{?f}";
        let conversion = convert_to_positional_params_with_metadata(input);

        let variables: Vec<&str> = conversion
            .psql_variables
            .iter()
            .map(|range| &input[*range])
            .collect();
        assert_eq!(variables, [":a", ":'b'", ":\"e\"", ":{?f}"]);
    }

    /// A statement holds no COPY data: whether data follows a `COPY … FROM STDIN` depends on
    /// where psql's statement starts in the whole text. After a `select (` that isn't closed,
    /// the `;` after `select 1` ends no statement for psql, so the COPY reads none.
    #[test]
    fn a_statement_holds_no_copy_data() {
        let input = "create function f() returns void language sql begin atomic select 1; copy t from stdin;\nselect :x, '\n\\.\n'; end;";
        let conversion = convert_to_positional_params_with_metadata(input);

        assert_eq!(
            conversion.value_replacements.get(&1),
            Some(&":x".to_string())
        );
        assert!(pgls_query::parse(&conversion.sql).is_ok());
    }

    #[test]
    fn defined_tests_are_values() {
        // psql replaces `:{?name}` with `TRUE` or `FALSE`.
        let input = "SELECT * FROM t WHERE :{?flag} AND a = :a";
        let conversion = convert_to_positional_params_with_metadata(input);

        assert_eq!(conversion.sql, "SELECT * FROM t WHERE $1       AND a = $2");
        assert!(pgls_query::parse(&conversion.sql).is_ok());
        assert_eq!(
            conversion.value_replacements.get(&1),
            Some(&":{?flag}".to_string())
        );
    }

    #[test]
    fn a_placeholder_colliding_with_a_real_identifier_is_not_restorable() {
        let conversion =
            convert_to_positional_params_with_metadata("SELECT x FROM raw_data.t, :raw_data.u");

        assert!(!conversion.restorable);
    }

    #[test]
    fn a_name_that_is_a_keyword_gets_an_underscore() {
        let conversion = convert_to_positional_params_with_metadata("SELECT x FROM :table.t");

        // `table` alone does not parse in identifier position, `table_` does, and the underscore
        // fits because the colon was dropped.
        assert_eq!(conversion.sql, "SELECT x FROM table_.t");
        assert_eq!(conversion.sql.len(), "SELECT x FROM :table.t".len());
        assert_eq!(
            conversion.identifier_replacements.get("table_"),
            Some(&":table".to_string())
        );
    }

    #[test]
    fn a_derived_name_is_lowercased() {
        let conversion =
            convert_to_positional_params_with_metadata("GRANT usage ON SCHEMA public TO :DB_ROLE");

        // PostgreSQL folds unquoted identifiers, so `db_role` is what the printer will emit and
        // therefore the only key the reverse map can use.
        assert_eq!(
            conversion.identifier_replacements.get("db_role"),
            Some(&":DB_ROLE".to_string())
        );
    }
}
