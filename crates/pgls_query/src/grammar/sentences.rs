//! One sentence per rule of Postgres' grammar, after Purdom: the rule's left side in its shortest
//! context, with each symbol of its right side derived to its shortest string. Together they use
//! every rule that derives a text at least once, which a corpus of statements can't promise.
//!
//! Paul Purdom, "A sentence generator for testing parsers", BIT 12 (1972).

use super::LrParser;
use super::tables::*;

/// The most tokens of a shortest string or context. The longest sentence of `gram.y` has 23
/// tokens; more means the tables were misread.
const SENTENCE_TOKENS_MAX: usize = 1_000;

/// The names put in place of the identifiers of a sentence, the n-th identifier taking the n-th
/// name round robin: a plain one, and two that the printer must quote.
const IDENTIFIERS: &[&str] = &["a", "\"MixedCase\"", "\"a\"\"b\""];

/// The strings put in place of the string literals of a sentence, round robin like
/// [`IDENTIFIERS`].
const STRINGS: &[&str] = &["'a'", "'it''s'"];

/// The rules that a shortest string or context doesn't use, though they are among the shortest.
/// Their own sentences use them.
/// - `DEFAULT` as an expression, which parse analysis rejects outside an INSERT's values and an
///   UPDATE's SET, so a sentence with it as an operand isn't a statement Postgres runs
///   ([`transformExprRecurse`]).
/// - The rules an action of `gram.y` rejects wherever they are the shortest: an operator's
///   argument types with one type ([`oper_argtypes`]), a row of `OVERLAPS` with fewer than two
///   items ([`row OVERLAPS row`]), and a publication object without `TABLE` or `TABLES IN SCHEMA`,
///   which only continues a list ([`preprocess_pubobj_list`]).
///
/// [`transformExprRecurse`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L309
/// [`oper_argtypes`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L9095
/// [`row OVERLAPS row`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L15162
/// [`preprocess_pubobj_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L19576
const AVOIDED_IN_SHORTEST: &[&str] = &[
    "a_expr: DEFAULT",
    "oper_argtypes: '(' Typename ')'",
    "row: ROW '(' ')'",
    "row: ROW '(' expr_list ')'",
    "PublicationObjSpec: ColId opt_column_list OptWhereClause",
    "PublicationObjSpec: ColId indirection opt_column_list OptWhereClause",
    "PublicationObjSpec: extended_relation_expr opt_column_list OptWhereClause",
    "PublicationObjSpec: CURRENT_SCHEMA",
];

/// The terminals swapped for another, one at a time, when Postgres rejects a sentence, in its
/// context and in the shortest strings but not on the right side of its rules: an action of
/// `gram.y` rejects `CURRENT_ROLE` as the name of a role ([`RoleId`]) and a JSON_TABLE path that
/// isn't a string constant ([`json_table`]).
///
/// [`RoleId`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17461
/// [`json_table`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14303
const SWAPS: &[(&str, &str)] = &[("CURRENT_ROLE", "IDENT"), ("PARAM", "SCONST")];

/// The names of options that an action of `gram.y` looks up, put in place of [`IDENTIFIERS`] when
/// Postgres rejects a sentence, after [`SWAPS`]: `PARTITION BY list`, `FOR VALUES WITH (modulus 1,
/// remainder 1)`, an XMLTABLE column's `default`, `AS permissive` of a policy, a role's
/// `superuser` and `ENCODING utf8`. They are quoted, so they stay identifiers. Then each of them
/// again with all of [`SWAPS`], for `CREATE ROLE superuser` and a JSON_TABLE path.
const OPTION_NAMES: &[&[&str]] = &[
    &["\"list\""],
    &["\"modulus\"", "\"remainder\""],
    &["\"default\""],
    &["\"permissive\""],
    &["\"superuser\""],
    &["\"utf8\""],
];

/// The most parses of a sentence, over its spellings and [`Edit`]s. A sentence the precedences of
/// `gram.y` reject takes at most 9; the others take the rest when an action of `gram.y` rejects
/// them in any context, like `UNIQUE (SELECT)`. 64 would parse 5 more of the pair sentences.
const PARSES_PER_SENTENCE_MAX: usize = 32;

/// How many steps of the context of a sentence, from the left side of its rule outward, an
/// [`Edit`] changes: `WITH TIES` needs an `ORDER BY` two steps out.
const CONTEXT_DEPTH_MAX: usize = 2;

/// The most rules of a nonterminal other than its shortest, the shortest first, that an [`Edit`]
/// derives it by.
const VARIANTS_PER_SYMBOL_MAX: usize = 3;

/// The most places of a nonterminal other than its shortest context, the shortest first, that an
/// [`Edit`] puts it in.
const CONTEXTS_PER_STEP_MAX: usize = 4;

/// The lists whose rules [`LrParser::keyword_list_sentences`] and the chains of
/// [`LrParser::rule_chain_sentences`] through a list skip: an expression is a list of operators,
/// and its sentences would be 1,098 of the 1,141 keyword lists.
const KEYWORD_LISTS_AVOIDED: &[&str] = &["a_expr", "b_expr"];

/// The most rules of a nonterminal whose rules are only keywords, in the order of the rules, that
/// [`LrParser::keyword_list_sentences`] puts in. `TableLikeOption` has the most, 10.
const KEYWORD_RULES_PER_SYMBOL_MAX: usize = 16;

/// How many steps out from the left side of a pair, in its shortest context, the statement may be
/// that [`LrParser::nested_pair_sentences`] puts in its other places: two reach `with_clause
/// select_clause` in a SELECT. Three would add 3,800 sentences to the 5,600.
const STATEMENT_STEPS_MAX: usize = 2;

/// The most places of a statement other than its own that [`LrParser::nested_pair_sentences`]
/// puts it in. A SELECT has the most, 22, 6 of them through a rule like `PreparableStmt:
/// SelectStmt`.
const PLACES_PER_STATEMENT_MAX: usize = 32;

/// How many nonterminals [`Derivations::endings`] goes down through, from the one before the
/// pair's symbol to its last: three reach the `SEARCH` clause at the end of a `WITH` clause.
const ENDING_STEPS_MAX: usize = 3;

/// The most endings of [`Derivations::endings`] per pair, the nearest to the pair's symbol first:
/// four are the two `SEARCH` and two `CYCLE` clauses of a CTE.
const ENDINGS_PER_PAIR_MAX: usize = 4;

/// A sentence of Postgres' grammar whose derivation uses a given rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSentence {
    /// The rule, like `set_statistics_value: DEFAULT`.
    pub rule: String,
    /// The sentence, its tokens separated by spaces.
    pub sql: String,
}

/// The rules of the grammar, indexed by Bison's rule number, and their symbols, the terminals
/// first, indexed by Bison's symbol number.
pub(super) struct Rules {
    /// The left side of each rule.
    pub(super) lhs: Vec<usize>,
    /// The right side of each rule.
    pub(super) rhs: Vec<Vec<usize>>,
    /// The rules of each nonterminal.
    of: Vec<Vec<usize>>,
    /// The places of each nonterminal: the rules with it on their right side, and its position.
    uses: Vec<Vec<(usize, usize)>>,
    /// The rules of [`AVOIDED_IN_SHORTEST`].
    avoided: Vec<usize>,
}

/// The shortest context of a nonterminal from the start symbol.
#[derive(Clone)]
struct Context {
    /// The terminals before the nonterminal.
    prefix: Vec<usize>,
    /// The terminals after it.
    suffix: Vec<usize>,
    /// The rule with the nonterminal on its right side and its position there, whose left side's
    /// context this one extends, or `None` for the start symbol.
    step: Option<(usize, usize)>,
}

/// The rules with the shortest string each symbol derives and the shortest context of each
/// nonterminal, from which [`Derivations::sentence`] builds the sentences.
pub(super) struct Derivations {
    pub(super) rules: Rules,
    shortest: Vec<Option<Vec<usize>>>,
    contexts: Vec<Option<Context>>,
    /// The rules of each nonterminal other than the one of its shortest string that an [`Edit`]
    /// derives it by, the shortest first, at most [`VARIANTS_PER_SYMBOL_MAX`].
    variants: Vec<Vec<usize>>,
}

/// A change to the derivation of a sentence that Postgres rejects in every spelling, though the
/// grammar's tables accept it: an action of `gram.y` rejects the shortest string or context, not
/// the rule. `$1 FOLLOWING` as the start of a frame needs `BETWEEN UNBOUNDED PRECEDING AND`
/// before it ([`Context`](Edit::Context)), `WITH TIES` an `ORDER BY` in place of the empty
/// `opt_sort_clause` ([`Sibling`](Edit::Sibling)), and a hash partition bound both `modulus` and
/// `remainder`, a list of two ([`Operand`](Edit::Operand)). The terminals of the rule and of the
/// pair's second rule stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    /// The nonterminal at `at` of the rule's right side, with the pair's second rule put in,
    /// derived by `rule`.
    Operand { at: usize, rule: usize },
    /// The nonterminal at `at` of the rule of the context's `depth`-th step, from the rule's left
    /// side outward, derived by `rule`.
    Sibling {
        depth: usize,
        at: usize,
        rule: usize,
    },
    /// The context's `depth`-th step replaced by the nonterminal at `at` of `rule`, in the
    /// shortest context of its left side. With a `unit`, a rule whose right side is the step's
    /// nonterminal alone, like `PreparableStmt: SelectStmt`, its left side is at `at` of `rule`.
    Context {
        depth: usize,
        rule: usize,
        at: usize,
        unit: Option<usize>,
    },
}

impl LrParser {
    /// One sentence per rule of the grammar that derives a text, in the order of the rules: the
    /// rule's left side in its shortest context from the start symbol, with each symbol of its
    /// right side derived to its shortest string. A sentence of the grammar isn't always one
    /// Postgres parses: the precedences of `gram.y` remove some readings, and its actions reject
    /// some sentences, like options with an unknown name.
    ///
    /// The terminals are keywords, the punctuation, `1`, `1.5`, `$1`, `b'1'`, `x'1f'`, `||` for
    /// an operator, and the identifiers and strings round robin from small sets of names that
    /// need quotes and of strings. A sentence that Postgres doesn't parse as one statement is
    /// written again with each of [`SWAPS`] and then [`OPTION_NAMES`], then with each [`Edit`] if
    /// the grammar's tables accept it, and kept as is if none parses.
    /// The rules of the modes for PL/pgSQL expressions and type names derive no text: their first
    /// token comes from `raw_parser`, not from the text.
    ///
    /// Cost: about rules × nonterminals steps for the shortest strings, and a parse per sentence
    /// and per spelling tried, at most [`PARSES_PER_SENTENCE_MAX`]; about 0.5 s in debug.
    pub fn rule_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        derivations.written((2..derivations.rules.lhs.len()).map(|rule| (rule, Vec::new(), None)))
    }

    /// One sentence per pair of a rule and a rule of a nonterminal on its right side, like
    /// [`LrParser::rule_sentences`] but with that nonterminal derived by the second rule: a
    /// qualified name in `COMMENT ON CONSTRAINT a ON any_name`, or a list of two items where the
    /// shortest has one. About 8 times as many as [`LrParser::rule_sentences`], and spelled the
    /// same way.
    ///
    /// Cost: about 2 s in debug and 0.25 s in release, most of it parsing each sentence.
    pub fn rule_pair_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        derivations.written(
            derivations
                .pairs()
                .map(|(rule, at, inner)| (rule, vec![(at, inner)], None)),
        )
    }

    /// The pairs of [`LrParser::rule_pair_sentences`] in a statement, at most
    /// [`STATEMENT_STEPS_MAX`] steps out in the shortest context of the pair's left side, with
    /// the statement in each of its other places: inside each statement that takes it, like a
    /// SELECT after `CREATE VIEW a AS`, `PREPARE a AS` or `INSERT INTO a`, where the shortest
    /// context is the SELECT on its own. A statement is the symbol of a rule `stmt: symbol`, and
    /// where a rule takes the statement alone, like `PreparableStmt: SelectStmt`, the places of
    /// that rule's left side are the statement's too, like `COPY (...) TO` and a CTE. Then the
    /// pairs with each of their [`Derivations::endings`], like `SEARCH` at the end of the `WITH`
    /// clause before a query in parentheses, in the same places. About two fifths as many as the
    /// pairs, spelled the same way but without [`Edit`]s.
    ///
    /// Cost: about 3 s in debug, most of it parsing each sentence.
    pub fn nested_pair_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        let pairs = derivations
            .pairs()
            .map(|(rule, at, inner)| (rule, vec![(at, inner)]))
            .collect::<Vec<_>>();
        let ended = pairs
            .iter()
            .flat_map(|(rule, inner)| {
                let endings = derivations.endings(*rule, inner).into_iter();
                endings.map(move |ending| (*rule, [inner.as_slice(), &ending].concat()))
            })
            .collect::<Vec<_>>();
        derivations.written(derivations.nested(pairs.into_iter().chain(ended)))
    }

    /// One sentence per chain of three rules: a pair of [`LrParser::rule_pair_sentences`] whose
    /// second rule is a unit rule `A: B` or a rule of a left-recursive list `A: A ',' B`, with `B`
    /// derived by each of its other rules than the shortest, at most [`VARIANTS_PER_SYMBOL_MAX`],
    /// in its shortest context and in the places of [`LrParser::nested_pair_sentences`]: `TABLE
    /// a` as the SELECT in parentheses after `EXPLAIN`, or after CTEs in a view, and `b.*` as the
    /// target of `UPDATE a SET`, which no pair reaches, as their nonterminal in between is derived
    /// to its shortest string, a `SELECT` and `b.c`. About 9,700 sentences.
    ///
    /// Cost: about 3 s in debug, most of it parsing each sentence.
    pub fn rule_chain_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        let chains = derivations.chains().collect::<Vec<_>>();
        let in_place = chains
            .iter()
            .map(|(rule, inner)| (*rule, inner.clone(), None))
            .collect::<Vec<_>>();
        derivations.written(
            in_place
                .into_iter()
                .chain(derivations.nested(chains.into_iter())),
        )
    }

    /// One sentence per pair of a rule of a left-recursive list and a rule of the list in its
    /// first position, like [`LrParser::rule_pair_sentences`], with a nonterminal of the second
    /// rule whose rules are only keywords derived by each of them other than the shortest: `ALL`
    /// before `EXCLUDING` in `LIKE a INCLUDING ALL EXCLUDING COMMENTS`, two levels down. Not the
    /// lists of [`KEYWORD_LISTS_AVOIDED`].
    ///
    /// Cost: about the time of [`LrParser::rule_sentences`] to derive, and a parse per sentence
    /// and spelling of the few dozen.
    pub fn keyword_list_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        derivations.written(
            derivations
                .keyword_lists()
                .map(|(rule, inner)| (rule, inner, None)),
        )
    }
}

impl Derivations {
    pub(super) fn new() -> Self {
        let rules = Rules::read();
        let shortest = rules.shortest_strings();
        let contexts = rules.shortest_contexts(&shortest);
        let variants = rules.variants(&shortest);
        Self {
            rules,
            shortest,
            contexts,
            variants,
        }
    }

    /// The sentences of `rule`s, each with the positions and the rules put in of
    /// [`Derivations::sentence`] and the place of its context, in the first spelling that Postgres
    /// parses as one statement.
    fn written(
        &self,
        rules: impl Iterator<Item = (usize, Vec<(usize, usize)>, Option<Edit>)>,
    ) -> Vec<RuleSentence> {
        let mut unparsed = 0;
        let sentences = rules
            .filter_map(|(rule, inner, place)| {
                let (sql, parsed) = self.spelled(rule, &inner, place)?;
                unparsed += usize::from(!parsed);
                let mut described = self.describe_inner(rule, &inner);
                if let Some(Edit::Context { rule, at, unit, .. }) = place {
                    if let Some(unit) = unit {
                        described.push_str(&format!(" in {}", self.rules.describe(unit)));
                    }
                    described.push_str(&format!(" in {} at {at}", self.rules.describe(rule)));
                }
                Some(RuleSentence {
                    rule: described,
                    sql,
                })
            })
            .collect::<Vec<_>>();
        tracing::debug!(
            "rule_sentences: {unparsed} of {} sentences parse in none of the spellings",
            sentences.len()
        );
        sentences
    }

    /// The sentence of `rule` and `inner` and `true` in the first spelling that Postgres parses
    /// as one statement: as is, with each of [`SWAPS`], and with each of [`OPTION_NAMES`]; then,
    /// if the grammar's tables accept it, with each of [`OPTION_NAMES`] and all of [`SWAPS`], and
    /// with each of [`Derivations::edits`] as is and then in the other spellings, in at most
    /// [`PARSES_PER_SENTENCE_MAX`] parses. Else the sentence as is and `false`. A sentence the
    /// tables reject is a reading the precedences of `gram.y` remove, which no other spelling or
    /// context brings back. With a `place`, an [`Edit::Context`], each spelling has that edit and
    /// none other.
    fn spelled(
        &self,
        rule: usize,
        inner: &[(usize, usize)],
        place: Option<Edit>,
    ) -> Option<(String, bool)> {
        let swaps = SWAPS
            .iter()
            .filter_map(|&(from, to)| Some((Rules::symbol(from)?, Rules::symbol(to)?)))
            .collect::<Vec<_>>();
        let spellings = std::iter::once((&[][..], IDENTIFIERS))
            .chain(swaps.chunks(1).map(|swap| (swap, IDENTIFIERS)))
            .chain(OPTION_NAMES.iter().map(|&names| (&[][..], names)))
            .chain(OPTION_NAMES.iter().map(|&names| (swaps.as_slice(), names)));
        let as_derived = 1 + swaps.len() + OPTION_NAMES.len();
        let edits = std::cell::OnceCell::new();
        let each_edit = || {
            std::iter::once_with(|| edits.get_or_init(|| self.edits(rule, inner)))
                .filter(|_| place.is_none())
                .flatten()
                .map(|&edit| Some(edit))
        };
        // Each edit as is first: most need no other spelling.
        let attempts = spellings
            .clone()
            .map(|spelling| (place, spelling))
            .chain(each_edit().map(|edit| (edit, (&[][..], IDENTIFIERS))))
            .chain(each_edit().flat_map(|edit| {
                spellings
                    .clone()
                    .skip(1)
                    .map(move |spelling| (edit, spelling))
            }))
            .enumerate();
        let mut tried: Vec<String> = Vec::new();
        let mut accepted: Option<bool> = None;
        for (attempt, (edit, (swaps, identifiers))) in attempts {
            if tried.len() >= PARSES_PER_SENTENCE_MAX {
                break;
            }
            if attempt >= as_derived
                && !*accepted.get_or_insert_with(|| {
                    tried.first().is_some_and(|first| LrParser::parses(first))
                })
            {
                break;
            }
            let Some(symbols) = self.sentence(rule, inner, swaps, edit) else {
                // Only an edit can fail to derive, not the sentence the edits change.
                edit?;
                continue;
            };
            let sql = Rules::render(&symbols, identifiers);
            if tried.contains(&sql) {
                continue;
            }
            if crate::parse(&sql).is_ok_and(|parsed| parsed.stmts().len() == 1) {
                return Some((sql, true));
            }
            tried.push(sql);
        }
        if tried.len() >= PARSES_PER_SENTENCE_MAX {
            tracing::debug!(
                "rule_sentences: no spelling of {} in {PARSES_PER_SENTENCE_MAX} parses",
                self.rules.describe(rule)
            );
        }
        tried.into_iter().next().map(|sql| (sql, false))
    }

    /// The terminals of a sentence whose derivation uses `rule`: its left side in its shortest
    /// context, with each symbol of its right side derived to its shortest string but, for each
    /// `(at, inner)` of `inner` in turn, the symbol at `at` of the right side so far derived by the
    /// rule `inner`, changed by `edit`. With `swaps` of `(from, to)`, the terminal `from` is `to`
    /// in the context and the shortest strings, but not on the right side of `rule` and `inner`.
    /// `None` if there's no such sentence.
    pub(super) fn sentence(
        &self,
        rule: usize,
        inner: &[(usize, usize)],
        swaps: &[(usize, usize)],
        edit: Option<Edit>,
    ) -> Option<Vec<usize>> {
        let swapped = |symbol: usize| {
            swaps
                .iter()
                .find(|&&(from, _)| from == symbol)
                .map_or(symbol, |&(_, to)| to)
        };
        // A symbol of the context or of a shortest string.
        let derived = |symbol: usize| -> Option<Vec<usize>> {
            Some(
                self.shortest
                    .get(symbol)?
                    .as_ref()?
                    .iter()
                    .map(|&symbol| swapped(symbol))
                    .collect(),
            )
        };
        let variant = |rule: usize| -> Option<Vec<usize>> {
            self.rules
                .rhs
                .get(rule)?
                .iter()
                .try_fold(Vec::new(), |mut string, &symbol| {
                    string.extend(derived(symbol)?);
                    Some(string)
                })
        };
        let body = self.body(rule, inner)?;
        let (mut steps, replaced) = match edit {
            Some(Edit::Sibling { depth, .. }) => (depth, None),
            Some(Edit::Context {
                depth,
                rule,
                at,
                unit,
            }) => (depth.checked_sub(1)?, Some((rule, at, unit))),
            Some(Edit::Operand { .. }) | None => (0, None),
        };
        let mut symbol = *self.rules.lhs.get(rule)?;
        let mut path = Vec::with_capacity(steps + 1);
        while steps > 0 {
            let (rule, at) = self.contexts.get(symbol)?.as_ref()?.step?;
            path.push((rule, at));
            symbol = *self.rules.lhs.get(rule)?;
            steps -= 1;
        }
        if let Some((rule, at, unit)) = replaced {
            if let Some(unit) = unit {
                if self.rules.rhs.get(unit)?.as_slice() != [symbol] {
                    return None;
                }
                path.push((unit, 0));
                symbol = *self.rules.lhs.get(unit)?;
            }
            if self.rules.rhs.get(rule)?.get(at) != Some(&symbol) {
                return None;
            }
            path.push((rule, at));
            symbol = *self.rules.lhs.get(rule)?;
        }
        let context = self.contexts.get(symbol)?.as_ref()?;
        // The symbol at `at` of the rule of the `depth`-th step of `path`.
        let sibling = |depth: usize, at: usize, symbol: usize| match edit {
            Some(Edit::Sibling {
                depth: edited,
                at: edited_at,
                rule,
            }) if (edited, edited_at) == (depth, at) => variant(rule),
            _ => derived(symbol),
        };
        let mut symbols = context
            .prefix
            .iter()
            .map(|&symbol| swapped(symbol))
            .collect::<Vec<_>>();
        for (depth, &(rule, at)) in path.iter().enumerate().rev() {
            for (before, &symbol) in self.rules.rhs.get(rule)?.get(..at)?.iter().enumerate() {
                symbols.extend(sibling(depth + 1, before, symbol)?);
            }
        }
        for (at, &symbol) in body.iter().enumerate() {
            match edit {
                Some(Edit::Operand { at: edited, rule }) if edited == at => {
                    symbols.extend(variant(rule)?);
                }
                // Not swapped, and `None` for a terminal without a text.
                _ if symbol < YYNTOKENS as usize => {
                    symbols.extend(self.shortest.get(symbol)?.as_ref()?);
                }
                _ => symbols.extend(derived(symbol)?),
            }
        }
        for (depth, &(rule, at)) in path.iter().enumerate() {
            let rhs = self.rules.rhs.get(rule)?;
            for (after, &symbol) in rhs.iter().enumerate().skip(at + 1) {
                symbols.extend(sibling(depth + 1, after, symbol)?);
            }
        }
        symbols.extend(context.suffix.iter().map(|&symbol| swapped(symbol)));
        Some(symbols)
    }

    /// The right side of `rule`, with the right side of the rule `inner` in place of the symbol
    /// at `at` for each `(at, inner)` of `inner` in turn, if that's its left side.
    fn body(&self, rule: usize, inner: &[(usize, usize)]) -> Option<Vec<usize>> {
        let mut body = self.rules.rhs.get(rule)?.clone();
        for &(at, inner) in inner {
            if self.rules.lhs.get(inner) != body.get(at) {
                return None;
            }
            body.splice(at..=at, self.rules.rhs.get(inner)?.iter().copied());
        }
        Some(body)
    }

    /// The [`Edit`]s of the sentence of `rule` and `inner`, the nearest to the rule first: the
    /// operands of its right side, then at each step of its context up to [`CONTEXT_DEPTH_MAX`]
    /// the other places of the step's nonterminal and the other rules of the step's siblings.
    fn edits(&self, rule: usize, inner: &[(usize, usize)]) -> Vec<Edit> {
        let mut edits = Vec::new();
        let variants = |symbol: usize| self.variants.get(symbol).into_iter().flatten().copied();
        for (at, &symbol) in self.body(rule, inner).iter().flatten().enumerate() {
            edits.extend(variants(symbol).map(|rule| Edit::Operand { at, rule }));
        }
        let Some(mut symbol) = self.rules.lhs.get(rule).copied() else {
            return edits;
        };
        for depth in 1..=CONTEXT_DEPTH_MAX {
            let Some(context) = self.contexts.get(symbol).and_then(Option::as_ref) else {
                break;
            };
            edits.extend(
                self.other_places(symbol, depth)
                    .into_iter()
                    .take(CONTEXTS_PER_STEP_MAX),
            );
            let Some((step, step_at)) = context.step else {
                break;
            };
            for (at, &symbol) in self.rules.rhs.get(step).into_iter().flatten().enumerate() {
                if at != step_at {
                    edits.extend(variants(symbol).map(|rule| Edit::Sibling { depth, at, rule }));
                }
            }
            let Some(&lhs) = self.rules.lhs.get(step) else {
                break;
            };
            symbol = lhs;
        }
        edits
    }

    /// The places of `symbol` other than the step of its shortest context, as
    /// [`Edit::Context`]s at `depth`: the rules with `symbol` on their right side, without those
    /// of [`AVOIDED_IN_SHORTEST`], the shortest context first, ties in the order of the rules.
    fn other_places(&self, symbol: usize, depth: usize) -> Vec<Edit> {
        let Some(context) = self.contexts.get(symbol).and_then(Option::as_ref) else {
            return Vec::new();
        };
        let mut places = self
            .rules
            .uses
            .get(symbol)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&(rule, at)| {
                Some((rule, at)) != context.step && !self.rules.avoided.contains(&rule)
            })
            .filter_map(|(rule, at)| {
                let context = self.contexts.get(*self.rules.lhs.get(rule)?)?.as_ref()?;
                let siblings = self.rules.rhs.get(rule)?.iter().enumerate();
                let len = siblings.filter(|&(sibling, _)| sibling != at).try_fold(
                    context.prefix.len() + context.suffix.len(),
                    |len, (_, &symbol)| Some(len + self.shortest.get(symbol)?.as_ref()?.len()),
                )?;
                Some((
                    len,
                    Edit::Context {
                        depth,
                        rule,
                        at,
                        unit: None,
                    },
                ))
            })
            .collect::<Vec<_>>();
        places.sort_by_key(|&(len, _)| len);
        places.into_iter().map(|(_, edit)| edit).collect()
    }

    /// The sentences of `rule`s with the positions and the rules put in of
    /// [`Derivations::sentence`], with each place of [`LrParser::nested_pair_sentences`] as an
    /// [`Edit::Context`]: the [`Derivations::statement_places`] of the statement the shortest
    /// context of the rule's left side goes through, if it's at most [`STATEMENT_STEPS_MAX`] steps
    /// out.
    fn nested<'a>(
        &'a self,
        rules: impl Iterator<Item = (usize, Vec<(usize, usize)>)> + 'a,
    ) -> impl Iterator<Item = (usize, Vec<(usize, usize)>, Option<Edit>)> + 'a {
        let stmt = Rules::symbol("stmt");
        rules.flat_map(move |(rule, inner)| {
            let places = self
                .rules
                .lhs
                .get(rule)
                .zip(stmt)
                .and_then(|(&lhs, stmt)| self.statement(lhs, stmt))
                .map(|(statement, steps)| self.statement_places(statement, steps + 1))
                .unwrap_or_default();
            places
                .into_iter()
                .map(move |place| (rule, inner.clone(), Some(place)))
        })
    }

    /// The places of `statement` other than its own, as [`Edit::Context`]s at `depth`, at most
    /// [`PLACES_PER_STATEMENT_MAX`]: those of [`Derivations::other_places`], and for each of them
    /// that is a rule with `statement` alone on its right side, like `PreparableStmt: SelectStmt`
    /// after `PREPARE a AS`, the other places of its left side, like `COPY (...) TO` and a CTE.
    fn statement_places(&self, statement: usize, depth: usize) -> Vec<Edit> {
        let mut places = self.other_places(statement, depth);
        let units = places.iter().filter_map(|&place| match place {
            Edit::Context { rule, .. }
                if self.rules.rhs.get(rule).map(Vec::as_slice) == Some(&[statement]) =>
            {
                Some(rule)
            }
            _ => None,
        });
        let through_units = units
            .flat_map(|unit| {
                let lhs = self.rules.lhs.get(unit).copied();
                lhs.map(|lhs| self.other_places(lhs, depth))
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |place| match place {
                        Edit::Context {
                            depth, rule, at, ..
                        } => Edit::Context {
                            depth,
                            rule,
                            at,
                            unit: Some(unit),
                        },
                        other => other,
                    })
            })
            .collect::<Vec<_>>();
        places.extend(through_units);
        if places.len() > PLACES_PER_STATEMENT_MAX {
            tracing::warn!(
                "rule_sentences: a statement in over {PLACES_PER_STATEMENT_MAX} places, the rules \
                 are misread"
            );
            places.truncate(PLACES_PER_STATEMENT_MAX);
        }
        places
    }

    /// The optional clauses that end the symbol before the symbol of the last of `inner` in the
    /// sentence of `rule`, each as the rules put in after `inner`, at most
    /// [`ENDINGS_PER_PAIR_MAX`]: going down from that symbol into the rule of its shortest string,
    /// and on into the last nonterminal whose shortest string isn't empty, at most
    /// [`ENDING_STEPS_MAX`] times, each other rule of a nonterminal whose shortest string is empty
    /// at the end, until a terminal. Like `SEARCH` and `CYCLE` at the end of a `WITH` clause
    /// before a query in parentheses (#1767), where the pair has the shortest `WITH` clause. The
    /// optional clauses of the pair's own rule are its siblings, which a pair leaves out.
    ///
    /// Only if the text from the symbol on starts with a `(`: what comes before it decides whether
    /// the splitter reads it as a list or a query (#1767, #1796). Before any symbol, the optional
    /// clauses of each SELECT would be 2,900 more sentences.
    fn endings(&self, rule: usize, inner: &[(usize, usize)]) -> Vec<Vec<(usize, usize)>> {
        let mut endings = Vec::new();
        let Some((body, &(at, _))) = self.body(rule, inner).zip(inner.last()) else {
            return endings;
        };
        let first = body
            .get(at..)
            .into_iter()
            .flatten()
            .flat_map(|&symbol| self.shortest.get(symbol).into_iter().flatten().flatten())
            .next();
        if first.is_none_or(|&first| Some(first) != Rules::symbol("'('")) {
            return endings;
        }
        let mut before = body.get(..at).unwrap_or_default().to_vec();
        let mut down = Vec::new();
        let mut end = before.len();
        while let Some(last) = end.checked_sub(1) {
            let Some(&symbol) = before.get(last) else {
                break;
            };
            end = last;
            if symbol < YYNTOKENS as usize {
                break;
            }
            let Some(shortest) = self.shortest.get(symbol).and_then(Option::as_ref) else {
                break;
            };
            if shortest.is_empty() {
                if !down.is_empty() {
                    for &variant in self.variants.get(symbol).into_iter().flatten() {
                        let mut ending = down.clone();
                        ending.push((last, variant));
                        endings.push(ending);
                    }
                }
                if endings.len() >= ENDINGS_PER_PAIR_MAX {
                    tracing::debug!(
                        "rule_sentences: {} endings of {}, keeping {ENDINGS_PER_PAIR_MAX}",
                        endings.len(),
                        self.rules.describe(rule)
                    );
                    endings.truncate(ENDINGS_PER_PAIR_MAX);
                    break;
                }
                continue;
            }
            if down.len() >= ENDING_STEPS_MAX {
                break;
            }
            let Some(rule) = self.shortest_rule(symbol) else {
                break;
            };
            let rhs = self.rules.rhs.get(rule).map_or(&[][..], Vec::as_slice);
            before.splice(last..=last, rhs.iter().copied());
            down.push((last, rule));
            end = last + rhs.len();
        }
        endings
    }

    /// The rule of `symbol` that derives its shortest string, the first if there are several.
    fn shortest_rule(&self, symbol: usize) -> Option<usize> {
        let shortest = self.shortest.get(symbol)?.as_ref()?;
        self.rules
            .of
            .get(symbol)?
            .iter()
            .copied()
            .filter(|rule| !self.rules.avoided.contains(rule))
            .find(|&rule| {
                let string = self.rules.rhs.get(rule).into_iter().flatten().try_fold(
                    Vec::new(),
                    |mut string, &symbol| {
                        string.extend(self.shortest.get(symbol)?.as_ref()?);
                        Some(string)
                    },
                );
                string.as_ref() == Some(shortest)
            })
    }

    /// Each pair of [`Derivations::pairs`] whose second rule is a unit rule `A: B` or a rule of a
    /// left-recursive list `A: A ',' B`, not one of [`KEYWORD_LISTS_AVOIDED`], with `B` derived by
    /// each of its [`Derivations::variants`], those of [`LrParser::rule_chain_sentences`], with the
    /// positions and the rules put in of [`Derivations::sentence`].
    fn chains(&self) -> impl Iterator<Item = (usize, Vec<(usize, usize)>)> + '_ {
        self.pairs()
            .filter_map(|(rule, at, inner)| {
                let list = *self.rules.lhs.get(inner)?;
                let rhs = self.rules.rhs.get(inner)?;
                let avoided = YYTNAME
                    .get(list)
                    .is_some_and(|name| KEYWORD_LISTS_AVOIDED.contains(name));
                // The position of `B`, or of the symbols after `A` in a list.
                let first = match rhs.as_slice() {
                    [_] => 0,
                    [head, rest @ ..] if *head == list && !rest.contains(&list) && !avoided => 1,
                    _ => return None,
                };
                Some((rule, at, inner, rhs, first))
            })
            .flat_map(move |(rule, at, inner, rhs, first)| {
                rhs.iter()
                    .enumerate()
                    .skip(first)
                    .flat_map(move |(position, &symbol)| {
                        self.variants
                            .get(symbol)
                            .into_iter()
                            .flatten()
                            .map(move |&variant| {
                                (rule, vec![(at, inner), (at + position, variant)])
                            })
                    })
            })
    }

    /// The statement that the shortest context of `symbol` goes through, the symbol of a rule
    /// `stmt: statement`, and how many steps out it is, if at most [`STATEMENT_STEPS_MAX`].
    fn statement(&self, symbol: usize, stmt: usize) -> Option<(usize, usize)> {
        let mut symbol = symbol;
        for steps in 0..=STATEMENT_STEPS_MAX {
            let (rule, _) = self.contexts.get(symbol)?.as_ref()?.step?;
            let lhs = *self.rules.lhs.get(rule)?;
            if lhs == stmt {
                return Some((symbol, steps));
            }
            symbol = lhs;
        }
        None
    }

    /// Each rule with the position of a nonterminal on its right side and a rule of that
    /// nonterminal, the pairs of [`LrParser::rule_pair_sentences`].
    pub(super) fn pairs(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        (2..self.rules.lhs.len()).flat_map(move |rule| {
            self.rules
                .rhs
                .get(rule)
                .into_iter()
                .flatten()
                .enumerate()
                .flat_map(move |(at, &symbol)| {
                    self.rules
                        .of
                        .get(symbol)
                        .into_iter()
                        .flatten()
                        .map(move |&inner| (rule, at, inner))
                })
        })
    }

    /// Each rule of a left-recursive list with a rule of the list at its first position and a
    /// rule of a nonterminal on the right side of that one, if all of the nonterminal's rules are
    /// only keywords, other than the rule of its shortest string: those of
    /// [`LrParser::keyword_list_sentences`], with the positions and the rules put in of
    /// [`Derivations::sentence`].
    fn keyword_lists(&self) -> impl Iterator<Item = (usize, Vec<(usize, usize)>)> + '_ {
        let of = |symbol: usize| self.rules.of.get(symbol).into_iter().flatten().copied();
        (2..self.rules.lhs.len())
            .filter_map(move |rule| {
                let list = *self.rules.lhs.get(rule)?;
                let avoided = YYTNAME
                    .get(list)
                    .is_some_and(|name| KEYWORD_LISTS_AVOIDED.contains(name));
                (self.rules.rhs.get(rule)?.first() == Some(&list) && !avoided)
                    .then_some((rule, list))
            })
            .flat_map(move |(rule, list)| of(list).map(move |inner| (rule, inner)))
            .flat_map(move |(rule, inner)| {
                let rhs = self.rules.rhs.get(inner).into_iter().flatten().enumerate();
                rhs.flat_map(move |(at, &symbol)| {
                    let keywords = of(symbol).all(|option| self.rules.is_keywords(option));
                    of(symbol)
                        .filter(move |&option| {
                            keywords
                                && self.rules.rhs.get(option)
                                    != self.shortest.get(symbol).and_then(Option::as_ref)
                        })
                        .take(KEYWORD_RULES_PER_SYMBOL_MAX)
                        .map(move |option| (rule, vec![(0, inner), (at, option)]))
                })
            })
    }

    /// A pair of [`Derivations::pairs`], like `any_name: ColId attrs in CommentStmt: COMMENT ON
    /// CONSTRAINT name ON any_name IS comment_text`.
    pub(super) fn describe_pair(&self, rule: usize, at: usize, inner: usize) -> String {
        self.describe_inner(rule, &[(at, inner)])
    }

    /// `rule` with the rules put in of [`Derivations::sentence`], the last first, like a pair of
    /// [`Derivations::describe_pair`].
    fn describe_inner(&self, rule: usize, inner: &[(usize, usize)]) -> String {
        inner
            .iter()
            .rev()
            .map(|&(at, inner)| format!("{} at {at} of ", self.rules.describe(inner)))
            .chain(std::iter::once(self.rules.describe(rule)))
            .collect()
    }
}

impl Rules {
    /// The rules of `yyr1`, `yyprhs` and `yyrhs`. Rule 0 is unused and rule 1 is Bison's
    /// `$accept: parse_toplevel $end`.
    fn read() -> Self {
        let rules = YYNRULES as usize + 1;
        let mut lhs = Vec::with_capacity(rules);
        let mut rhs = Vec::with_capacity(rules);
        let mut of = vec![Vec::new(); YYTNAME.len()];
        let mut uses = vec![Vec::new(); YYTNAME.len()];
        for rule in 0..rules {
            let left = YYR1.get(rule).map_or(0, |&symbol| usize::from(symbol));
            let start = YYPRHS.get(rule).map_or(0, |&start| usize::from(start));
            let right = YYRHS
                .get(start..)
                .unwrap_or_default()
                .iter()
                .map_while(|&symbol| usize::try_from(symbol).ok())
                .take(YYR2.get(rule).map_or(0, |&len| usize::from(len)))
                .collect::<Vec<_>>();
            if rule > 0
                && let Some(rules) = of.get_mut(left)
            {
                rules.push(rule);
            }
            if rule > 1 {
                for (at, &symbol) in right.iter().enumerate() {
                    if let Some(places) = uses.get_mut(symbol) {
                        places.push((rule, at));
                    }
                }
            }
            lhs.push(left);
            rhs.push(right);
        }
        let mut rules = Self {
            lhs,
            rhs,
            of,
            uses,
            avoided: Vec::new(),
        };
        rules.avoided = (2..rules.lhs.len())
            .filter(|&rule| AVOIDED_IN_SHORTEST.contains(&rules.describe(rule).as_str()))
            .collect();
        rules
    }

    /// The number of the symbol named `name` in `gram.y`, like `PARAM`.
    fn symbol(name: &str) -> Option<usize> {
        YYTNAME.iter().position(|&symbol| symbol == name)
    }

    /// Whether the right side of `rule` is keywords, at least one.
    fn is_keywords(&self, rule: usize) -> bool {
        self.rhs.get(rule).is_some_and(|rhs| {
            !rhs.is_empty()
                && rhs.iter().all(|&symbol| {
                    Self::terminal_text(symbol).is_some_and(|text| {
                        !matches!(text, "IDENT" | "SCONST")
                            && text
                                .bytes()
                                .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
                    })
                })
        })
    }

    /// The text of the terminal `symbol`, if it has one: see [`LrParser::rule_sentences`] for the
    /// literals, and a keyword's name without Bison's `_P` or `_LA` suffix, which
    /// `base_yylex` gives the `_LA` token before the tokens of the rule that has it. An
    /// identifier or a string is `IDENT` or `SCONST`, which [`Rules::render`] replaces.
    fn terminal_text(symbol: usize) -> Option<&'static str> {
        if symbol >= YYNTOKENS as usize {
            return None;
        }
        let name = *YYTNAME.get(symbol)?;
        let text = match name {
            "FCONST" => "1.5",
            "BCONST" => "b'1'",
            "XCONST" => "x'1f'",
            "Op" => "||",
            "ICONST" => "1",
            "PARAM" => "$1",
            "TYPECAST" => "::",
            "DOT_DOT" => "..",
            "COLON_EQUALS" => ":=",
            "EQUALS_GREATER" => "=>",
            "LESS_EQUALS" => "<=",
            "GREATER_EQUALS" => ">=",
            "NOT_EQUALS" => "<>",
            "IDENT" | "SCONST" => name,
            "$end" | "error" | "$undefined" | "UIDENT" | "USCONST" | "SQL_COMMENT"
            | "C_COMMENT" => return None,
            _ if name.starts_with("MODE_") => return None,
            _ => {
                if let Some(punctuation) = name.strip_prefix('\'') {
                    return punctuation.strip_suffix('\'');
                }
                name.strip_suffix("_P")
                    .or_else(|| name.strip_suffix("_LA"))
                    .unwrap_or(name)
            }
        };
        Some(text)
    }

    /// The shortest string of terminals each symbol derives, if it derives one, by Knuth's
    /// generalization of Dijkstra's algorithm: each round settles the nonterminal with the
    /// shortest string over the rules whose right side is settled, so every round settles one and
    /// the derivations are well-founded.
    fn shortest_strings(&self) -> Vec<Option<Vec<usize>>> {
        let mut shortest: Vec<Option<Vec<usize>>> = (0..YYTNAME.len())
            .map(|symbol| Self::terminal_text(symbol).map(|_| vec![symbol]))
            .collect();
        let rounds_max = YYTNAME.len();
        for _ in 0..rounds_max {
            let mut best: Option<(usize, usize)> = None;
            for rule in 2..self.lhs.len() {
                let (Some(&lhs), Some(rhs)) = (self.lhs.get(rule), self.rhs.get(rule)) else {
                    continue;
                };
                if self.avoided.contains(&rule) {
                    continue;
                }
                if !matches!(shortest.get(lhs), Some(None)) {
                    continue;
                }
                let len = rhs.iter().try_fold(0, |len, &symbol| {
                    Some(len + shortest.get(symbol)?.as_ref()?.len())
                });
                if let Some(len) = len
                    && best.is_none_or(|(best, _)| len < best)
                {
                    best = Some((len, rule));
                }
            }
            let Some((len, rule)) = best else {
                return shortest;
            };
            if len > SENTENCE_TOKENS_MAX {
                tracing::warn!(
                    "rule_sentences: a shortest string of over {SENTENCE_TOKENS_MAX} tokens, the \
                     rules are misread"
                );
                return shortest;
            }
            let string = self.rhs.get(rule).into_iter().flatten().fold(
                Vec::with_capacity(len),
                |mut string, &symbol| {
                    string.extend(shortest.get(symbol).into_iter().flatten().flatten());
                    string
                },
            );
            if let Some(slot) = self.lhs.get(rule).and_then(|&lhs| shortest.get_mut(lhs)) {
                *slot = Some(string);
            }
        }
        tracing::warn!("rule_sentences: no fixpoint after {rounds_max} rounds");
        shortest
    }

    /// The shortest context of each nonterminal from the start symbol, the terminals before it
    /// and after it, if it has one, by Dijkstra's algorithm: the context of a symbol on the right
    /// side of a rule is the context of the rule's left side and the shortest strings of the
    /// rest of its right side. The rules of [`AVOIDED_IN_SHORTEST`] give no context.
    fn shortest_contexts(&self, shortest: &[Option<Vec<usize>>]) -> Vec<Option<Context>> {
        let mut contexts: Vec<Option<Context>> = vec![None; YYTNAME.len()];
        let mut settled = vec![false; YYTNAME.len()];
        // `$accept: parse_toplevel $end`.
        if let Some(start) = self
            .rhs
            .get(1)
            .and_then(|rhs| rhs.first())
            .and_then(|&start| contexts.get_mut(start))
        {
            *start = Some(Context {
                prefix: Vec::new(),
                suffix: Vec::new(),
                step: None,
            });
        }
        let len = |context: &Context| context.prefix.len() + context.suffix.len();
        let string = |symbols: &[usize]| -> Option<Vec<usize>> {
            symbols.iter().try_fold(Vec::new(), |mut string, &symbol| {
                string.extend(shortest.get(symbol)?.as_ref()?);
                Some(string)
            })
        };
        let rounds_max = YYTNAME.len();
        for _ in 0..rounds_max {
            let Some(symbol) = (0..contexts.len())
                .filter(|&symbol| !settled.get(symbol).copied().unwrap_or(true))
                .filter_map(|symbol| Some((symbol, len(contexts.get(symbol)?.as_ref()?))))
                .min_by_key(|&(_, len)| len)
                .map(|(symbol, _)| symbol)
            else {
                return contexts;
            };
            if let Some(settled) = settled.get_mut(symbol) {
                *settled = true;
            }
            let Some(Context { prefix, suffix, .. }) = contexts.get(symbol).cloned().flatten()
            else {
                continue;
            };
            for &rule in self.of.get(symbol).into_iter().flatten() {
                if self.avoided.contains(&rule) {
                    continue;
                }
                let rhs = self.rhs.get(rule).map_or(&[][..], Vec::as_slice);
                for (at, &inner) in rhs.iter().enumerate() {
                    if inner < YYNTOKENS as usize || settled.get(inner).copied().unwrap_or(true) {
                        continue;
                    }
                    let (Some(before), Some(after)) = (
                        rhs.get(..at).and_then(string),
                        rhs.get(at + 1..).and_then(string),
                    ) else {
                        continue;
                    };
                    let candidate = Context {
                        prefix: [prefix.as_slice(), &before].concat(),
                        suffix: [after.as_slice(), &suffix].concat(),
                        step: Some((rule, at)),
                    };
                    if len(&candidate) > SENTENCE_TOKENS_MAX {
                        continue;
                    }
                    if let Some(context) = contexts.get_mut(inner)
                        && context
                            .as_ref()
                            .is_none_or(|context| len(&candidate) < len(context))
                    {
                        *context = Some(candidate);
                    }
                }
            }
        }
        tracing::warn!("rule_sentences: no fixpoint after {rounds_max} rounds");
        contexts
    }

    /// The rules of each nonterminal other than the one of its shortest string, those of
    /// [`AVOIDED_IN_SHORTEST`] and those with the same string, by the length of their string and
    /// then in the order of the rules, at most [`VARIANTS_PER_SYMBOL_MAX`].
    fn variants(&self, shortest: &[Option<Vec<usize>>]) -> Vec<Vec<usize>> {
        let string = |rule: usize| -> Option<Vec<usize>> {
            self.rhs
                .get(rule)?
                .iter()
                .try_fold(Vec::new(), |mut string, &symbol| {
                    string.extend(shortest.get(symbol)?.as_ref()?);
                    Some(string)
                })
        };
        (0..YYTNAME.len())
            .map(|symbol| {
                let mut variants = self
                    .of
                    .get(symbol)
                    .into_iter()
                    .flatten()
                    .filter(|&rule| !self.avoided.contains(rule))
                    .filter_map(|&rule| Some((string(rule)?, rule)))
                    .filter(|(string, _)| {
                        shortest.get(symbol).and_then(Option::as_ref) != Some(string)
                    })
                    .collect::<Vec<_>>();
                variants.sort_by_key(|(string, _)| string.len());
                variants
                    .into_iter()
                    .take(VARIANTS_PER_SYMBOL_MAX)
                    .map(|(_, rule)| rule)
                    .collect()
            })
            .collect()
    }

    /// `rule` as `gram.y` writes it, like `set_statistics_value: DEFAULT`.
    pub(super) fn describe(&self, rule: usize) -> String {
        let (lhs, rhs) = self.sides(rule);
        format!("{lhs}: {rhs}")
    }

    /// The left side of `rule` and its right side as `gram.y` writes it, like `/* empty */`.
    pub(super) fn sides(&self, rule: usize) -> (&'static str, String) {
        let name = |symbol: usize| YYTNAME.get(symbol).copied().unwrap_or("?");
        let lhs = self.lhs.get(rule).map_or("?", |&lhs| name(lhs));
        let rhs = self
            .rhs
            .get(rule)
            .into_iter()
            .flatten()
            .map(|&symbol| name(symbol))
            .collect::<Vec<_>>();
        if rhs.is_empty() {
            (lhs, "/* empty */".to_owned())
        } else {
            (lhs, rhs.join(" "))
        }
    }

    /// The text of the terminals `symbols`, separated by spaces, with the n-th identifier and
    /// string taken from `identifiers` and [`STRINGS`] round robin.
    fn render(symbols: &[usize], identifiers: &[&'static str]) -> String {
        let (mut identifiers, mut strings) = (identifiers.iter().cycle(), STRINGS.iter().cycle());
        symbols
            .iter()
            .filter_map(|&symbol| match Self::terminal_text(symbol)? {
                "IDENT" => identifiers.next().copied(),
                "SCONST" => strings.next().copied(),
                text => Some(text),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_terminal_text_scans_to_its_terminal() {
        let rules = Rules::read();
        let mut used = rules.rhs.iter().flatten().copied().collect::<Vec<_>>();
        used.sort_unstable();
        used.dedup();
        for symbol in used
            .into_iter()
            .filter(|&symbol| symbol < YYNTOKENS as usize)
        {
            let Some(text) = Rules::terminal_text(symbol) else {
                continue;
            };
            let name = YYTNAME.get(symbol).copied().unwrap_or_default();
            let sql = Rules::render(&[symbol], IDENTIFIERS);
            let tokens = LrParser::tokens(&sql).unwrap_or_default();
            let scanned = tokens
                .iter()
                .map(|&(token, _)| LrParser::symbol(token))
                .collect::<Vec<_>>();
            // `base_yylex` gives the `_LA` token only before the tokens of the rule that has it.
            assert!(
                scanned == [symbol as i32] || (name.ends_with("_LA") && scanned.len() == 1),
                "{name} as {text:?} scans to {scanned:?}"
            );
        }
    }

    #[test]
    fn a_sentence_per_rule() {
        let sentences = LrParser::rule_sentences();
        let statistics = sentences
            .iter()
            .find(|sentence| sentence.rule == "set_statistics_value: DEFAULT")
            .map(|sentence| sentence.sql.as_str());
        assert_eq!(
            statistics,
            Some("ALTER STATISTICS a SET STATISTICS DEFAULT")
        );
    }

    /// `ALL` in the list before `EXCLUDING`, which a pair doesn't reach.
    #[test]
    fn a_keyword_option_two_levels_down() {
        let rule = "TableLikeOption: ALL at 2 of TableLikeOptionList: TableLikeOptionList INCLUDING \
                    TableLikeOption at 0 of TableLikeOptionList: TableLikeOptionList EXCLUDING \
                    TableLikeOption";
        let sentence = LrParser::keyword_list_sentences()
            .into_iter()
            .find(|sentence| sentence.rule == rule)
            .map(|sentence| sentence.sql);
        assert_eq!(
            sentence.as_deref(),
            Some("CREATE TABLE a ( LIKE \"MixedCase\" INCLUDING ALL EXCLUDING COMMENTS )")
        );
    }

    /// The query after a WITH clause in parentheses in a view, which the splitter took the
    /// statement after for (#1767): its shortest context is a SELECT on its own.
    #[test]
    fn a_pair_inside_each_statement_that_takes_it() {
        let rule = "select_clause: select_with_parens at 1 of select_no_parens: with_clause \
                    select_clause in ViewStmt: CREATE OptTemp VIEW qualified_name opt_column_list \
                    opt_reloptions AS SelectStmt opt_check_option at 7";
        let sentence = LrParser::nested_pair_sentences()
            .into_iter()
            .find(|sentence| sentence.rule == rule)
            .map(|sentence| sentence.sql);
        assert_eq!(
            sentence.as_deref(),
            Some("CREATE VIEW a AS WITH \"MixedCase\" AS ( SELECT ) ( SELECT )")
        );
    }

    /// `TABLE a` as the SELECT in parentheses after `EXPLAIN`, which the splitter took for its
    /// options (#1796): the pairs put only the shortest SELECT in the parentheses.
    #[test]
    fn a_chain_of_three_rules_in_another_statement() {
        let rule = "simple_select: TABLE relation_expr at 1 of select_no_parens: simple_select at 1 \
                    of select_with_parens: '(' select_no_parens ')' in ExplainableStmt: \
                    SelectStmt at 0";
        let sentence = LrParser::rule_chain_sentences()
            .into_iter()
            .find(|sentence| sentence.rule == rule)
            .map(|sentence| sentence.sql);
        assert_eq!(sentence.as_deref(), Some("EXPLAIN ( TABLE a )"));
    }

    /// `.*` after the target of `UPDATE a SET`, which the printer dropped the `.` of: the pairs
    /// derive the item of `opt_indirection` to its shortest string, a field.
    #[test]
    fn a_chain_of_three_rules_through_a_list() {
        let rule = "indirection_el: '.' '*' at 2 of opt_indirection: opt_indirection \
                    indirection_el at 1 of set_target: ColId opt_indirection";
        let sentence = LrParser::rule_chain_sentences()
            .into_iter()
            .find(|sentence| sentence.rule == rule)
            .map(|sentence| sentence.sql);
        assert_eq!(
            sentence.as_deref(),
            Some("UPDATE a SET \"MixedCase\" . * = $1")
        );
    }

    /// A SELECT where `PreparableStmt: SelectStmt` puts it, in `COPY (...) TO`, which the pairs
    /// put only after `PREPARE a AS`.
    #[test]
    fn a_pair_inside_the_places_of_a_unit_rule() {
        let rule = "select_clause: select_with_parens at 1 of select_no_parens: with_clause \
                    select_clause in PreparableStmt: SelectStmt in CopyStmt: COPY '(' \
                    PreparableStmt ')' TO opt_program copy_file_name opt_with copy_options at 2";
        let sentence = LrParser::nested_pair_sentences()
            .into_iter()
            .find(|sentence| sentence.rule == rule)
            .map(|sentence| sentence.sql);
        assert_eq!(
            sentence.as_deref(),
            Some("COPY ( WITH a AS ( SELECT ) ( SELECT ) ) TO STDIN")
        );
    }

    /// The SEARCH variant of #1767: the clause that ends the `WITH` clause before the query in
    /// parentheses, in a view.
    #[test]
    fn a_pair_after_a_clause_that_ends_the_symbol_before_it() {
        let sql = "CREATE VIEW a AS WITH \"MixedCase\" AS ( SELECT ) SEARCH DEPTH FIRST BY \
                   \"a\"\"b\" SET a ( SELECT )";
        let rule = LrParser::nested_pair_sentences()
            .into_iter()
            .find(|sentence| sentence.sql == sql)
            .map(|sentence| sentence.rule);
        assert!(
            rule.is_some_and(|rule| rule.starts_with(
                "opt_search_clause: SEARCH DEPTH FIRST_P BY columnList SET ColId at 8 of"
            )),
            "no sentence {sql}"
        );
    }

    /// Each kind of [`Edit`] on a sentence that an action of `gram.y` rejects as derived.
    #[test]
    fn an_edit_where_an_action_rejects_the_sentence() {
        let sentences = LrParser::rule_sentences();
        let sql = |rule: &str| {
            sentences
                .iter()
                .find(|sentence| sentence.rule == rule)
                .map(|sentence| sentence.sql.as_str())
        };
        assert_eq!(
            sql("frame_bound: a_expr FOLLOWING"),
            Some("SELECT WINDOW a AS ( RANGE BETWEEN UNBOUNDED PRECEDING AND $1 FOLLOWING )")
        );
        assert_eq!(
            sql("limit_clause: FETCH first_or_next row_or_rows WITH TIES"),
            Some("SELECT ORDER BY $1 FETCH FIRST ROW WITH TIES")
        );
        assert_eq!(
            sql("PartitionBoundSpec: FOR VALUES WITH '(' hash_partbound ')'"),
            Some(
                "CREATE TABLE \"modulus\" PARTITION OF \"remainder\" FOR VALUES WITH ( \"modulus\" 1 \
                 , \"remainder\" 1 )"
            )
        );
    }
}
