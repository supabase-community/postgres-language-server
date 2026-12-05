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

/// The rules that a shortest string doesn't use, though they are among the shortest: `DEFAULT` as
/// an expression, which parse analysis rejects outside an INSERT's values and an UPDATE's SET, so
/// a sentence with it as an operand isn't a statement Postgres runs. Their own sentences use them.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L309
const AVOIDED_IN_SHORTEST: &[&str] = &["a_expr: DEFAULT"];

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
}

/// The rules with the shortest string each symbol derives and the shortest context of each
/// nonterminal, from which [`Derivations::sentence`] builds the sentences.
pub(super) struct Derivations {
    pub(super) rules: Rules,
    shortest: Vec<Option<Vec<usize>>>,
    contexts: Vec<Option<(Vec<usize>, Vec<usize>)>>,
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
    /// need quotes and of strings. The rules of the modes for PL/pgSQL expressions and type names
    /// derive no text: their first token comes from `raw_parser`, not from the text.
    ///
    /// Cost: about rules × nonterminals steps for the shortest strings, under a second in debug.
    pub fn rule_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        (2..derivations.rules.lhs.len())
            .filter_map(|rule| {
                Some(RuleSentence {
                    rule: derivations.rules.describe(rule),
                    sql: Rules::render(&derivations.sentence(rule, None)?),
                })
            })
            .collect()
    }

    /// One sentence per pair of a rule and a rule of a nonterminal on its right side, like
    /// [`LrParser::rule_sentences`] but with that nonterminal derived by the second rule: a
    /// qualified name in `COMMENT ON CONSTRAINT a ON any_name`, or a list of two items where the
    /// shortest has one. About 8 times as many as [`LrParser::rule_sentences`].
    pub fn rule_pair_sentences() -> Vec<RuleSentence> {
        let derivations = Derivations::new();
        derivations
            .pairs()
            .filter_map(|(rule, at, inner)| {
                Some(RuleSentence {
                    rule: derivations.describe_pair(rule, at, inner),
                    sql: Rules::render(&derivations.sentence(rule, Some((at, inner)))?),
                })
            })
            .collect()
    }
}

impl Derivations {
    pub(super) fn new() -> Self {
        let rules = Rules::read();
        let shortest = rules.shortest_strings();
        let contexts = rules.shortest_contexts(&shortest);
        Self {
            rules,
            shortest,
            contexts,
        }
    }

    /// The terminals of a sentence whose derivation uses `rule`: its left side in its shortest
    /// context, with each symbol of its right side derived to its shortest string, or, with
    /// `inner` as `(at, inner)`, the symbol at `at` derived by the rule `inner` instead. `None` if
    /// there's no such sentence.
    pub(super) fn sentence(
        &self,
        rule: usize,
        inner: Option<(usize, usize)>,
    ) -> Option<Vec<usize>> {
        let (prefix, suffix) = self.contexts.get(*self.rules.lhs.get(rule)?)?.as_ref()?;
        let mut symbols = prefix.clone();
        for (at, &symbol) in self.rules.rhs.get(rule)?.iter().enumerate() {
            match inner {
                Some((inner_at, inner)) if inner_at == at => {
                    if self.rules.lhs.get(inner) != Some(&symbol) {
                        return None;
                    }
                    for &symbol in self.rules.rhs.get(inner)? {
                        symbols.extend(self.shortest.get(symbol)?.as_ref()?);
                    }
                }
                _ => symbols.extend(self.shortest.get(symbol)?.as_ref()?),
            }
        }
        symbols.extend(suffix);
        Some(symbols)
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

    /// A pair of [`Derivations::pairs`], like `any_name: ColId attrs in CommentStmt: COMMENT ON
    /// CONSTRAINT name ON any_name IS comment_text`.
    pub(super) fn describe_pair(&self, rule: usize, at: usize, inner: usize) -> String {
        format!(
            "{} at {at} of {}",
            self.rules.describe(inner),
            self.rules.describe(rule)
        )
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
            lhs.push(left);
            rhs.push(right);
        }
        Self { lhs, rhs, of }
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
        let avoided = (2..self.lhs.len())
            .filter(|&rule| AVOIDED_IN_SHORTEST.contains(&self.describe(rule).as_str()))
            .collect::<Vec<_>>();
        let rounds_max = YYTNAME.len();
        for _ in 0..rounds_max {
            let mut best: Option<(usize, usize)> = None;
            for rule in 2..self.lhs.len() {
                let (Some(&lhs), Some(rhs)) = (self.lhs.get(rule), self.rhs.get(rule)) else {
                    continue;
                };
                if avoided.contains(&rule) {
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
    /// rest of its right side.
    fn shortest_contexts(
        &self,
        shortest: &[Option<Vec<usize>>],
    ) -> Vec<Option<(Vec<usize>, Vec<usize>)>> {
        let mut contexts: Vec<Option<(Vec<usize>, Vec<usize>)>> = vec![None; YYTNAME.len()];
        let mut settled = vec![false; YYTNAME.len()];
        // `$accept: parse_toplevel $end`.
        if let Some(start) = self
            .rhs
            .get(1)
            .and_then(|rhs| rhs.first())
            .and_then(|&start| contexts.get_mut(start))
        {
            *start = Some((Vec::new(), Vec::new()));
        }
        let len = |context: &(Vec<usize>, Vec<usize>)| context.0.len() + context.1.len();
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
            let Some((prefix, suffix)) = contexts.get(symbol).cloned().flatten() else {
                continue;
            };
            for &rule in self.of.get(symbol).into_iter().flatten() {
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
                    let candidate = (
                        [prefix.as_slice(), &before].concat(),
                        [after.as_slice(), &suffix].concat(),
                    );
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
    /// string taken from [`IDENTIFIERS`] and [`STRINGS`] round robin.
    fn render(symbols: &[usize]) -> String {
        let (mut identifiers, mut strings) = (IDENTIFIERS.iter().cycle(), STRINGS.iter().cycle());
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
            let sql = Rules::render(&[symbol]);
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
}
