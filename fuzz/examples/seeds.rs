//! Writes the seeds of the fuzz targets to `fuzz/seeds/inputs/`, which `just fuzz` runs first:
//! every statement of Postgres' regression suite of every recorded version, and runs of
//! consecutive statements with the text between them, for the splitter. For a sample of the
//! statements, their variants with a statement keyword or an odd name in place of a name, or a
//! template directive or a parameter at a token boundary (`pgls_postgres_regress::Variant`), so
//! the fuzzers mutate from the rare grammar positions where our copies of the grammar go wrong.
//! The `.sql` and `.pg` files under the directories given as arguments, e.g. the corpus test's
//! sources in `target/tmp/corpus`, are cut into statements by the splitter and added the same
//! way; a directory that doesn't exist is skipped. Nothing of it is committed: the regression SQL
//! is in the repository already.
//!
//! Also writes a libFuzzer dictionary per target to `fuzz/seeds/<target>.dict`, see
//! [`Dictionary`], the seeds of `lsp_sessions` to `fuzz/seeds/lsp_sessions/`, see
//! [`SessionSeeds`], those of `lsp_messages` to `fuzz/seeds/lsp_messages/`, see
//! [`MessageSeeds`], and those of `lsp_steps` to `fuzz/seeds/lsp_steps/`, see [`StepSeeds`].

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
};

use pgls_lsp::testing::simulation::Session;
use pgls_postgres_regress::Variant;
use pgls_text_size::TextRange;
use pgls_tokenizer::Keyword;

/// The longest run of consecutive statements written as one seed, in bytes. Below the targets'
/// input limit.
const RUN_LEN_MAX: usize = 2000;

/// The most files read from the directories given as arguments.
const FILES_MAX: usize = 20_000;

/// How many regression statements have their variants written as seeds, spread evenly over the
/// distinct statements in sorted order.
const VARIANT_STATEMENTS: usize = 400;

/// The most variants of one statement written as seeds, spread evenly over its positions.
const VARIANTS_PER_STATEMENT: usize = 25;

fn main() {
    let seeds_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds");
    let inputs = seeds_dir.join("inputs");
    if inputs.exists() {
        fs::remove_dir_all(&inputs).expect("remove the old seeds");
    }
    fs::create_dir_all(&inputs).expect("create the seed directory");
    for dictionary in Dictionary::ALL {
        dictionary.write(&seeds_dir);
    }
    SessionSeeds::write(&seeds_dir);
    StepSeeds::write(&seeds_dir);

    let mut seeds = Seeds::default();
    let mut statements = BTreeSet::new();
    for version in pgls_postgres_regress::versions() {
        for file in version.files() {
            seeds.add(&file.source, file.statements.iter().map(|s| s.range));
            statements.extend(file.statements.iter().map(|s| file.sql(s).to_owned()));
        }
    }
    let before_variants = seeds.0.len();
    let step = (statements.len() / VARIANT_STATEMENTS).max(1);
    for sql in statements.iter().step_by(step) {
        let variants = Variant::of(sql);
        let step = (variants.len() / VARIANTS_PER_STATEMENT).max(1);
        seeds.0.extend(
            variants
                .into_iter()
                .step_by(step)
                .take(VARIANTS_PER_STATEMENT)
                .map(|variant| variant.sql),
        );
    }
    let variants = seeds.0.len() - before_variants;
    let mut dirs = std::env::args().skip(1).map(Into::into).collect::<Vec<_>>();
    // The formatter's fixtures, which reach nodes that the other sources rarely do.
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/pgls_pretty_print/tests/data"));
    let mut files = 0;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            if !path.extension().is_some_and(|e| e == "sql" || e == "pg") {
                continue;
            }
            // Files that aren't UTF-8 aren't seeds.
            let Ok(sql) = fs::read_to_string(&path) else {
                continue;
            };
            if files == FILES_MAX {
                eprintln!("seeds: read the first {FILES_MAX} files, skipping the rest");
                dirs.clear();
                break;
            }
            files += 1;
            seeds.add(
                &sql,
                pgls_statement_splitter::split(&sql).ranges.into_iter(),
            );
        }
    }
    let mut seeds = seeds.0.into_iter().collect::<Vec<_>>();
    seeds.sort();
    for (index, seed) in seeds.iter().enumerate() {
        fs::write(inputs.join(format!("{index:06}.sql")), seed).expect("write a seed");
    }
    MessageSeeds::write(&seeds_dir, &seeds);

    println!(
        "{} seeds ({variants} variants, {files} extra files) in {}",
        seeds.len(),
        inputs.display()
    );
}

/// The distinct seeds.
#[derive(Default)]
struct Seeds(HashSet<String>);

impl Seeds {
    /// Adds each statement of `source` and the runs of consecutive statements up to
    /// `RUN_LEN_MAX`.
    fn add(&mut self, source: &str, statements: impl Iterator<Item = TextRange>) {
        let mut run: Option<TextRange> = None;
        for statement in statements {
            self.0.insert(source[statement].to_owned());
            let longer = run.map_or(statement, |run| run.cover(statement));
            if usize::from(longer.len()) <= RUN_LEN_MAX {
                run = Some(longer);
                continue;
            }
            if let Some(run) = run {
                self.0.insert(source[run].to_owned());
            }
            run = Some(statement);
        }
        if let Some(run) = run {
            self.0.insert(source[run].to_owned());
        }
    }
}

/// The seeds of `lsp_sessions`: new random sessions on every run, drawn like those of the
/// proptest simulation. libFuzzer grows its inputs from the empty one a few bytes at a time, so
/// without them its sessions stay about half as long, too short to reach the server's races.
struct SessionSeeds;

impl SessionSeeds {
    /// About 90 s of sessions on CI.
    const COUNT: usize = 256;

    /// Writes new seeds to `<dir>/lsp_sessions/`, replacing the old ones.
    fn write(dir: &Path) {
        let dir = dir.join("lsp_sessions");
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("remove the old session seeds");
        }
        fs::create_dir_all(&dir).expect("create the session seed directory");
        for (index, input) in Session::random_inputs(Self::COUNT).iter().enumerate() {
            fs::write(dir.join(format!("{index:03}")), input).expect("write a session seed");
        }
        println!("{} sessions in {}", Self::COUNT, dir.display());
    }
}

/// The seeds of `lsp_steps`: long random inputs, new on every run. Every
/// byte is a choice of the walk, so libFuzzer's inputs, which grow from the empty one a few bytes
/// at a time, would stay too short to reach a settle after faults and edits without them.
struct StepSeeds;

impl StepSeeds {
    const COUNT: usize = 64;
    /// About 800 choices and two settles of the walk, half a second. Inputs of the whole limit of
    /// `just fuzz` take five.
    const LEN: usize = 1024;

    /// Writes new seeds to `<dir>/lsp_steps/`, replacing the old ones, from the bytes of a
    /// SplitMix64 generator seeded with the time.
    fn write(dir: &Path) {
        let dir = dir.join("lsp_steps");
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("remove the old step seeds");
        }
        fs::create_dir_all(&dir).expect("create the step seed directory");
        let mut state = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos() as u64);
        for index in 0..Self::COUNT {
            let input: Vec<u8> = (0..Self::LEN)
                .map(|_| {
                    state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let mut x = state;
                    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    (x ^ (x >> 31)) as u8
                })
                .collect();
            fs::write(dir.join(format!("{index:03}")), input).expect("write a step seed");
        }
        println!("{} walks in {}", Self::COUNT, dir.display());
    }
}

/// The seeds of `lsp_messages`: a sample of the SQL seeds, spread evenly over them. It runs a few
/// hundred inputs a second on CI, so all of them took its whole nightly time to replay.
struct MessageSeeds;

impl MessageSeeds {
    /// About 30 s of replay on CI.
    const COUNT: usize = 10_000;

    /// Writes the sample of `seeds` to `<dir>/lsp_messages/`, replacing the old one.
    fn write(dir: &Path, seeds: &[String]) {
        let dir = dir.join("lsp_messages");
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("remove the old message seeds");
        }
        fs::create_dir_all(&dir).expect("create the message seed directory");
        let sample = seeds
            .iter()
            .step_by(seeds.len().div_ceil(Self::COUNT).max(1))
            .collect::<Vec<_>>();
        for (index, seed) in sample.iter().enumerate() {
            fs::write(dir.join(format!("{index:05}.sql")), seed).expect("write a message seed");
        }
        println!("{} message seeds in {}", sample.len(), dir.display());
    }
}

/// The dictionary of a fuzz target: tokens that libFuzzer inserts into its inputs, which byte
/// mutations rarely build on their own. Every target gets Postgres' keywords, from `kwlist.h` of the
/// libpg_query submodule (`Keyword::ALL`), so they follow an upgrade.
struct Dictionary {
    target: &'static str,
    tokens: &'static [&'static [&'static str]],
}

impl Dictionary {
    const ALL: [Self; 4] = [
        Self {
            target: "splitter_vs_parser",
            tokens: &[Self::SQL],
        },
        Self {
            target: "formatter_roundtrip",
            tokens: &[Self::SQL, Self::TEMPLATES],
        },
        Self {
            target: "lexer_vs_scan",
            tokens: &[Self::SQL],
        },
        Self {
            target: "lsp_messages",
            tokens: &[Self::SQL],
        },
    ];

    /// Tokens of SQL and the syntax around it that the lexer reads: quotes with their prefixes,
    /// dollar quotes, comments, parameters, psql variables and operators.
    const SQL: &[&str] = &[
        ";", "(", ")", "[", "]", ",", ".", ".*", "'", "\"", "''", "E'", "e'", "U&'", "U&\"", "B'",
        "X'", "N'", "\\", "$$", "$a$", "$_$", "--", "/*", "*/", "$1", "$2", "?", "@p", ":p",
        ":'p'", ":\"p\"", ":{?p}", "\\gset", "\\.", "::", ":=", "=>", "<>", "!=", "<=", ">=", "||",
        "->", "->>", "#>", "#>>", "@>", "<@", "&&", "~~", "!~~", "~*", "-|-", "?|", "@@", "+-",
        "-+", "*/*", "1e", "0x", "0b", "0o", "1_000", ".5",
    ];

    /// The directives of the templates the formatter reads: Go's printf verbs and Rust's fmt
    /// arguments.
    const TEMPLATES: &[&str] = &[
        "%s", "%d", "%v", "%q", "%%", "%[1]s", "%-5d", "%.2f", "%*d", "{}", "{{", "}}", "{0}",
        "{name}", "{:?}", "{0:>5}",
    ];

    /// Writes the dictionary to `<dir>/<target>.dict`.
    fn write(&self, dir: &Path) {
        let mut dict = String::new();
        let mut entries = 0;
        let keywords = Keyword::ALL.iter().map(|keyword| keyword.name);
        for token in keywords.chain(self.tokens.iter().flat_map(|tokens| tokens.iter().copied())) {
            // An entry is a C string literal; every token is ASCII.
            dict.push('"');
            for c in token.chars() {
                if matches!(c, '"' | '\\') {
                    dict.push('\\');
                }
                dict.push(c);
            }
            dict.push_str("\"\n");
            entries += 1;
        }
        let path = dir.join(format!("{}.dict", self.target));
        fs::write(&path, dict).expect("write a dictionary");
        println!("{entries} tokens in {}", path.display());
    }
}
