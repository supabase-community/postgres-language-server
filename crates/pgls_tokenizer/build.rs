use std::env;
use std::fmt::Write;
use std::path::PathBuf;

/// Writes `Keyword::ALL` from `kwlist.h`, and `PlpgsqlKeyword` from `pl_reserved_kwlist.h` and
/// `pl_unreserved_kwlist.h`, in the libpg_query submodule that `pgls_query` builds, so the keywords
/// always match the parsers.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let include = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?)
        .join("../pgls_query/vendor/libpg_query/src/postgres/include");
    let header = |name: &str| {
        let path = include.join(name).canonicalize().map_err(|error| {
            format!("{name} not found ({error}). Run: git submodule update --init --recursive")
        })?;
        println!("cargo:rerun-if-changed={}", path.display());
        Ok::<_, String>(path)
    };
    let kwlist_path = header("parser/kwlist.h")?;

    // A row is `PG_KEYWORD("abort", ABORT_P, UNRESERVED_KEYWORD, BARE_LABEL)`.
    let mut keywords = Vec::new();
    for line in std::fs::read_to_string(&kwlist_path)?.lines() {
        let Some(row) = line.strip_prefix("PG_KEYWORD(") else {
            continue;
        };
        let fields: Vec<&str> = row.split([',', ')']).map(str::trim).collect();
        let [name, _token, category, label, ..] = fields[..] else {
            return Err(format!("unexpected kwlist.h row: {line}").into());
        };
        let category = match category {
            "UNRESERVED_KEYWORD" => "Unreserved",
            "COL_NAME_KEYWORD" => "ColName",
            "TYPE_FUNC_NAME_KEYWORD" => "TypeFuncName",
            "RESERVED_KEYWORD" => "Reserved",
            other => return Err(format!("unknown keyword category {other}").into()),
        };
        let bare_label = match label {
            "BARE_LABEL" => true,
            "AS_LABEL" => false,
            other => return Err(format!("unknown keyword label {other}").into()),
        };
        keywords.push((name.trim_matches('"').to_string(), category, bare_label));
    }
    // `KeywordCategory::of` searches the list by bytes; Postgres keeps it sorted by `strcmp`.
    keywords.sort();

    let mut out = String::from(
        "impl Keyword {\n    /// Every keyword of `kwlist.h`, sorted by name.\n    pub const ALL: &[Keyword] = &[\n",
    );
    for (name, category, bare_label) in keywords {
        writeln!(
            out,
            "        Keyword {{ name: {name:?}, category: KeywordCategory::{category}, bare_label: {bare_label} }},"
        )?;
    }
    out.push_str("    ];\n}\n");
    std::fs::write(PathBuf::from(env::var("OUT_DIR")?).join("keywords.rs"), out)?;

    // A row is `PG_KEYWORD("elsif", K_ELSIF)`; `elseif` and `elsif` share their token.
    let mut plpgsql_keywords = Vec::new();
    let mut tokens: Vec<(String, bool)> = Vec::new();
    for (file, reserved) in [
        ("pl_reserved_kwlist.h", true),
        ("pl_unreserved_kwlist.h", false),
    ] {
        for line in std::fs::read_to_string(header(file)?)?.lines() {
            let Some(row) = line.strip_prefix("PG_KEYWORD(") else {
                continue;
            };
            let fields: Vec<&str> = row.split([',', ')']).map(str::trim).collect();
            let [name, token, ..] = fields[..] else {
                return Err(format!("unexpected {file} row: {line}").into());
            };
            let Some(token) = token.strip_prefix("K_") else {
                return Err(format!("unexpected {file} token: {token}").into());
            };
            // `K_COLUMN_NAME` is `ColumnName`.
            let variant: String = token
                .split('_')
                .map(|part| {
                    let mut part = part.to_ascii_lowercase();
                    if let Some(first) = part.get_mut(..1) {
                        first.make_ascii_uppercase();
                    }
                    part
                })
                .collect();
            if !tokens.iter().any(|(known, _)| *known == variant) {
                tokens.push((variant.clone(), reserved));
            }
            plpgsql_keywords.push((name.trim_matches('"').to_string(), variant));
        }
    }
    // `PlpgsqlKeyword::of` searches the list by bytes, like `ScanKeywordLookup`.
    plpgsql_keywords.sort();
    tokens.sort();

    let mut out = String::from(
        "/// A keyword token of PL/pgSQL's grammar, like `K_BEGIN` or `K_ELSIF`, from\n\
         /// [`pl_reserved_kwlist.h`] and [`pl_unreserved_kwlist.h`], see [`PlpgsqlKeyword::of`].\n\
         ///\n\
         /// [`pl_reserved_kwlist.h`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_reserved_kwlist.h\n\
         /// [`pl_unreserved_kwlist.h`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_unreserved_kwlist.h\n\
         #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n\
         pub enum PlpgsqlKeyword {\n",
    );
    for (variant, _) in &tokens {
        writeln!(out, "    {variant},")?;
    }
    out.push_str(
        "}\n\nimpl PlpgsqlKeyword {\n    /// Every keyword by its lowercase name, sorted by name.\n    \
         pub const ALL: &[(&str, PlpgsqlKeyword)] = &[\n",
    );
    for (name, variant) in plpgsql_keywords {
        writeln!(out, "        ({name:?}, PlpgsqlKeyword::{variant}),")?;
    }
    out.push_str(
        "    ];\n\n    /// Whether it is in `pl_reserved_kwlist.h`.\n    \
         pub const fn is_reserved(self) -> bool {\n        matches!(\n            self,\n",
    );
    let reserved: Vec<String> = tokens
        .iter()
        .filter(|(_, reserved)| *reserved)
        .map(|(variant, _)| format!("PlpgsqlKeyword::{variant}"))
        .collect();
    writeln!(out, "            {}", reserved.join(" | "))?;
    out.push_str("        )\n    }\n}\n");
    std::fs::write(
        PathBuf::from(env::var("OUT_DIR")?).join("plpgsql_keywords.rs"),
        out,
    )?;

    Ok(())
}
