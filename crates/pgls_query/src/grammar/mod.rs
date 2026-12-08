//! Postgres' grammar as Bison compiled it: the parse tables of `gram.c` in the libpg_query
//! submodule, read by `build.rs`, and [`LrParser`], which runs them token by token. For tests that
//! ask what the grammar accepts at a point of a statement, like the splitter's oracle.

use pgls_text_size::TextRange;

use crate::protobuf::Token;

mod coverage;
mod sentences;

pub use coverage::RuleCoverage;
pub use sentences::RuleSentence;

mod tables {
    include!(concat!(env!("OUT_DIR"), "/grammar_tables.rs"));
}

use tables::*;

/// The most states on the stack, Bison's `YYMAXDEPTH`, which `gram.y` keeps at its default: a
/// statement that needs more makes `yyparse` fail with "memory exhausted", so [`LrParser`] rejects
/// the token that would push more.
const STATES_MAX: usize = YYMAXDEPTH as usize;

/// The most reductions before a token is shifted. A reduction that doesn't shrink the stack is
/// one of a rule with one symbol or none, of which `gram.y` chains a handful; every other one
/// pops a state of at most [`STATES_MAX`]. More means the tables were misread.
const REDUCTIONS_PER_TOKEN_MAX: usize = 16 * STATES_MAX;

/// An LR(1) parser over the parse tables of Postgres' grammar: the stack of states of Bison's
/// `yyparse` after the tokens it was given. It runs the same automaton, with the default
/// reductions and the gotos, but not the semantic actions, so it accepts the few statements that
/// only an action of `gram.y` rejects, like `FETCH FIRST 1 ROW WITH TIES` without `ORDER BY`.
///
/// It takes the tokens of [`LrParser::tokens`], which `base_yylex` passes to the grammar.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LrParser {
    states: Vec<u16>,
}

impl Default for LrParser {
    fn default() -> Self {
        Self::new()
    }
}

/// An entry of the action table for a state and a token.
enum Action {
    Shift(u16),
    Reduce(usize),
    Accept,
    Error,
}

/// What a token does to the stack: it keeps the first `kept` states and pushes `pushed` after
/// them, or it's accepted, or it's a syntax error.
enum Step {
    Shift { kept: usize, pushed: Vec<u16> },
    Accept,
    Error,
}

impl LrParser {
    /// The parser before the first token of a text.
    pub fn new() -> Self {
        Self { states: vec![0] }
    }

    /// The tokens of `sql` as the grammar sees them, with their ranges, or `None` if the scanner
    /// fails or `base_yylex` would raise an error. That is `scan`'s tokens without the comments,
    /// with the lookahead rewrites of `base_yylex`: `NOT` before `BETWEEN`, `IN`, `LIKE`, `ILIKE`
    /// or `SIMILAR` is `NOT_LA`, and likewise `FORMAT_LA`, `NULLS_LA`, `WITH_LA` and
    /// `WITHOUT_LA`; and `U&"..."` and `U&'...'` are an `IDENT` and an `SCONST`, together with
    /// a `UESCAPE '...'` after them. The escape character isn't checked.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parser.c#L111
    pub fn tokens(sql: &str) -> Option<Vec<(Token, TextRange)>> {
        let scanned = crate::scan(sql)
            .ok()?
            .tokens
            .iter()
            .map(|token| Some((Token::try_from(token.token).ok()?, token.range()?)))
            .filter(|token| !matches!(token, Some((Token::SqlComment | Token::CComment, _))))
            .collect::<Option<Vec<_>>>()?;
        let mut tokens = Vec::with_capacity(scanned.len());
        let mut rest = scanned.as_slice();
        while let [(token, range), after @ ..] = rest {
            let next = after.first().map(|(next, _)| *next);
            rest = after;
            let token = match (*token, next) {
                (Token::Format, Some(Token::Json)) => Token::FormatLa,
                (
                    Token::Not,
                    Some(Token::Between | Token::InP | Token::Like | Token::Ilike | Token::Similar),
                ) => Token::NotLa,
                (Token::NullsP, Some(Token::FirstP | Token::LastP)) => Token::NullsLa,
                (Token::With, Some(Token::Time | Token::Ordinality)) => Token::WithLa,
                (Token::Without, Some(Token::Time)) => Token::WithoutLa,
                (Token::Uident | Token::Usconst, _) => {
                    let token = if *token == Token::Uident {
                        Token::Ident
                    } else {
                        Token::Sconst
                    };
                    match after {
                        [(Token::Uescape, _), (Token::Sconst, escape), after @ ..] => {
                            tokens.push((token, range.cover(*escape)));
                            rest = after;
                            continue;
                        }
                        [(Token::Uescape, _), ..] => return None,
                        _ => token,
                    }
                }
                (token, _) => token,
            };
            tokens.push((token, *range));
        }
        Some(tokens)
    }

    /// Whether the grammar reads all of `sql` as statements.
    pub fn parses(sql: &str) -> bool {
        let Some(tokens) = Self::tokens(sql) else {
            return false;
        };
        let mut parser = Self::new();
        tokens.iter().all(|&(token, _)| parser.push(token)) && parser.can_end()
    }

    /// The states on the stack, the first at the bottom.
    pub fn states(&self) -> &[u16] {
        &self.states
    }

    /// Shifts `token`, a token of the text rather than its end. Returns `false` and leaves the
    /// parser as it was if `token` is a syntax error here.
    pub fn push(&mut self, token: Token) -> bool {
        self.push_reducing(token, |_| {})
    }

    /// [`LrParser::push`], calling `reduced` with each rule it reduces before the shift, also
    /// when `token` turns out to be a syntax error.
    fn push_reducing(&mut self, token: Token, reduced: impl FnMut(usize)) -> bool {
        let Step::Shift { kept, pushed } = self.step_reducing(token, reduced) else {
            return false;
        };
        self.states.truncate(kept);
        self.states.extend(pushed);
        true
    }

    /// Whether `token` can come next.
    pub fn can_shift(&self, token: Token) -> bool {
        matches!(self.step(token), Step::Shift { .. })
    }

    /// Whether the text can end here: the tokens so far are complete statements. This rather than
    /// whether a `;` can come next, which it also can inside a `BEGIN ATOMIC` body.
    pub fn can_end(&self) -> bool {
        self.can_end_reducing(|_| {})
    }

    /// [`LrParser::can_end`], calling `reduced` with each rule the end of the text reduces.
    fn can_end_reducing(&self, reduced: impl FnMut(usize)) -> bool {
        matches!(self.step_reducing(Token::Nul, reduced), Step::Accept)
    }

    /// What `token` does to the stack, the reductions before its shift included, without
    /// changing it.
    fn step(&self, token: Token) -> Step {
        self.step_reducing(token, |_| {})
    }

    /// [`LrParser::step`], calling `reduced` with the number of each rule it reduces, in order,
    /// also when `token` turns out to be a syntax error after them.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y
    fn step_reducing(&self, token: Token, mut reduced: impl FnMut(usize)) -> Step {
        let symbol = Self::symbol(token);
        let mut kept = self.states.len();
        let mut pushed: Vec<u16> = Vec::new();
        for _ in 0..REDUCTIONS_PER_TOKEN_MAX {
            let top = |kept: usize, pushed: &[u16]| {
                pushed
                    .last()
                    .or_else(|| self.states.get(kept.checked_sub(1)?))
                    .copied()
            };
            let Some(state) = top(kept, &pushed) else {
                return Step::Error;
            };
            match Self::action(state, symbol) {
                Action::Accept => return Step::Accept,
                Action::Error => return Step::Error,
                Action::Shift(next) => {
                    pushed.push(next);
                    if kept + pushed.len() > STATES_MAX {
                        return Step::Error;
                    }
                    return Step::Shift { kept, pushed };
                }
                Action::Reduce(rule) => {
                    let Some(&len) = YYR2.get(rule) else {
                        return Step::Error;
                    };
                    let len = usize::from(len);
                    let from_pushed = len.min(pushed.len());
                    pushed.truncate(pushed.len() - from_pushed);
                    let Some(rest) = kept.checked_sub(len - from_pushed) else {
                        return Step::Error;
                    };
                    kept = rest;
                    let Some(below) = top(kept, &pushed) else {
                        return Step::Error;
                    };
                    let Some(next) = YYR1.get(rule).and_then(|&lhs| Self::goto(below, lhs)) else {
                        return Step::Error;
                    };
                    pushed.push(next);
                    if kept + pushed.len() > STATES_MAX {
                        return Step::Error;
                    }
                    reduced(rule);
                }
            }
        }
        tracing::warn!(
            "LrParser: no shift after {REDUCTIONS_PER_TOKEN_MAX} reductions, the parse tables \
             are misread"
        );
        Step::Error
    }

    /// Bison's symbol number of `token`, `YYTRANSLATE`.
    fn symbol(token: Token) -> i32 {
        usize::try_from(token as i32)
            .ok()
            .filter(|&token| token <= YYMAXUTOK as usize)
            .and_then(|token| YYTRANSLATE.get(token))
            .map_or(YYUNDEFTOK, |&symbol| i32::from(symbol))
    }

    /// The entry of `yytable` at `index`, if `yycheck` has `check` there.
    fn table(index: i32, check: i32) -> Option<i32> {
        let index = usize::try_from(index).ok()?;
        (YYCHECK.get(index).map(|&value| i32::from(value)) == Some(check))
            .then(|| YYTABLE.get(index).map(|&value| i32::from(value)))
            .flatten()
    }

    /// The action of `state` on `symbol`, as `yyparse` looks it up: in `yytable` at the offset of
    /// the state, or else the state's default reduction.
    fn action(state: u16, symbol: i32) -> Action {
        let state = usize::from(state);
        let Some(&base) = YYPACT.get(state) else {
            return Action::Error;
        };
        if base != YYPACT_NINF
            && let Some(entry) = Self::table(base + symbol, symbol)
        {
            return match entry {
                YYFINAL => Action::Accept,
                1.. => u16::try_from(entry).map_or(Action::Error, Action::Shift),
                0 | YYTABLE_NINF => Action::Error,
                _ => usize::try_from(-entry).map_or(Action::Error, Action::Reduce),
            };
        }
        match YYDEFACT.get(state) {
            None | Some(0) => Action::Error,
            Some(&rule) => Action::Reduce(usize::from(rule)),
        }
    }

    /// The state after `state` once a rule reduced to the nonterminal `lhs`.
    fn goto(state: u16, lhs: u16) -> Option<u16> {
        let nonterminal = usize::from(lhs).checked_sub(YYNTOKENS as usize)?;
        let next = Self::table(
            i32::from(*YYPGOTO.get(nonterminal)?) + i32::from(state),
            i32::from(state),
        )
        .unwrap_or(i32::from(*YYDEFGOTO.get(nonterminal)?));
        u16::try_from(next).ok()
    }
}
