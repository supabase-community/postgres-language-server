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
//! [`MessageSeeds`], those of `lsp_steps` to `fuzz/seeds/lsp_steps/`, see [`StepSeeds`], and those
//! of `plpgsql_parse` to `fuzz/seeds/plpgsql_parse/`, see [`PlpgsqlSeeds`].

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
};

use pgls_lsp::testing::simulation::Session;
use pgls_postgres_regress::Variant;
use pgls_query_ext::function_body::Language;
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

/// The libpg_query submodule, from `fuzz/`.
const LIBPG_QUERY: &str = "../crates/pgls_query/vendor/libpg_query";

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
    PlpgsqlSeeds::write(&seeds_dir, &statements);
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

/// The seeds of `plpgsql_parse`: the bodies of the PL/pgSQL functions and `DO` blocks of the
/// regression suite and of libpg_query's PL/pgSQL tests.
struct PlpgsqlSeeds;

impl PlpgsqlSeeds {
    /// libpg_query's PL/pgSQL tests in its submodule, files and directories of `.sql` files.
    const LIBPG_QUERY_TESTS: [&str; 2] = ["test/plpgsql_samples.sql", "test/sql/plpgsql_regress"];

    /// Writes the bodies in `statements` and in libpg_query's tests to `<dir>/plpgsql_parse/`,
    /// replacing the old ones.
    fn write(dir: &Path, statements: &BTreeSet<String>) {
        let dir = dir.join("plpgsql_parse");
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("remove the old PL/pgSQL seeds");
        }
        fs::create_dir_all(&dir).expect("create the PL/pgSQL seed directory");
        let libpg_query = Path::new(env!("CARGO_MANIFEST_DIR")).join(LIBPG_QUERY);
        let mut tests = Vec::new();
        for path in Self::LIBPG_QUERY_TESTS.map(|path| libpg_query.join(path)) {
            let paths = match fs::read_dir(&path) {
                Ok(entries) => entries
                    .map(|entry| entry.expect("read libpg_query's tests").path())
                    .collect(),
                Err(_) => vec![path],
            };
            for path in paths {
                let sql = fs::read_to_string(&path).expect("read a test of libpg_query");
                let split = pgls_statement_splitter::split(&sql);
                tests.extend(split.ranges.into_iter().map(|range| sql[range].to_owned()));
            }
        }
        let bodies = statements
            .iter()
            .chain(&tests)
            .filter_map(|sql| Self::body(sql))
            .collect::<BTreeSet<_>>();
        for (index, body) in bodies.iter().enumerate() {
            fs::write(dir.join(format!("{index:05}.sql")), body).expect("write a PL/pgSQL seed");
        }
        println!("{} PL/pgSQL bodies in {}", bodies.len(), dir.display());
    }

    /// The body of `sql` if it is a `CREATE FUNCTION` or a `DO` statement in PL/pgSQL, the
    /// language of a `DO` block without `LANGUAGE`.
    fn body(sql: &str) -> Option<String> {
        let statement = pgls_query::parse(sql).ok()?.into_root()?;
        if Language::of_statement(&statement) != Some(Language::PlPgSql) {
            return None;
        }
        statement.string_body().map(str::to_owned)
    }
}

/// The dictionary of a fuzz target: tokens that libFuzzer inserts into its inputs, which byte
/// mutations rarely build on their own. Every target gets Postgres' keywords, from `kwlist.h` of the
/// libpg_query submodule (`Keyword::ALL`), so they follow an upgrade.
struct Dictionary {
    target: &'static str,
    tokens: &'static [&'static [&'static str]],
    /// Whether the target also gets PL/pgSQL's keywords, from `pl_reserved_kwlist.h` and
    /// `pl_unreserved_kwlist.h` of the submodule.
    plpgsql_keywords: bool,
}

impl Dictionary {
    const ALL: [Self; 5] = [
        Self {
            target: "splitter_vs_parser",
            tokens: &[Self::SQL],
            plpgsql_keywords: false,
        },
        Self {
            target: "formatter_roundtrip",
            tokens: &[Self::SQL, Self::TEMPLATES],
            plpgsql_keywords: false,
        },
        Self {
            target: "lexer_vs_scan",
            tokens: &[Self::SQL],
            plpgsql_keywords: false,
        },
        Self {
            target: "lsp_messages",
            tokens: &[Self::SQL],
            plpgsql_keywords: false,
        },
        Self {
            target: "plpgsql_parse",
            tokens: &[Self::SQL, Self::PLPGSQL],
            plpgsql_keywords: true,
        },
    ];

    /// PL/pgSQL's keyword lists in the libpg_query submodule.
    const PLPGSQL_KEYWORD_LISTS: [&str; 2] = [
        "src/postgres/include/pl_reserved_kwlist.h",
        "src/postgres/include/pl_unreserved_kwlist.h",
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

    /// The syntax of PL/pgSQL around its keywords: assignments, labels, ranges, the types of
    /// variables, directives and the statements of more than one word.
    const PLPGSQL: &[&str] = &[
        ":=",
        "<<lbl>>",
        "..",
        "%TYPE",
        "%ROWTYPE",
        "GET DIAGNOSTICS",
        "GET STACKED DIAGNOSTICS",
        "FOREACH x SLICE 1 IN ARRAY",
        "RETURN QUERY",
        "RETURN QUERY EXECUTE",
        "RETURN NEXT",
        "#variable_conflict use_variable",
        "#print_strict_params on",
        "#option dump",
        "ALIAS FOR $1",
        "EXCEPTION WHEN",
        "WHEN OTHERS THEN",
        "END IF;",
        "END LOOP;",
        "END CASE;",
        "EXIT WHEN",
        "INTO STRICT",
        "IN REVERSE",
        "SQLSTATE '22012'",
        "USING ERRCODE =",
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
        let mut keywords = Keyword::ALL
            .iter()
            .map(|keyword| keyword.name.to_owned())
            .collect::<Vec<_>>();
        if self.plpgsql_keywords {
            keywords.extend(Self::read_plpgsql_keywords());
        }
        let tokens = self.tokens.iter().flat_map(|tokens| tokens.iter().copied());
        for token in keywords.iter().map(String::as_str).chain(tokens) {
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

    /// PL/pgSQL's keywords, from rows like `PG_KEYWORD("elsif", K_ELSIF)`.
    fn read_plpgsql_keywords() -> Vec<String> {
        let libpg_query = Path::new(env!("CARGO_MANIFEST_DIR")).join(LIBPG_QUERY);
        Self::PLPGSQL_KEYWORD_LISTS
            .iter()
            .flat_map(|list| {
                fs::read_to_string(libpg_query.join(list))
                    .expect("read a PL/pgSQL keyword list")
                    .lines()
                    .filter_map(|line| {
                        Some(
                            line.strip_prefix("PG_KEYWORD(\"")?
                                .split_once('"')?
                                .0
                                .to_owned(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}
