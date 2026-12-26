use glob::glob;
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

static LIB_NAME: &str = "pg_query";

/// The fields of `Node` whose variants of `NodeEnum` are boxed because their message is large, one
/// per line. `pgls_query_macros` reads the same list.
const BOXED_NODES: &str = include_str!("boxed_nodes.txt");

struct Layout {
    include_dir: PathBuf,
    lib_dir: Option<PathBuf>, // Some => system/dynamic; None => vendored/static
    header: PathBuf,
    proto: Option<PathBuf>,
    c_src_roots: Vec<PathBuf>,
    extra_includes: Vec<PathBuf>,
    build_root: PathBuf, // base where vendor/protobuf live
}

impl Layout {
    /// libpg_query installed at `prefix` by `make install prefix=...`, e.g. by Homebrew. It is
    /// linked as it is, without the patches of the vendored sources (`PL_SCANNER_PATCHES`), so
    /// its line numbers of PL/pgSQL statements take time quadratic in the size of a body.
    fn system(prefix: &Path, vendor_root: &Path) -> Result<Layout, String> {
        let include = prefix.join("include");
        let lib = prefix.join("lib");
        let header = include.join(format!("{LIB_NAME}.h"));
        if !header.exists() {
            return Err(format!(
                "LIBPG_QUERY_PATH set, but header not found: {}",
                header.display()
            ));
        }
        let sys_proto = include.join(LIB_NAME).join(format!("{LIB_NAME}.proto"));
        println!("cargo:rerun-if-changed={}", sys_proto.display());
        // The committed `protobuf.rs` and the nodes of `pgls_query_macros` follow the submodule's
        // proto, so a library of another version would have its parse trees decoded wrongly.
        let vendored_proto = vendor_root
            .join("protobuf")
            .join(format!("{LIB_NAME}.proto"));
        if let (Ok(installed), Ok(vendored)) =
            (std::fs::read(&sys_proto), std::fs::read(&vendored_proto))
            && installed != vendored
        {
            return Err(format!(
                "{} differs from {}: LIBPG_QUERY_PATH must point to the libpg_query version the submodule pins",
                sys_proto.display(),
                vendored_proto.display()
            ));
        }
        Ok(Layout {
            include_dir: include,
            lib_dir: Some(lib),
            header,
            proto: sys_proto.exists().then_some(sys_proto),
            c_src_roots: vec![],
            extra_includes: vec![],
            build_root: prefix.to_path_buf(),
        })
    }

    fn vendored(vendor_root: &Path) -> Result<Layout, String> {
        // Ensure submodule content exists
        if !vendor_root.join("src").exists() {
            return Err(
                "libpg_query submodule not found. Run: git submodule update --init --recursive"
                    .into(),
            );
        }

        // Compile straight from the submodule, so that no file of another libpg_query version (e.g.
        // a copy in a cached `OUT_DIR`) ends up in the build. Rerun when its sources change, e.g.
        // when the submodule moves to another commit.
        for input in [
            format!("{LIB_NAME}.h"),
            "postgres_deparse.h".into(),
            "pg_query_scan_tokens.h".into(),
            "src".into(),
            "protobuf".into(),
            "vendor".into(),
        ] {
            println!(
                "cargo:rerun-if-changed={}",
                vendor_root.join(input).display()
            );
        }

        let root = vendor_root.to_path_buf();
        let header = root.join(format!("{LIB_NAME}.h"));
        let proto = root.join("protobuf").join(format!("{LIB_NAME}.proto"));

        let extra_includes = vec![
            root.join("."),
            root.join("vendor"),
            root.join("vendor/upb"),
            root.join("vendor/upb/third_party/utf8_range"),
            root.join("src/postgres/include"),
            root.join("src/include"),
        ];

        Ok(Layout {
            include_dir: root.clone(),
            lib_dir: None,
            header,
            proto: proto.exists().then_some(proto),
            c_src_roots: vec![root.join("src"), root.join("src/postgres")],
            extra_includes,
            build_root: root,
        })
    }
}

fn run_bindgen(
    header: &Path,
    include_dirs: &[PathBuf],
    is_emscripten: bool,
    out_bindings: &Path,
) -> Result<(), String> {
    let mut b = bindgen::Builder::default()
        .header(
            header
                .to_str()
                .ok_or_else(|| format!("header path {} is not UTF-8", header.display()))?,
        )
        // Allowlist only the functions we need
        .allowlist_function("pg_query_parse_protobuf")
        .allowlist_function("pg_query_scan")
        .allowlist_function("pg_query_deparse_protobuf")
        .allowlist_function("pg_query_normalize")
        .allowlist_function("pg_query_fingerprint")
        .allowlist_function("pg_query_split_with_parser")
        .allowlist_function("pg_query_split_with_scanner")
        .allowlist_function("pg_query_parse_plpgsql_protobuf")
        .allowlist_function("pg_query_free_protobuf_parse_result")
        .allowlist_function("pg_query_free_scan_result")
        .allowlist_function("pg_query_free_deparse_result")
        .allowlist_function("pg_query_free_normalize_result")
        .allowlist_function("pg_query_free_fingerprint_result")
        .allowlist_function("pg_query_free_split_result")
        .allowlist_function("pg_query_free_plpgsql_protobuf_parse_result")
        // Allowlist the types used by these functions
        .allowlist_type("PgQueryProtobufParseResult")
        .allowlist_type("PgQueryScanResult")
        .allowlist_type("PgQueryError")
        .allowlist_type("PgQueryProtobuf")
        .allowlist_type("PgQueryDeparseResult")
        .allowlist_type("PgQueryNormalizeResult")
        .allowlist_type("PgQueryFingerprintResult")
        .allowlist_type("PgQuerySplitResult")
        .allowlist_type("PgQuerySplitStmt")
        .allowlist_type("PgQueryPlpgsqlProtobufParseResult")
        // Also generate bindings for size_t since it's used in PgQueryProtobuf
        .allowlist_type("size_t")
        .allowlist_var("PG_VERSION_NUM");

    for inc in include_dirs {
        b = b.clang_arg(format!("-I{}", inc.display()));
    }

    if is_emscripten {
        b = b.clang_arg("--target=wasm32-unknown-emscripten");

        // Add emscripten sysroot includes
        // Try multiple possible paths for different Emscripten installations
        let mut found_sysroot = false;
        if let Ok(emsdk) = env::var("EMSDK") {
            // Try standard EMSDK path
            let standard_path = format!("{emsdk}/upstream/emscripten/cache/sysroot/include");
            // Try Nix path (uses share/emscripten instead of upstream/emscripten)
            let nix_path = format!("{emsdk}/share/emscripten/cache/sysroot/include");

            if Path::new(&nix_path).exists() {
                b = b.clang_arg(format!("-I{nix_path}"));
                found_sysroot = true;
            } else if Path::new(&standard_path).exists() {
                b = b.clang_arg(format!("-I{standard_path}"));
                found_sysroot = true;
            }
        }

        if !found_sysroot {
            // Fallback to default path
            b = b.clang_arg("-I/emsdk/upstream/emscripten/cache/sysroot/include");
        }

        b = b.clang_arg("-D__EMSCRIPTEN__");

        if let Ok(extra) = env::var("BINDGEN_EXTRA_CLANG_ARGS") {
            for arg in extra.split_whitespace() {
                b = b.clang_arg(arg);
            }
        }
    }

    b.generate()
        .map_err(|_| "bindgen failed".to_string())?
        .write_to_file(out_bindings)
        .map_err(|e| e.to_string())
}

fn maybe_generate_prost(
    proto_candidates: &[PathBuf],
    out_dir_src: &Path,
    out_dir_real: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let protoc_ok = Command::new("protoc")
        .arg("--version")
        .status()
        .ok()
        .map(|s| s.success())
        .unwrap_or(false);
    if !protoc_ok {
        println!("skipping protobuf generation (no protoc)");
        return Ok(());
    }
    let proto = proto_candidates.iter().find(|p| p.exists());
    if let Some(p) = proto {
        println!("generating protobuf from {}", p.display());
        unsafe {
            env::set_var("OUT_DIR", out_dir_src);
        }
        let inc = p
            .parent()
            .ok_or("the .proto file has no parent directory")?;
        let mut config = prost_build::Config::new();
        for field in BOXED_NODES.lines() {
            config.boxed(format!(".pg_query.Node.node.{field}"));
        }
        config.compile_protos(&[p], &[inc])?;
        std::fs::rename(
            out_dir_src.join("pg_query.rs"),
            out_dir_src.join("protobuf.rs"),
        )
        .ok();
        unsafe {
            env::set_var("OUT_DIR", out_dir_real);
        }
    } else {
        println!("skipping protobuf generation (no .proto found)");
    }
    Ok(())
}

/// The file of libpg_query that [`patch_pl_scanner`] patches, compiled from `OUT_DIR` instead.
const PL_SCANNER_FILE: &str = "src_pl_plpgsql_src_pl_scanner.c";

/// The text of the file that [`patch_pl_scanner`] replaces, each with what replaces it.
///
/// `plpgsql_location_to_lineno` counts the lines of a body from its top again whenever a
/// location goes backwards, which it does for every statement that PL/pgSQL reduces after the
/// statements inside it (`IF`, `LOOP`, `CASE`, a block), so that a body costs
/// O(statements × lines): about half of `check` on a body of 32k lines. The patch finds the line
/// of a location before the current line by binary search in a table of the line starts that
/// it builds the first time a location goes backwards, O(lines) once and O(log lines) per
/// statement, and counts forward from the current line as before, so that the lines are the
/// same.
/// https://github.com/pganalyze/libpg_query/blob/c55d8c6b46520f360c8af3d134585428fb0a5434/src/postgres/src_pl_plpgsql_src_pl_scanner.c#L597-L618
const PL_SCANNER_PATCHES: &[(&str, &str)] = &[
    (
        "\tconst char *cur_line_start;\n\tconst char *cur_line_end;\n\tint\t\t\tcur_line_num;\n};",
        "\tconst char *cur_line_start;\n\tconst char *cur_line_end;\n\tint\t\t\tcur_line_num;\n\n\t/* pgls: the offsets of the line starts, built on the first backward location */\n\tint\t\t   *pgls_line_starts;\n\tint\t\t\tpgls_num_line_starts;\n};",
    ),
    (
        "\t/* be correct, but not fast, if input location goes backwards */\n\tif (loc < yyextra->cur_line_start)\n\t\tlocation_lineno_init(yyscanner);\n",
        r#"	/*
	 * pgls: if the location goes backwards, find its line by binary search in
	 * a table of the line starts instead of counting from the top again.
	 */
	if (loc < yyextra->cur_line_start)
	{
		const int  *starts;
		int			lo;
		int			hi;

		if (yyextra->pgls_line_starts == NULL)
		{
			const char *p;
			int			n = 1;
			int			i = 0;

			for (p = strchr(yyextra->scanorig, '\n'); p != NULL; p = strchr(p + 1, '\n'))
				n++;
			yyextra->pgls_line_starts = (int *) palloc(sizeof(int) * (Size) n);
			yyextra->pgls_line_starts[i++] = 0;
			for (p = strchr(yyextra->scanorig, '\n'); p != NULL; p = strchr(p + 1, '\n'))
				yyextra->pgls_line_starts[i++] = (int) (p + 1 - yyextra->scanorig);
			yyextra->pgls_num_line_starts = n;
		}

		/* the last line that starts at or before the location; line 1 starts at 0 */
		starts = yyextra->pgls_line_starts;
		lo = 0;
		hi = yyextra->pgls_num_line_starts - 1;
		while (lo < hi)
		{
			int			mid = lo + (hi - lo + 1) / 2;

			if (starts[mid] <= location)
				lo = mid;
			else
				hi = mid - 1;
		}
		yyextra->cur_line_start = yyextra->scanorig + starts[lo];
		yyextra->cur_line_num = lo + 1;
		yyextra->cur_line_end = strchr(yyextra->cur_line_start, '\n');
	}
"#,
    ),
];

/// Writes libpg_query's `pl_scanner.c` with [`PL_SCANNER_PATCHES`] applied to `out_dir` and
/// returns its path. Fails if the text to replace isn't in the file exactly once, e.g. after
/// an upgrade of libpg_query changed it, so that the patch can't get lost silently: then port
/// it to the new text, or drop it if Postgres fixed the function.
fn patch_pl_scanner(original: &Path, out_dir: &Path) -> Result<PathBuf, String> {
    // A checkout on Windows may have CRLF line endings, which the patches don't.
    let mut text = std::fs::read_to_string(original)
        .map_err(|error| format!("reading {}: {error}", original.display()))?
        .replace("\r\n", "\n");
    for (find, replace) in PL_SCANNER_PATCHES {
        if text.matches(find).count() != 1 {
            return Err(format!(
                "{} doesn't contain this text exactly once, so the patch of `plpgsql_location_to_lineno` in crates/pgls_query/build.rs needs porting to it:\n{find}",
                original.display()
            ));
        }
        text = text.replacen(find, replace, 1);
    }
    let patched = out_dir.join(PL_SCANNER_FILE);
    std::fs::write(&patched, text)
        .map_err(|error| format!("writing {}: {error}", patched.display()))?;
    Ok(patched)
}

fn compile_c_if_needed(
    layout: &Layout,
    is_emscripten: bool,
    target: &str,
    out_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if layout.lib_dir.is_some() {
        return Ok(());
    } // System lib, nothing to compile, so nothing to patch either (see `PL_SCANNER_PATCHES`).

    let mut cc = cc::Build::new();
    if is_emscripten {
        cc.compiler("emcc").archiver("emar");
    }

    let mut pl_scanner_patched = false;
    for root in &layout.c_src_roots {
        let pattern = root.join("*.c");
        let pattern = pattern
            .to_str()
            .ok_or_else(|| format!("source path {} is not UTF-8", pattern.display()))?;
        for p in glob(pattern)?.flatten() {
            if p.file_name().and_then(|name| name.to_str()) == Some(PL_SCANNER_FILE) {
                cc.file(patch_pl_scanner(&p, out_dir)?);
                pl_scanner_patched = true;
            } else {
                cc.file(p);
            }
        }
    }
    if !pl_scanner_patched {
        return Err(format!(
            "{PL_SCANNER_FILE} not found in libpg_query, so the patch of `plpgsql_location_to_lineno` in crates/pgls_query/build.rs needs porting"
        )
        .into());
    }

    // Add vendor files (see `UPB_SRC_FILES` in libpg_query's Makefile)
    cc.file(layout.build_root.join("vendor/upb/upb.c"));
    cc.file(
        layout
            .build_root
            .join("vendor/upb/third_party/utf8_range/utf8_range.c"),
    );
    cc.file(layout.build_root.join("vendor/xxhash/xxhash.c"));
    cc.file(layout.build_root.join("protobuf/pg_query.upb_minitable.c"));

    for inc in &layout.extra_includes {
        cc.include(inc);
    }
    cc.warnings(false);

    // The objects name their sources by these absolute paths, in the debug information and in
    // `__FILE__` of Postgres' `elog`. Relative to the workspace root instead, they are the same in
    // every checkout, so mbx restores them in another checkout or worktree instead of compiling
    // libpg_query again.
    // `build_root` is `<workspace>/crates/pgls_query/vendor/libpg_query` here.
    let compiler = cc.get_compiler();
    if (compiler.is_like_gnu() || compiler.is_like_clang())
        && let Some(workspace_root) = layout.build_root.ancestors().nth(4)
    {
        cc.flag(format!("-ffile-prefix-map={}=.", workspace_root.display()));
    }

    let is_debug = env::var("PROFILE").ok().as_deref() == Some("debug")
        || env::var("DEBUG").ok().as_deref() == Some("1");
    if is_debug {
        cc.define("USE_ASSERT_CHECKING", None);
    }
    if target.contains("windows") && !is_emscripten {
        cc.include(layout.include_dir.join("src/postgres/include/port/win32"));
        if target.contains("msvc") {
            cc.include(
                layout
                    .include_dir
                    .join("src/postgres/include/port/win32_msvc"),
            );
        }
    }

    println!("cargo:rustc-link-lib=static={LIB_NAME}");
    cc.compile(LIB_NAME);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let src_dir = manifest_dir.join("src");
    let target = env::var("TARGET")?;
    let is_emscripten = target.contains("emscripten");

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LIBPG_QUERY_PATH");
    println!("cargo:rustc-link-search=native={}", out_dir.display());

    let vendor_root = manifest_dir.join("vendor").join("libpg_query");
    let layout = if let Ok(p) = env::var("LIBPG_QUERY_PATH") {
        println!("using system libpg_query at {p}");
        Layout::system(Path::new(&p), &vendor_root)?
    } else {
        println!("using vendored libpg_query (submodule)");
        Layout::vendored(&vendor_root)?
    };

    if let Some(lib_dir) = &layout.lib_dir {
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
        println!("cargo:rustc-link-lib={LIB_NAME}");
    }

    compile_c_if_needed(&layout, is_emscripten, &target, &out_dir)?;

    let mut include_dirs = vec![layout.include_dir.clone()];
    include_dirs.extend(layout.extra_includes.clone());
    let bindings_path = out_dir.join("bindings.rs");
    run_bindgen(&layout.header, &include_dirs, is_emscripten, &bindings_path)?;

    // Emscripten-specific post-processing
    if is_emscripten {
        let mut bindings_content = std::fs::read_to_string(&bindings_path)?;
        if !bindings_content.contains("extern \"C\"") {
            bindings_content.push_str("\nunsafe extern \"C\" {\n");
            bindings_content.push_str("    pub fn pg_query_scan(input: *const ::std::os::raw::c_char) -> PgQueryScanResult;\n");
            bindings_content.push_str("    pub fn pg_query_parse_protobuf(input: *const ::std::os::raw::c_char) -> PgQueryProtobufParseResult;\n");
            bindings_content.push_str("    pub fn pg_query_parse_plpgsql_protobuf(input: *const ::std::os::raw::c_char) -> PgQueryPlpgsqlProtobufParseResult;\n");
            bindings_content.push_str("    pub fn pg_query_deparse_protobuf(protobuf: PgQueryProtobuf) -> PgQueryDeparseResult;\n");
            bindings_content.push_str("    pub fn pg_query_normalize(input: *const ::std::os::raw::c_char) -> PgQueryNormalizeResult;\n");
            bindings_content.push_str("    pub fn pg_query_fingerprint(input: *const ::std::os::raw::c_char) -> PgQueryFingerprintResult;\n");
            bindings_content.push_str("    pub fn pg_query_split_with_parser(input: *const ::std::os::raw::c_char) -> PgQuerySplitResult;\n");
            bindings_content.push_str("    pub fn pg_query_split_with_scanner(input: *const ::std::os::raw::c_char) -> PgQuerySplitResult;\n");
            bindings_content
                .push_str("    pub fn pg_query_free_scan_result(result: PgQueryScanResult);\n");
            bindings_content.push_str("    pub fn pg_query_free_protobuf_parse_result(result: PgQueryProtobufParseResult);\n");
            bindings_content.push_str("    pub fn pg_query_free_plpgsql_protobuf_parse_result(result: PgQueryPlpgsqlProtobufParseResult);\n");
            bindings_content.push_str(
                "    pub fn pg_query_free_deparse_result(result: PgQueryDeparseResult);\n",
            );
            bindings_content.push_str(
                "    pub fn pg_query_free_normalize_result(result: PgQueryNormalizeResult);\n",
            );
            bindings_content.push_str(
                "    pub fn pg_query_free_fingerprint_result(result: PgQueryFingerprintResult);\n",
            );
            bindings_content
                .push_str("    pub fn pg_query_free_split_result(result: PgQuerySplitResult);\n");
            bindings_content.push_str("}\n");
            std::fs::write(&bindings_path, bindings_content)?;
        }
    }

    // Protobuf generation (optional, uses pre-generated file as fallback)
    let candidates = layout.proto.into_iter().collect::<Vec<_>>();
    maybe_generate_prost(&candidates, &src_dir, &out_dir)?;

    write_builtin_types(&manifest_dir, &out_dir)?;
    if env::var_os("CARGO_FEATURE_TESTING").is_some() {
        write_grammar_tables(&manifest_dir, &out_dir)?;
    }

    Ok(())
}

/// Writes the names of the types that libpg_query knows without a catalog, those of
/// `pg_catalog`, sorted, from the table of `pg_query_pg_type.c` in the libpg_query submodule. A
/// row is `{ BOOLOID, "bool", 1, true, ... },`.
fn write_builtin_types(
    manifest_dir: &Path,
    out_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = manifest_dir
        .join("vendor/libpg_query/src/include/pg_query_pg_type.c")
        .canonicalize()
        .map_err(|error| {
            format!(
                "pg_query_pg_type.c not found ({error}). Run: git submodule update --init --recursive"
            )
        })?;
    println!("cargo:rerun-if-changed={}", path.display());
    let mut names = std::fs::read_to_string(&path)?
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("{ "))
        .map(|row| {
            row.split('"')
                .nth(1)
                .map(str::to_owned)
                .ok_or_else(|| format!("unexpected pg_query_pg_type.c row: {row}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if names.is_empty() {
        return Err("no types in pg_query_pg_type.c".into());
    }
    names.sort();
    std::fs::write(out_dir.join("builtin_types.rs"), format!("&{names:?}\n"))?;
    Ok(())
}

/// The arrays of Bison's parse tables in `gram.c` that `LrParser` runs, and of the rules it
/// derives sentences from, and the type of their elements in Rust.
const GRAMMAR_ARRAYS: &[(&str, &str)] = &[
    ("yytranslate", "u16"),
    ("yyr1", "u16"),
    ("yyr2", "u8"),
    ("yyprhs", "u16"),
    ("yyrhs", "i16"),
    ("yydefact", "u16"),
    ("yydefgoto", "i16"),
    ("yypact", "i32"),
    ("yypgoto", "i16"),
    ("yytable", "i16"),
    ("yycheck", "i16"),
];

/// The constants of `gram.c` that `LrParser` needs besides the arrays.
const GRAMMAR_DEFINES: &[&str] = &[
    "YYFINAL",
    "YYNTOKENS",
    "YYNRULES",
    "YYUNDEFTOK",
    "YYMAXUTOK",
    "YYPACT_NINF",
    "YYTABLE_NINF",
    "YYMAXDEPTH",
];

/// Writes the parse tables of Postgres' grammar from the `gram.c` of the libpg_query submodule,
/// for `LrParser` behind the `testing` feature. Bison 2.3 writes each array as `static const
/// <type> <name>[] = { 1, 2, ... };`, each constant as `#define NAME value`, and the names of the
/// symbols as `static const char *const yytname[] = { "$end", "','", ..., 0 };`.
fn write_grammar_tables(
    manifest_dir: &Path,
    out_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let gram_path = manifest_dir
        .join("vendor/libpg_query/src/postgres/src_backend_parser_gram.c")
        .canonicalize()
        .map_err(|error| {
            format!("gram.c not found ({error}). Run: git submodule update --init --recursive")
        })?;
    println!("cargo:rerun-if-changed={}", gram_path.display());
    // A Windows checkout may have `\r\n` line ends, which the searches below don't expect.
    let gram = std::fs::read_to_string(&gram_path)?.replace("\r\n", "\n");

    let mut out = String::from("// The parse tables of `gram.c`, written by `build.rs`.\n");
    for name in GRAMMAR_DEFINES {
        let value = gram
            .lines()
            .find_map(|line| {
                let mut words = line.trim_start_matches(['#', ' ']).split_whitespace();
                (words.next() == Some("define") && words.next() == Some(*name))
                    .then(|| words.next())
                    .flatten()
            })
            .ok_or_else(|| format!("no `#define {name}` in gram.c"))?;
        let value: i32 = value.parse()?;
        out.push_str(&format!("pub(super) const {name}: i32 = {value};\n"));
    }
    for (name, rust_type) in GRAMMAR_ARRAYS {
        let start = gram
            .find(&format!(" {name}[] =\n"))
            .ok_or_else(|| format!("no array {name} in gram.c"))?;
        let body = gram[start..]
            .split_once('{')
            .and_then(|(_, rest)| rest.split_once("};"))
            .map(|(body, _)| body)
            .ok_or_else(|| format!("the array {name} in gram.c has no body"))?;
        let values = body
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        out.push_str(&format!(
            "pub(super) static {}: [{rust_type}; {}] = [{}];\n",
            name.to_uppercase(),
            values.len(),
            values.join(",")
        ));
    }
    let start = gram
        .find(" yytname[] =\n")
        .ok_or("no array yytname in gram.c")?;
    let body = gram[start..]
        .split_once('{')
        .and_then(|(_, rest)| rest.split_once("};"))
        .map(|(body, _)| body)
        .ok_or("the array yytname in gram.c has no body")?;
    // The names are C strings, some with a `,` in them, like `"','"`, and none with a `"`.
    let names = body
        .split('"')
        .skip(1)
        .step_by(2)
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>();
    out.push_str(&format!(
        "pub(super) static YYTNAME: [&str; {}] = [{}];\n",
        names.len(),
        names.join(",")
    ));
    std::fs::write(out_dir.join("grammar_tables.rs"), out)?;
    Ok(())
}
