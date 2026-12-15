//! The lexer on every short text of a few alphabets ([`Texts`]): its tokens tile the text, and
//! they are the tokens of Postgres' scanner wherever [`Lexed::scanner_difference`] compares them.
//! The pull requests check the shorter texts, the nightly run the longer ones. The texts it
//! doesn't compare are counted by reason and printed.

use std::collections::BTreeMap;

use pgls_lexer::{Lexed, SyntaxKind, Uncompared};
use pgls_test_utils::exhaustive::Texts;
use pgls_text_size::TextSize;

/// The characters that start or end a token differently in the scanner: quotes, comments,
/// parameters, string prefixes, numbers, line endings.
const CHARACTERS: &[&str] = &[
    "$", "'", "\"", "/", "*", "-", "\\", ":", "@", "e", "E", "U", "&", "n", ";", ".", "0", "x",
    "\n", "\r", " ", "a",
];

/// Dollar quotes and their tags, which run longer.
const DOLLAR_QUOTES: &[&str] = &["$", "a", "x"];

/// Each alphabet with the longest texts the pull requests check and the nightly run checks.
const ALPHABETS: [(&[&str], usize, usize); 2] = [(CHARACTERS, 4, 6), (DOLLAR_QUOTES, 10, 16)];

#[test]
fn every_short_text_lexes_like_the_scanner() {
    for (alphabet, len_max, _) in ALPHABETS {
        check_every_text(alphabet, len_max);
    }
}

#[test]
#[ignore = "takes about 4 minutes optimized; the nightly workflow runs it"]
fn every_text_lexes_like_the_scanner() {
    for (alphabet, _, len_max) in ALPHABETS {
        check_every_text(alphabet, len_max);
    }
}

fn check_every_text(alphabet: &[&str], len_max: usize) {
    let mut texts = 0;
    let mut uncompared: BTreeMap<Uncompared, usize> = BTreeMap::new();
    for text in Texts::new(alphabet, len_max) {
        texts += 1;
        let lexed = pgls_lexer::Lexer::file(&text).lex();
        let tokens = lexed.len() - 1;
        assert!(
            (0..tokens).all(|index| !lexed.range(index).is_empty())
                && lexed.kind(tokens) == SyntaxKind::EOF
                && lexed.range(tokens).start() == TextSize::of(text.as_str()),
            "the tokens don't tile {text:?}"
        );
        match Lexed::scanner_difference(&lexed) {
            Ok(None) => {}
            Ok(Some(offset)) => {
                panic!("the lexer's tokens differ from the scanner's at {offset:?} in {text:?}")
            }
            Err(reason) => *uncompared.entry(reason).or_default() += 1,
        }
    }
    eprintln!("{len_max} pieces of {alphabet:?}: {texts} texts, uncompared: {uncompared:?}");
}
