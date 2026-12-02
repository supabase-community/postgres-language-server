//! Checks that [`split_edited`] splits a document after one or two edits as [`split`] splits the
//! new text, ranges and errors alike, on the statements and snippets of the LSP simulation
//! ([`pgls_lsp::testing::simulation`]). It applies every first edit to every document of three of
//! the statements, each followed by a sampled second edit, then a sampled first edit and sampled
//! second edits to random documents of 4 to 10 statements. The simulation reaches such a
//! difference only after many sessions.
//!
//! `two_edits_sample` checks a few documents with a fixed seed on every pull request. `two_edits`
//! checks `SPLIT_SEARCH_DOCUMENTS` documents with the seed `SPLIT_SEARCH_SEED`, or one from the
//! clock, on every core; the nightly workflow runs it optimized. The documents and edits depend
//! only on the seed and the document's index, and a failure prints the seed and the shortest
//! texts it shrinks to.

#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::fmt;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pgls_lsp::testing::simulation::{SNIPPETS, STATEMENTS};
use pgls_statement_splitter::{SplitResult, split, split_edited};

/// The documents of `two_edits_sample`: about a second unoptimized.
const SAMPLE_DOCUMENTS: usize = 2;

/// The seed of `two_edits_sample`.
const SAMPLE_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// The documents of `two_edits` without `SPLIT_SEARCH_DOCUMENTS`: every three-statement document.
const DOCUMENTS_DEFAULT: usize = STATEMENTS.len().pow(3);

/// The lengths in characters of the text that the first edits of a three-statement document
/// replace.
const FIRST_EDIT_LENGTHS: [usize; 4] = [0, 1, 2, 4];

/// The longest text that a sampled edit replaces, in characters.
const SAMPLED_EDIT_LENGTH_MAX: usize = 4;

/// The number of statements of a random document.
const RANDOM_DOCUMENT_STATEMENTS: Range<usize> = 4..11;

/// The second edits after the first edit of a random document.
const RANDOM_DOCUMENT_SECOND_EDITS: usize = 20;

/// The smaller cases that shrinking a failure tries at most.
const SHRINK_CANDIDATES_MAX: usize = 100_000;

#[test]
fn two_edits_sample() {
    Search::new(SAMPLE_SEED, SAMPLE_DOCUMENTS).run();
}

#[test]
#[ignore = "takes minutes optimized; the nightly workflow runs it"]
fn two_edits() {
    let seed = std::env::var("SPLIT_SEARCH_SEED").map_or_else(
        |_| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
        },
        |seed| seed.parse().unwrap(),
    );
    let documents = std::env::var("SPLIT_SEARCH_DOCUMENTS")
        .map_or(DOCUMENTS_DEFAULT, |documents| documents.parse().unwrap());
    Search::new(seed, documents).run();
}

/// A small deterministic random number generator (xorshift), so that a failure reproduces.
struct Rng(u64);

impl Rng {
    /// The generator of the `index`th item of `seed`, scrambled with splitmix64 so that close
    /// indices start from unrelated states.
    fn new(seed: u64, index: u64) -> Self {
        let mut z = seed.wrapping_add(index.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        // xorshift never leaves 0.
        Self((z ^ (z >> 31)) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Replaces `len` characters at the character `at` with `insert`.
#[derive(Clone, Copy)]
struct Edit {
    at: usize,
    len: usize,
    insert: &'static str,
}

impl Edit {
    /// The number of texts an edit inserts: the snippets, then the statements.
    const INSERTS: usize = SNIPPETS.len() + STATEMENTS.len();

    fn insert(index: usize) -> &'static str {
        SNIPPETS
            .get(index)
            .copied()
            .unwrap_or_else(|| STATEMENTS[index - SNIPPETS.len()])
    }

    /// Every edit of `text` that replaces one of [`FIRST_EDIT_LENGTHS`] characters with one of
    /// the inserts.
    fn all(text: &str) -> impl Iterator<Item = Self> {
        (0..=text.chars().count()).flat_map(|at| {
            FIRST_EDIT_LENGTHS.into_iter().flat_map(move |len| {
                (0..Self::INSERTS).map(move |insert| Self {
                    at,
                    len,
                    insert: Self::insert(insert),
                })
            })
        })
    }

    fn sampled(rng: &mut Rng, text: &str) -> Self {
        Self {
            at: rng.below(text.chars().count() + 1),
            len: rng.below(SAMPLED_EDIT_LENGTH_MAX + 1),
            insert: Self::insert(rng.below(Self::INSERTS)),
        }
    }

    fn apply(&self, text: &str) -> String {
        let byte = |chars: usize| {
            text.char_indices()
                .nth(chars)
                .map_or(text.len(), |(byte, _)| byte)
        };
        let (start, end) = (byte(self.at), byte(self.at + self.len));
        format!("{}{}{}", &text[..start], self.insert, &text[end..])
    }
}

/// Texts edited one after the other, each split with [`split_edited`] from the one before.
#[derive(Clone)]
struct Case(Vec<String>);

impl Case {
    /// The first text that [`split_edited`] splits differently from [`split`], with both results.
    fn difference(&self) -> Option<(usize, SplitResult, SplitResult)> {
        let mut previous = split(&self.0[0]);
        for (index, pair) in self.0.windows(2).enumerate() {
            let edited = split_edited(&pair[0], &previous, &pair[1]);
            let expected = split(&pair[1]);
            if edited != expected {
                return Some((index + 1, edited, expected));
            }
            previous = edited;
        }
        None
    }

    /// The smallest failing case that removing text from `self` reaches, greedily.
    fn shrink(mut self) -> Self {
        let mut tried = 0;
        loop {
            let smaller = self.candidates().find(|candidate| {
                tried += 1;
                tried <= SHRINK_CANDIDATES_MAX && candidate.difference().is_some()
            });
            match smaller {
                Some(smaller) => self = smaller,
                None if tried > SHRINK_CANDIDATES_MAX => {
                    eprintln!("stopped shrinking after {SHRINK_CANDIDATES_MAX} candidates");
                    return self;
                }
                None => return self,
            }
        }
    }

    /// Smaller cases: without one of the texts, without a part of the text that all texts start
    /// or end with, or without a part of one text, larger parts first.
    fn candidates(&self) -> impl Iterator<Item = Self> + '_ {
        let texts = &self.0;
        let first = texts[0].as_str();
        let common = |reversed: bool| {
            texts.iter().skip(1).fold(first.len(), |common, text| {
                let same = |(a, b): &(u8, u8)| a == b;
                common.min(if reversed {
                    first
                        .bytes()
                        .rev()
                        .zip(text.bytes().rev())
                        .take_while(same)
                        .count()
                } else {
                    first.bytes().zip(text.bytes()).take_while(same).count()
                })
            })
        };
        let mut prefix = common(false);
        while !first.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let shortest = texts.iter().map(String::len).min().unwrap_or(0);
        let mut suffix = common(true).min(shortest - prefix);
        while !first.is_char_boundary(first.len() - suffix) {
            suffix -= 1;
        }

        let without_text = (0..texts.len())
            .filter(move |_| texts.len() > 2)
            .map(move |index| {
                let mut texts = texts.clone();
                texts.remove(index);
                Self(texts)
            });
        let without_prefix_part = Self::parts(&first[..prefix]).map(move |range| {
            Self(
                texts
                    .iter()
                    .map(|text| format!("{}{}", &text[..range.start], &text[range.end..]))
                    .collect(),
            )
        });
        let suffix_start = first.len() - suffix;
        let without_suffix_part = Self::parts(&first[suffix_start..]).map(move |range| {
            Self(
                texts
                    .iter()
                    .map(|text| {
                        let start = text.len() - suffix;
                        format!(
                            "{}{}",
                            &text[..start + range.start],
                            &text[start + range.end..]
                        )
                    })
                    .collect(),
            )
        });
        let without_part_of_one = (0..texts.len()).flat_map(move |index| {
            Self::parts(&texts[index]).map(move |range| {
                let mut texts = texts.clone();
                texts[index].replace_range(range, "");
                Self(texts)
            })
        });
        without_text
            .chain(without_prefix_part)
            .chain(without_suffix_part)
            .chain(without_part_of_one)
    }

    /// The byte ranges of the parts of `text` to remove, on character boundaries: the whole text,
    /// its halves, its quarters, and so on down to single characters.
    fn parts(text: &str) -> impl Iterator<Item = Range<usize>> + use<> {
        let bounds: Vec<usize> = text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain([text.len()])
            .collect();
        let chars = bounds.len() - 1;
        std::iter::successors((chars > 0).then_some(chars), |&size| {
            (size > 1).then_some(size / 2)
        })
        .flat_map(move |size| (0..chars).step_by(size).map(move |at| (at, size)))
        .map(move |(at, size)| bounds[at]..bounds[(at + size).min(chars)])
    }
}

impl fmt::Display for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "the texts:")?;
        for (index, text) in self.0.iter().enumerate() {
            writeln!(f, "  {index}: {text:?}")?;
        }
        for (index, pair) in self.0.windows(2).enumerate() {
            let (old, new) = (&pair[0], &pair[1]);
            let mut start = old
                .bytes()
                .zip(new.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = old
                .bytes()
                .rev()
                .zip(new.bytes().rev())
                .take_while(|(a, b)| a == b)
                .count()
                .min(old.len().min(new.len()) - start);
            while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
                end -= 1;
            }
            writeln!(
                f,
                "edit {}: replaces {start}..{} ({:?}) with {:?}",
                index + 1,
                old.len() - end,
                &old[start..old.len() - end],
                &new[start..new.len() - end],
            )?;
        }
        if let Some((index, edited, expected)) = self.difference() {
            writeln!(f, "split_edited of text {index}: {edited:#?}")?;
            writeln!(f, "split of text {index}: {expected:#?}")?;
        }
        Ok(())
    }
}

/// The documents of a seed: the three-statement documents in an order of the seed, then random
/// documents.
struct Search {
    seed: u64,
    documents: usize,
    /// The three-statement documents, as `first * n² + second * n + third`, in the order they are
    /// checked.
    three_statements: Vec<usize>,
}

impl Search {
    fn new(seed: u64, documents: usize) -> Self {
        let mut three_statements: Vec<usize> = (0..STATEMENTS.len().pow(3)).collect();
        let mut rng = Rng::new(seed, u64::MAX);
        for index in (1..three_statements.len()).rev() {
            three_statements.swap(index, rng.below(index + 1));
        }
        Self {
            seed,
            documents,
            three_statements,
        }
    }

    /// Checks the documents on every core and panics with the first failing one, shrunk.
    fn run(&self) {
        println!("seed {}, {} documents", self.seed, self.documents);
        let started = Instant::now();
        let next = AtomicUsize::new(0);
        let edits = AtomicUsize::new(0);
        // The index of the first failing document so far, so that the others stop after it: the
        // failure reported is the first of the seed, whatever the number of threads.
        let first_failure = AtomicUsize::new(usize::MAX);
        let failure = Mutex::new(None);
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= self.documents || index > first_failure.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        match self.check(index) {
                            Ok(checked) => {
                                edits.fetch_add(checked, Ordering::Relaxed);
                            }
                            Err(case) => {
                                let mut failure = failure.lock().unwrap();
                                if first_failure.fetch_min(index, Ordering::Relaxed) > index {
                                    *failure = Some((index, case));
                                }
                            }
                        }
                    }
                });
            }
        });
        if let Some((index, case)) = failure.into_inner().unwrap() {
            let found = started.elapsed();
            let case = case.shrink();
            panic!(
                "split_edited differs from split in document {index} of seed {seed} \
                 (SPLIT_SEARCH_SEED={seed} SPLIT_SEARCH_DOCUMENTS={documents}), found after \
                 {found:.1?}, shrunk in {shrink:.1?} to\n{case}",
                seed = self.seed,
                documents = index + 1,
                shrink = started.elapsed() - found,
            );
        }
        println!(
            "{} edits checked in {:.1?}",
            edits.into_inner(),
            started.elapsed()
        );
    }

    /// Checks the edits of the `index`th document, and returns their number or the first
    /// failing case.
    fn check(&self, index: usize) -> Result<usize, Case> {
        let mut rng = Rng::new(self.seed, index as u64);
        if let Some(&document) = self.three_statements.get(index) {
            let n = STATEMENTS.len();
            let text = [document / (n * n), document / n % n, document % n]
                .map(|statement| STATEMENTS[statement])
                .concat();
            Self::check_edits(&text, Edit::all(&text), 1, &mut rng)
        } else {
            let statements =
                RANDOM_DOCUMENT_STATEMENTS.start + rng.below(RANDOM_DOCUMENT_STATEMENTS.len());
            let text: String = (0..statements)
                .map(|_| STATEMENTS[rng.below(STATEMENTS.len())])
                .collect();
            let first = Edit::sampled(&mut rng, &text);
            Self::check_edits(
                &text,
                std::iter::once(first),
                RANDOM_DOCUMENT_SECOND_EDITS,
                &mut rng,
            )
        }
    }

    /// Checks each of the `first_edits` of `text`, and `second_edits` sampled edits after each.
    fn check_edits(
        text: &str,
        first_edits: impl Iterator<Item = Edit>,
        second_edits: usize,
        rng: &mut Rng,
    ) -> Result<usize, Case> {
        let previous = split(text);
        let mut checked = 0;
        for first in first_edits {
            let new = first.apply(text);
            let edited = split_edited(text, &previous, &new);
            checked += 1;
            if edited != split(&new) {
                return Err(Case(vec![text.to_owned(), new]));
            }
            for _ in 0..second_edits {
                let newer = Edit::sampled(rng, &new).apply(&new);
                checked += 1;
                if split_edited(&new, &edited, &newer) != split(&newer) {
                    return Err(Case(vec![text.to_owned(), new, newer]));
                }
            }
        }
        Ok(checked)
    }
}
