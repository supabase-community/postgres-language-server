use pgls_tokenizer::{Token, TokenKind, tokenize};

use crate::SyntaxKind;
use crate::lexed::{LexError, Lexed};

/// How many words of a statement psql looks at to tell `COPY … FROM STDIN` (`init_idents`):
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/fe_utils/psqlscan_int.h#L129-L130
const COPY_WORDS_MAX: usize = 8;

/// How far the first words of the current statement match `COPY … FROM STDIN`, see
/// [`Lexer::track_copy`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CopyFromStdin {
    #[default]
    /// The statement isn't `COPY … FROM STDIN`.
    No,
    /// `COPY`, without `FROM` yet.
    Copy,
    /// `COPY … FROM`.
    From,
    /// `COPY … FROM STDIN`.
    Stdin,
}

/// How far the first words of the current statement match `CREATE [OR REPLACE] FUNCTION` or
/// `PROCEDURE`, in which psql counts `BEGIN … END` blocks, see [`Lexer::track_copy`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CreateRoutine {
    #[default]
    /// The statement isn't `CREATE [OR REPLACE] FUNCTION|PROCEDURE`.
    No,
    /// `CREATE`.
    Create,
    /// `CREATE OR`.
    CreateOr,
    /// `CREATE OR REPLACE`.
    CreateOrReplace,
    /// `CREATE [OR REPLACE] FUNCTION|PROCEDURE`.
    Routine,
}

/// What the lexer keeps of the text it lexed to tell COPY data, see [`Lexer::track_copy`]: the
/// tokens after it depend on the text before only through this. The default is a lexer at the
/// start of a text. Two states are equal if the lexer goes on alike from them: the words of a
/// statement that isn't a COPY, once there is one, don't count.
#[derive(Clone, Copy, Debug, Default)]
pub struct LexerState {
    /// The words of the current statement outside parentheses so far, up to
    /// [`COPY_WORDS_MAX`], and the depth of its parentheses.
    words: usize,
    paren_depth: usize,
    copy: CopyFromStdin,
    /// How far the statement is `CREATE [OR REPLACE] FUNCTION|PROCEDURE`, and the depth of its
    /// `BEGIN … END` blocks outside parentheses, in which a `;` doesn't end it.
    routine: CreateRoutine,
    begin_depth: usize,
    /// Whether COPY data starts after the next line break.
    copy_data_next: bool,
    /// Whether no COPY data follows any more: no line after the current offset is `\.`, or the
    /// text holds none, see [`Lexer::without_copy_data`].
    copy_end_missing: bool,
}

impl PartialEq for LexerState {
    /// `copy_end_missing` doesn't count: if it's set, no line after is `\.`, so a lexer without
    /// it finds no COPY data either.
    fn eq(&self, other: &Self) -> bool {
        let words = |state: &Self| match state.copy {
            CopyFromStdin::No | CopyFromStdin::Stdin => state.words.min(1),
            CopyFromStdin::Copy | CopyFromStdin::From => state.words,
        };
        words(self) == words(other)
            && self.paren_depth == other.paren_depth
            && self.copy == other.copy
            && self.routine == other.routine
            && self.begin_depth == other.begin_depth
            && self.copy_data_next == other.copy_data_next
    }
}

impl Eq for LexerState {}

impl LexerState {
    /// Whether the lexer is in a `BEGIN … END` block, in which a `;` doesn't end the statement,
    /// see [`Lexer::track_copy`].
    pub fn in_block(&self) -> bool {
        self.begin_depth > 0
    }

    /// Whether the lexer found that no line after it is `\.`, after a `COPY … FROM STDIN` whose
    /// data it looked for: then the text holds none after it.
    pub fn copy_end_missing(&self) -> bool {
        self.copy_end_missing
    }

    /// Whether `text` lexes to the same tokens from `self` and from `other` up to where the
    /// two states are equal again, or to its end, with the same [`Lexed::block_semicolons`].
    /// The tokens differ only in COPY data: a `;` that ends a `COPY … FROM STDIN` for one state
    /// may be in parentheses for the other. A meta-command ends the statement for both, so the
    /// states are equal after it, unless COPY data runs over it. `None` if they aren't equal
    /// within `len_max` bytes. Cost: a lex of the text up to there, twice, a token at a time.
    pub fn lexes_alike(self, other: Self, text: &str, len_max: usize) -> Option<bool> {
        let (mut this, mut that) = (
            Lexer::file(text).with_state(self),
            Lexer::file(text).with_state(other),
        );
        while this.state != that.state {
            if this.offset > len_max {
                return None;
            }
            let (stepped_this, stepped_that) = (this.next_token(), that.next_token());
            if !stepped_this && !stepped_that {
                return Some(true);
            }
            if this.offset != that.offset
                || this.kind.last() != that.kind.last()
                || this.block_semicolons.len() != that.block_semicolons.len()
            {
                return Some(false);
            }
        }
        Some(true)
    }
}

impl SyntaxKind {
    /// The kind of the word `text` with `after` after it: a keyword or an identifier. The `N` of
    /// a national character string `N'…'` is the keyword `NCHAR`, as in Postgres' scanner, and
    /// the string after it a token of its own:
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L519-L543
    pub(crate) fn word(text: &str, after: &str) -> SyntaxKind {
        if text.eq_ignore_ascii_case("n") && after.starts_with('\'') {
            return SyntaxKind::NCHAR_KW;
        }
        SyntaxKind::from_keyword(text).unwrap_or(SyntaxKind::IDENT)
    }
}

/// Lexer that processes input text into tokens and diagnostics. Whether the lines after a `COPY …
/// FROM STDIN;` are COPY data depends on where psql's statement starts in the whole text, so each
/// caller says whether it lexes a whole file ([`Lexer::file`]) or text cut out of one
/// ([`Lexer::without_copy_data`]).
pub struct Lexer<'a> {
    text: &'a str,
    kind: Vec<SyntaxKind>,
    start: Vec<u32>,
    error: Vec<LexError>,
    offset: usize,
    /// we store line ending counts outside of SyntaxKind because of the u16 represenation of SyntaxKind
    line_ending_counts: Vec<usize>,
    has_blank_line: bool,
    state: LexerState,
    /// Whether the first word of a statement was `COPY`.
    has_copy: bool,
    copy_data: Vec<u32>,
    /// The indices of the `;` tokens in a `BEGIN … END` block, see [`Lexer::track_copy`].
    block_semicolons: Vec<u32>,
    /// The offset at which the lexer stops, see [`Lexer::up_to`].
    end: usize,
}

impl<'a> Lexer<'a> {
    /// A lexer for the whole text of a file, which reads the lines after a `COPY … FROM STDIN;`
    /// up to a `\.` line as COPY data, as psql does. Text cut out of a file is lexed with
    /// [`Lexer::without_copy_data`].
    pub fn file(text: &'a str) -> Self {
        Self::new(text, false)
    }

    /// A lexer for text that holds no COPY data, like a statement or a run of statements cut
    /// out of a longer text: whether data follows a `COPY … FROM STDIN` depends on where psql's
    /// statement starts in the whole text, which may be before the text, as after the `x` of
    /// `copy t from stdin; x`, whose line psql reads on after the data. The statements of the
    /// splitter hold no COPY data, so this lexes them to the same tokens as the whole text.
    pub fn without_copy_data(text: &'a str) -> Self {
        Self::new(text, true)
    }

    fn new(text: &'a str, copy_end_missing: bool) -> Self {
        Self {
            text,
            kind: Vec::new(),
            start: Vec::new(),
            error: Vec::new(),
            offset: 0,
            line_ending_counts: Vec::new(),
            has_blank_line: false,
            state: LexerState {
                copy_end_missing,
                ..LexerState::default()
            },
            has_copy: false,
            copy_data: Vec::new(),
            block_semicolons: Vec::new(),
            end: text.len(),
        }
    }

    /// Lexes the text as one that follows text after which the lexer is in `state`, see
    /// [`Lexed::end_state`]: the same tokens, COPY data included, as the lex of both texts.
    pub fn with_state(mut self, state: LexerState) -> Self {
        self.state = state;
        self
    }

    /// Lexes only the tokens that start before `end`, as a lex of the whole text gives them: each
    /// token is read to its end, past `end` too, with the text after it, so a token is never
    /// cut. The [`Lexed`] is of the text up to where the first token left out starts, or all of
    /// it. For a part of a long text whose length isn't known up front: a lex from a token start
    /// to the first token that two texts share.
    pub fn up_to(mut self, end: usize) -> Self {
        self.end = end;
        self
    }

    /// Lex the input text and return the result
    pub fn lex(mut self) -> Lexed<'a> {
        let mut tokens = tokenize(self.text);
        while self.offset < self.end
            && let Some(token) = tokens.next()
        {
            if self.token(token) {
                tokens = tokenize(&self.text[self.offset..]);
            }
        }

        // Add EOF token
        self.push(SyntaxKind::EOF, 0, None, None);

        Lexed {
            text: self.text.get(..self.offset).unwrap_or(self.text),
            kind: self.kind,
            start: self.start,
            error: self.error,
            line_ending_counts: self.line_ending_counts,
            has_blank_line: self.has_blank_line,
            has_copy: self.has_copy,
            copy_data: self.copy_data,
            block_semicolons: self.block_semicolons,
            end_state: self.state,
        }
    }

    /// Lexes `token`, the tokenizer's token at the offset, and returns whether it read COPY data
    /// instead, after which the tokenizer starts again at the offset.
    fn token(&mut self, token: Token) -> bool {
        let token_text = &self.text[self.offset..][..token.len as usize];
        if self.state.copy_data_next && matches!(token.kind, TokenKind::LineEnding { .. }) {
            self.state.copy_data_next = false;
            if self.copy_data(token_text) {
                return true;
            }
        }
        self.track_copy(&token.kind, token_text);
        self.extend_token(&token.kind, token_text);
        false
    }

    /// Lexes the next token, or the COPY data there, and returns whether there was one.
    fn next_token(&mut self) -> bool {
        let Some(token) = self
            .text
            .get(self.offset..)
            .and_then(|rest| tokenize(rest).next())
        else {
            return false;
        };
        self.token(token);
        true
    }

    fn push(
        &mut self,
        kind: SyntaxKind,
        len: usize,
        err: Option<&str>,
        line_ending_count: Option<usize>,
    ) {
        self.kind.push(kind);
        self.start.push(self.offset as u32);
        self.offset += len;

        assert!(
            kind != SyntaxKind::LINE_ENDING || line_ending_count.is_some(),
            "Line ending token must have a line ending count"
        );

        self.line_ending_counts.push(line_ending_count.unwrap_or(0));
        self.has_blank_line |=
            kind == SyntaxKind::LINE_ENDING && line_ending_count.is_some_and(|count| count >= 2);

        if let Some(err) = err {
            let token = (self.kind.len() - 1) as u32;
            let msg = err.to_owned();
            self.error.push(LexError { msg, token });
        }
    }

    /// Follows the words, parentheses and `;` of the statements like psql does, to tell `COPY …
    /// FROM STDIN`, whose data rows psql reads from the lines after it. Its first word is
    /// `COPY`, and the word after its first `FROM` among its first [`COPY_WORDS_MAX`] words is
    /// `STDIN` or `STDOUT`. Quoted identifiers and the words in parentheses, like a column list,
    /// don't count. A `;` outside parentheses ends the statement, and so does a meta-command,
    /// since the splitter ends the statement there. `\copy … from stdin` reads its data the same
    /// way, and takes the arguments of `COPY`.
    ///
    /// In a statement that starts with `CREATE [OR REPLACE] FUNCTION|PROCEDURE`, psql counts
    /// the words `BEGIN` and `END` outside parentheses, and `CASE` inside a `BEGIN`, and a `;`
    /// inside such a block doesn't end the statement: the `copy` in `create function f() begin
    /// atomic select 1; copy t from stdin; end;` starts no statement, and the lines after it are
    /// SQL. The lexer records such a `;` ([`Lexed::block_semicolons`]).
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L676-L689
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L960-L1097
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/bin/psql/copy.c#L224-L228
    fn track_copy(&mut self, kind: &TokenKind, text: &str) {
        match kind {
            TokenKind::OpenParen => self.state.paren_depth += 1,
            TokenKind::CloseParen => {
                self.state.paren_depth = self.state.paren_depth.saturating_sub(1)
            }
            TokenKind::Ident if self.state.paren_depth == 0 => {
                let is = |word: &str| text.eq_ignore_ascii_case(word);
                if self.state.words < COPY_WORDS_MAX {
                    self.state.copy = match self.state.copy {
                        _ if self.state.words == 0 && is("copy") => {
                            self.has_copy = true;
                            CopyFromStdin::Copy
                        }
                        _ if self.state.words == 0 => CopyFromStdin::No,
                        // The word after `FROM` has to be among the first words too.
                        CopyFromStdin::Copy
                            if is("from") && self.state.words < COPY_WORDS_MAX - 1 =>
                        {
                            CopyFromStdin::From
                        }
                        CopyFromStdin::From if is("stdin") || is("stdout") => CopyFromStdin::Stdin,
                        CopyFromStdin::From => CopyFromStdin::No,
                        copy => copy,
                    };
                    let routine = is("function") || is("procedure");
                    self.state.routine = match self.state.routine {
                        _ if self.state.words == 0 && is("create") => CreateRoutine::Create,
                        _ if self.state.words == 0 => CreateRoutine::No,
                        CreateRoutine::Create if routine => CreateRoutine::Routine,
                        CreateRoutine::Create if is("or") => CreateRoutine::CreateOr,
                        CreateRoutine::CreateOr if is("replace") => CreateRoutine::CreateOrReplace,
                        CreateRoutine::CreateOrReplace if routine => CreateRoutine::Routine,
                        CreateRoutine::Routine => CreateRoutine::Routine,
                        _ => CreateRoutine::No,
                    };
                    self.state.words += 1;
                }
                if self.state.routine == CreateRoutine::Routine {
                    if is("begin") || (is("case") && self.state.begin_depth > 0) {
                        self.state.begin_depth += 1;
                    } else if is("end") {
                        self.state.begin_depth = self.state.begin_depth.saturating_sub(1);
                    }
                }
            }
            // The `;` is the next token.
            TokenKind::Semi if self.state.paren_depth == 0 && self.state.begin_depth > 0 => {
                self.block_semicolons.push(self.kind.len() as u32)
            }
            TokenKind::Semi if self.state.paren_depth == 0 => self.end_statement(),
            TokenKind::MetaCommand => {
                self.end_statement();
                let Some(copy) = text
                    .strip_prefix('\\')
                    .filter(|copy| copy.starts_with("copy"))
                else {
                    return;
                };
                let mut rest = copy;
                for token in tokenize(copy) {
                    let Some((token_text, after)) = rest.split_at_checked(token.len as usize)
                    else {
                        break;
                    };
                    rest = after;
                    // A meta-command after `\copy`'s arguments is its own.
                    if token.kind != TokenKind::MetaCommand {
                        self.track_copy(&token.kind, token_text);
                    }
                }
                self.end_statement();
            }
            _ => {}
        }
    }

    /// Ends the statement for [`Lexer::track_copy`]. COPY data follows the next line break if it
    /// was `COPY … FROM STDIN`.
    fn end_statement(&mut self) {
        self.state.copy_data_next |= self.state.copy == CopyFromStdin::Stdin;
        self.state.words = 0;
        self.state.paren_depth = 0;
        self.state.copy = CopyFromStdin::No;
        self.state.routine = CreateRoutine::No;
        self.state.begin_depth = 0;
    }

    /// Pushes the first line break of `line_ending`, and the COPY data rows after it as one
    /// token, up to and including a line that is exactly `\.`, and returns whether it did. psql
    /// reads the rows with `fgets`, so only a `\n` ends one.
    ///
    /// psql reads to the end of the file if no `\.` comes, but here the lines stay SQL: a file
    /// is mostly edited, not run, and a `COPY … FROM STDIN` typed above other statements
    /// shouldn't turn all of them into data. It also keeps the statements after a COPY in
    /// Postgres' regression files, whose data `preprocess` blanks. Once no `\.` is left, the
    /// lines aren't searched again, so all COPY statements together cost one pass at most.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/bin/psql/copy.c#L626-L640
    fn copy_data(&mut self, line_ending: &str) -> bool {
        if self.state.copy_end_missing {
            return false;
        }
        let line_break = if line_ending.starts_with("\r\n") {
            2
        } else {
            1
        };
        let mut len = 0;
        let rows = self
            .text
            .get(self.offset + line_break..)
            .unwrap_or_default();
        for line in rows.split_inclusive('\n') {
            if Self::ends_copy_data(line) {
                self.push(SyntaxKind::LINE_ENDING, line_break, None, Some(1));
                // The line break after `\.` is a token of its own.
                self.copy_data.push(self.kind.len() as u32);
                self.push(SyntaxKind::COPY_DATA, len + 2, None, None);
                return true;
            }
            len += line.len();
        }
        self.state.copy_end_missing = true;
        false
    }

    /// Whether a word of `text` can be `BEGIN`, which opens a block in which a `;` doesn't end
    /// the statement, see [`Lexer::track_copy`]: whether it holds `begin` in any case. Cost: a
    /// search of the text.
    pub fn may_open_block(text: &str) -> bool {
        text.as_bytes()
            .windows(5)
            .any(|word| word.eq_ignore_ascii_case(b"begin"))
    }

    /// Whether psql reads COPY data from the lines after `meta_command`, a `\copy … from stdin`.
    pub fn reads_copy_data(meta_command: &'a str) -> bool {
        let mut lexer = Self::file(meta_command);
        lexer.track_copy(&TokenKind::MetaCommand, meta_command);
        lexer.state.copy_data_next
    }

    /// Whether `line`, with its line break, is the line `\.` that ends COPY data.
    pub fn ends_copy_data(line: &str) -> bool {
        matches!(line, "\\.\n" | "\\.\r\n" | "\\.")
    }

    /// Whether a line of `text` is `\.`, without which no COPY data ends in it. Cost: a search
    /// for `\.`, which most text doesn't hold.
    pub fn has_copy_end(text: &str) -> bool {
        text.match_indices("\\.").any(|(at, _)| {
            (at == 0 || text.as_bytes().get(at - 1) == Some(&b'\n'))
                && text.get(at..).is_some_and(|line| {
                    Self::ends_copy_data(line.split_inclusive('\n').next().unwrap_or_default())
                })
        })
    }

    fn extend_token(&mut self, kind: &pgls_tokenizer::TokenKind, token_text: &str) {
        let mut err = "";
        let mut line_ending_count = None;

        let syntax_kind = {
            match kind {
                pgls_tokenizer::TokenKind::LineComment => SyntaxKind::COMMENT,
                pgls_tokenizer::TokenKind::BlockComment { terminated } => {
                    if !terminated {
                        err = "Missing trailing `*/` symbols to terminate the block comment";
                    }
                    SyntaxKind::COMMENT
                }
                pgls_tokenizer::TokenKind::Space => SyntaxKind::SPACE,
                pgls_tokenizer::TokenKind::Tab => SyntaxKind::TAB,
                pgls_tokenizer::TokenKind::LineEnding { count } => {
                    line_ending_count = Some(*count);
                    SyntaxKind::LINE_ENDING
                }
                pgls_tokenizer::TokenKind::VerticalTab => SyntaxKind::VERTICAL_TAB,
                pgls_tokenizer::TokenKind::FormFeed => SyntaxKind::FORM_FEED,
                pgls_tokenizer::TokenKind::Ident => SyntaxKind::word(
                    token_text,
                    self.text
                        .get(self.offset + token_text.len()..)
                        .unwrap_or_default(),
                ),
                pgls_tokenizer::TokenKind::Literal { kind, .. } => {
                    self.extend_literal(token_text.len(), kind);
                    return;
                }
                pgls_tokenizer::TokenKind::Semi => SyntaxKind::SEMICOLON,
                pgls_tokenizer::TokenKind::Comma => SyntaxKind::COMMA,
                pgls_tokenizer::TokenKind::Dot => SyntaxKind::DOT,
                pgls_tokenizer::TokenKind::DotDot => SyntaxKind::DOT_DOT,
                pgls_tokenizer::TokenKind::OpenParen => SyntaxKind::L_PAREN,
                pgls_tokenizer::TokenKind::CloseParen => SyntaxKind::R_PAREN,
                pgls_tokenizer::TokenKind::OpenBracket => SyntaxKind::L_BRACK,
                pgls_tokenizer::TokenKind::CloseBracket => SyntaxKind::R_BRACK,
                pgls_tokenizer::TokenKind::At => SyntaxKind::AT,
                pgls_tokenizer::TokenKind::Pound => SyntaxKind::POUND,
                pgls_tokenizer::TokenKind::Tilde => SyntaxKind::TILDE,
                pgls_tokenizer::TokenKind::Question => SyntaxKind::QUESTION,
                pgls_tokenizer::TokenKind::Colon => SyntaxKind::COLON,
                pgls_tokenizer::TokenKind::DoubleColon => SyntaxKind::DOUBLE_COLON,
                pgls_tokenizer::TokenKind::ColonEquals => SyntaxKind::COLON_EQUALS,
                pgls_tokenizer::TokenKind::Operator => SyntaxKind::OPERATOR,
                pgls_tokenizer::TokenKind::Eq => SyntaxKind::EQ,
                pgls_tokenizer::TokenKind::Bang => SyntaxKind::BANG,
                pgls_tokenizer::TokenKind::Lt => SyntaxKind::L_ANGLE,
                pgls_tokenizer::TokenKind::Gt => SyntaxKind::R_ANGLE,
                pgls_tokenizer::TokenKind::Minus => SyntaxKind::MINUS,
                pgls_tokenizer::TokenKind::And => SyntaxKind::AMP,
                pgls_tokenizer::TokenKind::Or => SyntaxKind::PIPE,
                pgls_tokenizer::TokenKind::Plus => SyntaxKind::PLUS,
                pgls_tokenizer::TokenKind::Star => SyntaxKind::STAR,
                pgls_tokenizer::TokenKind::Slash => SyntaxKind::SLASH,
                pgls_tokenizer::TokenKind::Caret => SyntaxKind::CARET,
                pgls_tokenizer::TokenKind::Percent => SyntaxKind::PERCENT,
                pgls_tokenizer::TokenKind::Unknown => SyntaxKind::ERROR,
                pgls_tokenizer::TokenKind::Backslash => SyntaxKind::BACKSLASH,
                pgls_tokenizer::TokenKind::MetaCommand => SyntaxKind::META_COMMAND,
                pgls_tokenizer::TokenKind::Eof => SyntaxKind::EOF,
                pgls_tokenizer::TokenKind::Backtick => SyntaxKind::BACKTICK,
                pgls_tokenizer::TokenKind::PositionalParam => SyntaxKind::POSITIONAL_PARAM,
                pgls_tokenizer::TokenKind::NamedParam { .. } => SyntaxKind::NAMED_PARAM,
                pgls_tokenizer::TokenKind::QuotedIdent { terminated } => {
                    if !terminated {
                        err = "Missing trailing \" to terminate the quoted identifier"
                    }
                    SyntaxKind::IDENT
                }
            }
        };

        let err = if err.is_empty() { None } else { Some(err) };
        self.push(syntax_kind, token_text.len(), err, line_ending_count);
    }

    fn extend_literal(&mut self, len: usize, kind: &pgls_tokenizer::LiteralKind) {
        let mut err = "";

        let syntax_kind = match *kind {
            pgls_tokenizer::LiteralKind::Int { empty_int, base: _ } => {
                if empty_int {
                    err = "Missing digits after the integer base prefix";
                }
                SyntaxKind::INT_NUMBER
            }
            pgls_tokenizer::LiteralKind::Float {
                empty_exponent,
                base: _,
            } => {
                if empty_exponent {
                    err = "Missing digits after the exponent symbol";
                }
                SyntaxKind::FLOAT_NUMBER
            }
            pgls_tokenizer::LiteralKind::Str { terminated } => {
                if !terminated {
                    err = "Missing trailing `'` symbol to terminate the string literal";
                }
                SyntaxKind::STRING
            }
            pgls_tokenizer::LiteralKind::ByteStr { terminated } => {
                if !terminated {
                    err = "Missing trailing `'` symbol to terminate the hex bit string literal";
                }
                SyntaxKind::BYTE_STRING
            }
            pgls_tokenizer::LiteralKind::BitStr { terminated } => {
                if !terminated {
                    err = "Missing trailing `'` symbol to terminate the bit string literal";
                }
                SyntaxKind::BIT_STRING
            }
            pgls_tokenizer::LiteralKind::DollarQuotedString { terminated } => {
                if !terminated {
                    err = "Unterminated dollar quoted string literal";
                }
                SyntaxKind::DOLLAR_QUOTED_STRING
            }
            pgls_tokenizer::LiteralKind::UnicodeEscStr { terminated } => {
                if !terminated {
                    err = "Missing trailing `'` symbol to terminate the unicode escape string literal";
                }
                SyntaxKind::BYTE_STRING
            }
            pgls_tokenizer::LiteralKind::EscStr { terminated } => {
                if !terminated {
                    err = "Missing trailing `'` symbol to terminate the escape string literal";
                }
                SyntaxKind::ESC_STRING
            }
        };

        let err = if err.is_empty() { None } else { Some(err) };
        self.push(syntax_kind, len, err, None);
    }
}
