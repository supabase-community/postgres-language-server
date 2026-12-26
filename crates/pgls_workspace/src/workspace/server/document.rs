use std::num::NonZeroU64;
use std::sync::Arc;

use pgls_diagnostics::{Diagnostic, DiagnosticExt, serde::Diagnostic as SDiagnostic};
use pgls_lexer::SyntaxKind;
use pgls_pretty_print::Terminator;
use pgls_query_ext::{
    diagnostics::SyntaxDiagnostic,
    function_body::{EmbeddedKind, OffsetMap},
    plpgsql_body::{PlpgsqlBody, UncompiledStatement},
};
use pgls_statement_splitter::{SplitResult, TextChange, plpgsql::PlpgsqlSlot};
use pgls_suppressions::Suppressions;
use pgls_text_size::{TextRange, TextSize};
use pgls_walk::{AnalysableStatement, STOP_CHECK_INTERVAL, UnparsableStatement};
use rustc_hash::FxHashSet;

use pgls_migrations::{MigrationTool, Preprocessed, PsqlSyntaxDiagnostic, Script, Unit};
use pgls_templating::Template;

use crate::diagnostics::FileTooLarge;
use crate::workspace::ProjectKey;

use super::{
    document_cache::{ContentChange, DocumentCache, DocumentCacheStats, ParseResult, StaleEntries},
    statement_identifier::StatementId,
};

/// An open document. Clones share the cache, which is keyed so that each clone only sees what
/// was cached for its own content.
#[derive(Clone)]
pub(crate) struct Document {
    content: String,
    /// Changes on every change of the content or of the migration tool, see
    /// [`Document::generation`].
    generation: u64,
    /// The generation that the last change of the content got, see
    /// [`Document::content_generation`].
    content_generation: u64,
    version: i32,
    /// The statements of `content`, kept to split the next version of it incrementally.
    split: SplitResult,
    diagnostics: Vec<SDiagnostic>,
    cache: Arc<DocumentCache>,
    suppressions: Suppressions,
    /// The project whose settings `migration_tool` is from.
    project_key: ProjectKey,
    /// The version of the settings that `migration_tool` is from, see
    /// [`Document::has_migration_tool_of`].
    settings_version: u64,
    /// The migration tool that runs the file, from its settings. See [`Document::open`].
    migration_tool: MigrationTool,
    /// The format strings of a host language that the file is, from its settings.
    template: Template,
    /// How `migration_tool` runs the content, with the placeholders of `template`, see
    /// [`Document::script`].
    migration_script: Script,
    /// Where the last change of the content starts.
    edited_at: Option<TextSize>,
    /// `files.maxSize` of the settings that `migration_tool` is from.
    max_size: NonZeroU64,
    /// Whether the content is larger than `max_size`. Then it is neither split nor parsed: the
    /// document has no statements, and its only diagnostic is [`FileTooLarge`].
    too_large: bool,
}

/// Hands out the generations of documents, see [`Document::generation`]. The open documents get
/// theirs from the one of [`super::state::WorkspaceState`].
#[derive(Debug, Default)]
#[cfg_attr(test, derive(Clone))]
pub(crate) struct Generations {
    next: u64,
}

impl Generations {
    /// A generation that no document of this counter had before.
    pub(crate) fn next(&mut self) -> u64 {
        let generation = self.next;
        self.next += 1;
        generation
    }
}

/// A document whose content was read, see [`Document::read_content`], before it is opened.
pub(crate) struct ReadDocument(Document);

impl ReadDocument {
    /// The version of the settings it was read with.
    pub(crate) fn settings_version(&self) -> u64 {
        self.0.settings_version
    }

    /// Reads the content again with other settings.
    pub(crate) fn reread(self, settings: DocumentSettings) -> ReadDocument {
        let Document {
            content, version, ..
        } = self.0;
        Document::read_content(settings, content, version)
    }

    /// The document, with a generation from `generations` and an empty cache of it.
    pub(crate) fn open(self, generations: &mut Generations) -> Document {
        let mut document = self.0;
        let generation = generations.next();
        document.generation = generation;
        document.content_generation = generation;
        document.cache = Arc::new(DocumentCache::new(generation));
        document
    }
}

/// What a document takes from the settings that apply to its file, see [`Document::open`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct DocumentSettings {
    /// The project whose settings they are.
    pub(crate) project_key: ProjectKey,
    /// The version of the settings they are from, see [`Document::has_migration_tool_of`].
    pub(crate) settings_version: u64,
    /// The migration tool that runs the file.
    pub(crate) migration_tool: MigrationTool,
    /// The format strings of a host language that the file is.
    pub(crate) template: Template,
    /// `files.maxSize`.
    pub(crate) max_size: NonZeroU64,
}

impl Document {
    /// A document without a project, and so without a migration tool: it is one migration.
    #[cfg(test)]
    pub(crate) fn new(content: String, version: i32, generations: &mut Generations) -> Document {
        Self::open(
            DocumentSettings {
                project_key: ProjectKey::default(),
                settings_version: 0,
                migration_tool: MigrationTool::Plain,
                template: Template::None,
                max_size: NonZeroU64::MAX,
            },
            content,
            version,
            generations,
        )
    }

    /// A document whose `settings` make their migration tool run the file, make it a template,
    /// and limit its size. When the settings or the project change, [`Document::set_settings`]
    /// applies them. Its generations come from `generations`.
    pub(crate) fn open(
        settings: DocumentSettings,
        content: String,
        version: i32,
        generations: &mut Generations,
    ) -> Document {
        Self::read_content(settings, content, version).open(generations)
    }

    /// Reads `content` like [`Document::open`]: runs the migration tool on it, splits it and
    /// finds its suppressions, which takes O(content). It needs no generation, so that the
    /// workspace does it without its lock, see [`ReadDocument::open`].
    pub(crate) fn read_content(
        DocumentSettings {
            project_key,
            settings_version,
            migration_tool,
            template,
            max_size,
        }: DocumentSettings,
        content: String,
        version: i32,
    ) -> ReadDocument {
        let mut document = Document {
            split: pgls_statement_splitter::split(""),
            diagnostics: Vec::new(),
            content,
            // Given by `ReadDocument::open`.
            generation: 0,
            content_generation: 0,
            version,
            cache: Arc::new(DocumentCache::new(0)),
            suppressions: Suppressions::default(),
            project_key,
            settings_version,
            migration_tool,
            template,
            migration_script: Script::default(),
            edited_at: None,
            max_size,
            too_large: false,
        };
        document.read();
        ReadDocument(document)
    }

    /// Splits the whole content, unless it is larger than `max_size`. Returns the previous
    /// migration script and statements.
    fn read(&mut self) -> (Script, SplitResult) {
        self.too_large = self.exceeds_max_size(&self.content);
        let (migration_script, split) = if self.too_large {
            let size = self.content.len();
            let limit = usize::try_from(self.max_size.get()).unwrap_or(usize::MAX);
            self.diagnostics = vec![SDiagnostic::new(FileTooLarge { size, limit })];
            self.suppressions = Suppressions::default();
            (Script::default(), pgls_statement_splitter::split(""))
        } else {
            let migration_script = self.script(&self.content);
            let split = pgls_statement_splitter::split(text(
                &self.content,
                migration_script.preprocessed.as_ref(),
            ));
            self.diagnostics = split_diagnostics(&split);
            self.suppressions =
                Suppressions::from(self.content.as_str()).with_statements(split.ranges.clone());
            (migration_script, split)
        };
        (
            std::mem::replace(&mut self.migration_script, migration_script),
            std::mem::replace(&mut self.split, split),
        )
    }

    /// How the migration tool runs `content`. A template's placeholders take the place of the
    /// tool's, like those of goose's `ENVSUB`: the host fills in the template before the tool
    /// sees it.
    fn script(&self, content: &str) -> Script {
        let mut script = self.migration_tool.read(content);
        if let Some(preprocessed) = self.template.read(content) {
            script.preprocessed = Some(preprocessed);
        }
        script
    }

    fn exceeds_max_size(&self, content: &str) -> bool {
        u64::try_from(content.len()).unwrap_or(u64::MAX) > self.max_size.get()
    }

    /// Splits the whole content again after it changed from `old_content` or the settings
    /// changed, unlike [`Document::update_content`], which splits only around the change.
    /// Returns what is no longer current in the cache, for the caller to drop.
    fn reread(&mut self, old_content: &str, generations: &mut Generations) -> StaleEntries {
        let (old_script, old_split) = self.read();
        self.generation = generations.next();
        self.edited_at = Some(TextSize::from(0));
        let stale = self.cache.content_changed(
            ContentChange {
                unchanged: TextSize::from(0),
                first_changed_statement: TextSize::from(0),
            },
            self.generation,
        );
        let old_text = text(old_content, old_script.preprocessed.as_ref());
        let removed = statements_not_in(
            old_split.ranges.iter().map(|range| &old_text[*range]),
            self.text(),
            &self.split.ranges,
        );
        self.cache.remove_statements(removed);
        stale
    }

    /// Replaces the content of the document. Returns what the change invalidated in its cache,
    /// for the caller to drop, see [`StaleEntries::drop_in_background`].
    pub(crate) fn update_content(
        &mut self,
        content: String,
        version: i32,
        generations: &mut Generations,
    ) -> StaleEntries {
        // A content larger than `max_size` has no statements to split the other version from.
        if self.too_large || self.exceeds_max_size(&content) {
            let old_content = std::mem::replace(&mut self.content, content);
            self.version = version;
            let stale = self.reread(&old_content, generations);
            self.content_generation = self.generation;
            return stale;
        }
        let migration_script = self.script(&content);
        // The text that is split is the content with the placeholders of the migration tool.
        let old_text = self.text();
        let new_text = text(&content, migration_script.preprocessed.as_ref());
        let change = TextChange::between(old_text, new_text);
        let unchanged = TextSize::try_from(change.start).unwrap_or_default();
        // Only the statements around the change are split again.
        let split = pgls_statement_splitter::split_edited(old_text, &self.split, new_text);
        let changed = changed_statements(
            &self.split.ranges,
            &split.ranges,
            unchanged,
            TextSize::try_from(change.old_end).unwrap_or_default(),
            new_text.len() as i64 - old_text.len() as i64,
        );
        // The statements before the change keep what the walks cached for them. The splitter
        // looks ahead, so a statement before the change can still end elsewhere.
        let first_changed_statement = self
            .split
            .ranges
            .get(changed.start)
            .map_or(TextSize::from(u32::MAX), |range| range.start());
        let old_content = std::mem::replace(&mut self.content, content);
        let old_script = std::mem::replace(&mut self.migration_script, migration_script);
        let old_split = std::mem::replace(&mut self.split, split);
        self.version = version;
        self.generation = generations.next();
        self.content_generation = self.generation;
        self.edited_at = Some(unchanged);

        let ranges = &self.split.ranges;
        self.suppressions =
            Suppressions::from(self.content.as_str()).with_statements(ranges.clone());
        self.diagnostics = split_diagnostics(&self.split);
        let stale = self.cache.content_changed(
            ContentChange {
                unchanged,
                first_changed_statement,
            },
            self.generation,
        );
        // The statements around the change that are no longer in the document drop what was
        // cached for them, with the statements of their function bodies. The other statements
        // have the same text as before.
        let old_text = text(&old_content, old_script.preprocessed.as_ref());
        let removed = statements_not_in(
            old_split
                .ranges
                .get(changed)
                .unwrap_or_default()
                .iter()
                .map(|range| &old_text[*range]),
            self.text(),
            &self.split.ranges,
        );
        self.cache.remove_statements(removed);
        stale
    }

    /// The client's version of the content.
    pub(crate) fn version(&self) -> i32 {
        self.version
    }

    /// Which version of the content this is. Unlike the client's version, it is unique across
    /// all documents: it changes on every change, also of the migration tool, and a document that
    /// is closed and opened again gets a new one.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Which content this is: the generation of the last change of the content, which a change of
    /// the settings keeps. `open_file` and `change_file` return it, and a read that names it only
    /// works on this content, see [`super::state::FileSnapshot::document`].
    pub(crate) fn content_generation(&self) -> u64 {
        self.content_generation
    }

    /// Where the last change of the content starts.
    pub(crate) fn edited_at(&self) -> Option<TextSize> {
        self.edited_at
    }

    /// What is cached for the document.
    pub(crate) fn cache(&self) -> &DocumentCache {
        &self.cache
    }

    /// Applies the migration tool, the template syntax and the size limit of `settings`. Returns
    /// what the change invalidated in the cache, for the caller to drop, see
    /// [`StaleEntries::drop_in_background`].
    pub(crate) fn set_settings(
        &mut self,
        DocumentSettings {
            project_key,
            settings_version,
            migration_tool,
            template,
            max_size,
        }: DocumentSettings,
        generations: &mut Generations,
    ) -> StaleEntries {
        self.project_key = project_key;
        self.settings_version = settings_version;
        self.migration_tool = migration_tool;
        self.template = template;
        let max_size_changed = max_size != self.max_size;
        self.max_size = max_size;
        if self.too_large || (max_size_changed && self.exceeds_max_size(&self.content)) {
            // Settings change rarely, so the copy is cheaper than keeping the statements' texts
            // apart from the content.
            let content = self.content.clone();
            return self.reread(&content, generations);
        }
        let migration_script = self.script(&self.content);
        let resplit = migration_script.preprocessed != self.migration_script.preprocessed;
        let old_script = std::mem::replace(&mut self.migration_script, migration_script);
        let old_split = resplit.then(|| {
            let split = pgls_statement_splitter::split(self.text());
            self.diagnostics = split_diagnostics(&split);
            self.suppressions =
                Suppressions::from(self.content.as_str()).with_statements(split.ranges.clone());
            std::mem::replace(&mut self.split, split)
        });
        // The analysis and the walks depend on the sections. They may have been cached for the
        // new settings before they reached the document, so the document gets a new generation:
        // requests that still run with the old tool are outdated and don't cache what they
        // compute. The parse results only depend on the text, and stay.
        self.generation = generations.next();
        let stale = self.cache.content_changed(
            ContentChange {
                unchanged: TextSize::from(0),
                first_changed_statement: TextSize::from(0),
            },
            self.generation,
        );
        // With other placeholders, the statements that are no longer in the text drop what was
        // cached for them.
        if let Some(old_split) = old_split {
            let old_text = text(&self.content, old_script.preprocessed.as_ref());
            let removed = statements_not_in(
                old_split.ranges.iter().map(|range| &old_text[*range]),
                self.text(),
                &self.split.ranges,
            );
            self.cache.remove_statements(removed);
        }
        stale
    }

    /// Whether the migration tool is the one of the settings of `project_key` at
    /// `settings_version`. Otherwise the settings changed since, or the file now belongs to
    /// another project, e.g. after the workspace folders changed.
    pub(crate) fn has_migration_tool_of(
        &self,
        project_key: ProjectKey,
        settings_version: u64,
    ) -> bool {
        self.project_key == project_key && self.settings_version == settings_version
    }

    pub(crate) fn project_key(&self) -> ProjectKey {
        self.project_key
    }

    pub(crate) fn settings_version(&self) -> u64 {
        self.settings_version
    }

    /// The migration tool that runs the file, from its settings.
    pub(crate) fn migration_tool(&self) -> MigrationTool {
        self.migration_tool
    }

    /// The format strings of a host language that the file is, from its settings.
    pub(crate) fn template(&self) -> Template {
        self.template
    }

    /// `files.maxSize` of the settings of the file.
    pub(crate) fn max_size(&self) -> NonZeroU64 {
        self.max_size
    }

    /// How the migration tool runs the document.
    pub(crate) fn migration_script(&self) -> &Script {
        &self.migration_script
    }

    /// The migration sections of the document, like the up and down migrations of dbmate and
    /// goose. A tool without section markers has none.
    pub(crate) fn migration_sections(&self) -> &[Unit] {
        &self.migration_script.units
    }

    /// What the caches of the document hold, for tests of their memory. It doesn't fill them.
    pub(crate) fn cache_stats(&self) -> DocumentCacheStats {
        let statements: FxHashSet<StatementId> = self
            .split
            .ranges
            .iter()
            .map(|range| StatementId::new(&self.text()[*range]))
            .collect();
        self.cache.stats(&statements)
    }

    pub(crate) fn suppressions(&self) -> &Suppressions {
        &self.suppressions
    }

    /// The ranges of the top-level statements, in file order.
    pub(crate) fn statement_ranges(&self) -> &[TextRange] {
        &self.split.ranges
    }

    pub(crate) fn get_document_content(&self) -> &str {
        &self.content
    }

    /// The psql syntax in the document that its migration tool can't run, see
    /// [`MigrationTool::psql_diagnostics`]. None in a document too large to analyse.
    pub(crate) fn psql_diagnostics(&self) -> Vec<PsqlSyntaxDiagnostic> {
        if self.too_large {
            return Vec::new();
        }
        self.migration_tool.psql_diagnostics(self.text())
    }

    /// The text that is split and parsed: the content, with the placeholders of the migration
    /// tool if it replaces parts of it. It has the length of the content.
    pub(crate) fn text(&self) -> &str {
        text(&self.content, self.migration_script.preprocessed.as_ref())
    }

    /// Whether `range` overlaps a part of the content that the host replaces, like a goose
    /// `ENVSUB` expansion or a template directive. Edits there would write the placeholder into
    /// the file.
    pub(crate) fn touches_placeholder(&self, range: TextRange) -> bool {
        self.migration_script
            .preprocessed
            .as_ref()
            .is_some_and(|preprocessed| preprocessed.touches_placeholder(range))
    }

    /// What the host replaces in the content, if anything, see [`Document::text`].
    pub(crate) fn preprocessed(&self) -> Option<&Preprocessed> {
        self.migration_script.preprocessed.as_ref()
    }

    /// The first template placeholder in `range` that can't be read where it is, see
    /// [`pgls_templating::Ambiguity`].
    pub(crate) fn ambiguity_in(&self, range: TextRange) -> Option<&pgls_templating::Ambiguity> {
        let ambiguous = &self.migration_script.preprocessed.as_ref()?.ambiguous;
        let first =
            ambiguous.partition_point(|ambiguity| ambiguity.placeholder.start() < range.start());
        ambiguous
            .get(first)
            .filter(|ambiguity| ambiguity.placeholder.end() <= range.end())
    }

    /// What the formatter writes after the statement in `range`, or `None` if it must keep the
    /// statement as written.
    ///
    /// A psql meta-command such as `\gexec` or `\gset` ends a statement instead of a `;`. psql
    /// sends the query buffer at a `;` and again at a `\g` command, so a `;` added before one runs
    /// the statement twice.
    ///
    /// `None` for a statement without a `;` that the splitter ended at the next one, its recovery
    /// from a missing `;`: Postgres reads the next statement as part of it, e.g. a `SET` after a
    /// `CREATE FUNCTION` as an option of the function, so a `;` would change what runs. The
    /// statement is kept as written, since its printed text could read differently in front of
    /// the next one.
    ///
    /// Cost: lexes the text between the statement and the next one.
    pub(crate) fn terminator(&self, range: TextRange) -> Option<Terminator> {
        let content = self.content.as_str();
        if content[range].trim_end().ends_with(';') {
            return Some(Terminator::Semicolon);
        }
        let next = self.split.ranges.get(
            self.split
                .ranges
                .partition_point(|other| other.start() < range.end()),
        );
        let gap_end = next.map_or(content.len(), |other| usize::from(other.start()));
        let Some(gap) = content.get(usize::from(range.end())..gap_end) else {
            return Some(Terminator::Semicolon);
        };
        let ends_at_meta_command = pgls_lexer::Lexer::without_copy_data(gap)
            .lex()
            .tokens()
            .find(|kind| !kind.is_trivia())
            .is_some_and(|kind| kind == SyntaxKind::META_COMMAND);
        if ends_at_meta_command {
            Some(Terminator::Omitted)
        } else if next.is_some() {
            None
        } else {
            Some(Terminator::Semicolon)
        }
    }

    /// Whether `range` overlaps a value that the migration tool replaces, but that the text
    /// holds as written, like a goose `ENVSUB` expansion in a string literal.
    fn touches_unknown_value(&self, range: TextRange) -> bool {
        self.migration_script
            .preprocessed
            .as_ref()
            .is_some_and(|preprocessed| preprocessed.touches_unknown_value(range))
    }

    pub(crate) fn document_diagnostics(&self) -> &Vec<SDiagnostic> {
        &self.diagnostics
    }

    /// Every statement of the document, in file order: each top-level statement, followed by
    /// the statements embedded in it, like the statements of a SQL function body.
    ///
    /// Cost: finding the embedded statements parses each top-level statement on a cold cache.
    pub(crate) fn statements(&self) -> impl Iterator<Item = DocumentStatement> + '_ {
        self.statements_in(&self.split.ranges)
    }

    /// The statements that contain `position`, outermost first: the top-level statement, and the
    /// body of a SQL function if `position` is in it. Only the top-level statement at `position`
    /// is looked at.
    pub(crate) fn statements_at(
        &self,
        position: TextSize,
    ) -> impl Iterator<Item = DocumentStatement> + '_ {
        // The ranges are ordered and don't overlap, so only the first one that ends after
        // `position` can contain it.
        let first = self
            .split
            .ranges
            .partition_point(|range| range.end() <= position);
        self.statements_in(self.split.ranges.get(first..=first).unwrap_or_default())
            .filter(move |stmt| stmt.range.contains(position))
    }

    /// The statements that a completion at `position` can be in, see
    /// [`DocumentStatement::completes_at`]. Only the top-level statements near `position` are
    /// looked at.
    pub(crate) fn statements_near(
        &self,
        position: TextSize,
    ) -> impl Iterator<Item = DocumentStatement> + '_ {
        // A completion can be up to two characters after the end of a statement. The bodies of
        // SQL functions are inside their top-level statement.
        let ranges = &self.split.ranges;
        let first = ranges.partition_point(|range| range.end() + TextSize::from(2) <= position);
        let near = ranges.get(first..).unwrap_or_default();
        let near = near
            .get(..near.partition_point(|range| range.start() <= position))
            .unwrap_or_default();
        self.statements_in(near)
            .filter(move |stmt| stmt.completes_at(position))
    }

    /// The statement that a completion at `position` in `stmt` completes, with its tree: `stmt`,
    /// unless `position` is in the body of the PL/pgSQL function that the top-level statement
    /// `stmt` creates, or of the `DO` block it is.
    ///
    /// At the start of a statement of the body and at the type of a declaration, the statement
    /// is the word at `position`, with where it is, see [`PlpgsqlBody::slot_at`]. Elsewhere, if
    /// the body compiles, its statements and expressions are embedded statements, and the rest
    /// of it is PL/pgSQL, where nothing is completed: keywords, labels and names. If it doesn't,
    /// like while a statement is typed, the statement or expression at `position` is read from
    /// the text of the body, with the variables declared before it, see
    /// [`PlpgsqlBody::uncompiled_at`]. Only completions see these statements, and their trees
    /// aren't cached: their text changes with every keystroke, and nothing removes them from the
    /// cache.
    ///
    /// Cost: the cached body of `stmt`, and a lookup of the word at `position` in its split. At
    /// a word or in a body that doesn't compile, a tree-sitter parse of the statement at
    /// `position`.
    pub(crate) fn completion_statement(
        &self,
        stmt: DocumentStatement,
        position: TextSize,
    ) -> Option<(
        DocumentStatement,
        Arc<tree_sitter::Tree>,
        Option<PlpgsqlSlot>,
    )> {
        let body = if stmt.is_embedded() {
            None
        } else {
            self.cache
                .plpgsql(&stmt.id, self.generation)
                .filter(|body| (body.range() + stmt.range.start()).contains_inclusive(position))
                .map(|body| (self.parse(&stmt), body))
        };
        let Some((parsed, body)) = body else {
            let tree = self.tree(&stmt);
            return Some((stmt, tree, None));
        };
        if let Some((word, slot)) = body.slot_at(position - stmt.range.start()) {
            let word = DocumentStatement {
                id: stmt.id.create_child(&word.sql),
                range: word.range + stmt.range.start(),
                offsets: word.offsets,
                kind: Some(word.kind),
                function: None,
            };
            let tree = self.cache.uncached_tree(&word.id);
            return Some((word, tree, Some(slot)));
        }
        if body.function().is_some() {
            return None;
        }
        let ast = parsed.as_ref().as_ref().ok()?;
        let UncompiledStatement {
            statement,
            blocks,
            labels,
        } = body.uncompiled_at(position - stmt.range.start())?;
        let function =
            pgls_resolve::FunctionContext::uncompiled_plpgsql(ast, &body, blocks, labels);
        let uncompiled = DocumentStatement {
            id: stmt.id.create_child(&statement.sql),
            range: statement.range + stmt.range.start(),
            offsets: statement.offsets,
            kind: Some(statement.kind),
            function: function.map(Arc::new),
        };
        let tree = self.cache.uncached_tree(&uncompiled.id);
        Some((uncompiled, tree, None))
    }

    /// The part of the top-level statement `stmt` that is the statement at `position` if the
    /// quoted identifier there is closed, with its tree. While its quote is open, the rest of the
    /// file is a part of `stmt`, and its tree takes long, see
    /// [`pgls_completions::end_with_open_quote`]. `None` if no quote is open, nothing is after
    /// the statement, or `position` is in the body of a PL/pgSQL function.
    pub(crate) fn completion_statement_with_closed_quote(
        &self,
        stmt: &DocumentStatement,
        position: TextSize,
    ) -> Option<(DocumentStatement, Arc<tree_sitter::Tree>)> {
        let in_body = || {
            self.cache
                .plpgsql(&stmt.id, self.generation)
                .is_some_and(|body| {
                    (body.range() + stmt.range.start()).contains_inclusive(position)
                })
        };
        if stmt.is_embedded() {
            return None;
        }
        let sql = stmt.id.content();
        let end = pgls_completions::end_with_open_quote(sql, stmt.statement_offset(position))?;
        let closed = sql.get(..end.into()).filter(|closed| *closed != sql)?;
        if in_body() {
            return None;
        }
        let closed = DocumentStatement::top_level(
            StatementId::new(closed),
            TextRange::at(stmt.range.start(), end),
        );
        let tree = self.cache.uncached_tree(&closed.id);
        Some((closed, tree))
    }

    /// The first statement with the id `id`. Only the top-level statement that it is or that it
    /// is embedded in is parsed.
    ///
    /// Cost: a comparison of the text of each top-level statement of the same length as the
    /// id's top-level statement.
    #[cfg(feature = "db")]
    pub(crate) fn statement(&self, id: &StatementId) -> Option<DocumentStatement> {
        let root = id.parent_content().unwrap_or(id.content());
        let text = self.text();
        let range = *self
            .split
            .ranges
            .iter()
            .find(|range| usize::from(range.len()) == root.len() && &text[**range] == root)?;
        self.statements_in(std::slice::from_ref(&range))
            .find(|stmt| stmt.id == *id)
    }

    /// The statements of the top-level statements at `ranges`, see [`Self::statements`].
    fn statements_in<'a>(
        &'a self,
        ranges: &'a [TextRange],
    ) -> impl Iterator<Item = DocumentStatement> + 'a {
        ranges.iter().flat_map(|range| {
            let root_id = StatementId::new(&self.text()[*range]);
            let embedded: Vec<_> = self
                .cache
                .embedded(&root_id, self.generation)
                .iter()
                .map(|(embedded, function)| DocumentStatement {
                    id: root_id.create_child(&embedded.sql),
                    range: embedded.range + range.start(),
                    offsets: embedded.offsets.clone(),
                    kind: Some(embedded.kind),
                    function: function.clone(),
                })
                .collect();
            std::iter::once(DocumentStatement::top_level(root_id, *range)).chain(embedded)
        })
    }

    /// The text of `stmt`. For an embedded statement, it can differ from the source text, like
    /// a function body with escaped quotes, see [`DocumentStatement::offsets`].
    pub(crate) fn sql<'a>(&'a self, stmt: &'a DocumentStatement) -> &'a str {
        stmt.id.content()
    }

    /// The tree of `stmt`, or why it doesn't parse.
    pub(crate) fn parse(&self, stmt: &DocumentStatement) -> Arc<ParseResult> {
        self.cache.parse(&stmt.id, self.generation)
    }

    /// The tree-sitter tree of `stmt`.
    pub(crate) fn tree(&self, stmt: &DocumentStatement) -> Arc<tree_sitter::Tree> {
        self.cache.tree(&stmt.id, self.generation)
    }

    /// The body of the PL/pgSQL function that `stmt` creates, or of the PL/pgSQL `DO` block it
    /// is, split and compiled, see [`PlpgsqlBody::of`]: the one the walk and the analyser read,
    /// cached per text of the statement. `None` for other statements and where the body isn't
    /// found.
    ///
    /// Cost: a lookup for a body that was read; else a scan of the statement, a split of the
    /// body and one compilation (two for a type that libpg_query doesn't know).
    pub(crate) fn plpgsql_body(&self, stmt: &DocumentStatement) -> Option<Arc<PlpgsqlBody>> {
        self.cache.plpgsql(&stmt.id, self.generation)
    }

    /// Where the datums of the PL/pgSQL function that the top-level statement `stmt` creates,
    /// or of the `DO` block it is, are declared in the document, by `dno`: the parameters by
    /// their name in the signature, the variables that the body declares by their name in the
    /// body. `None` for one that isn't found, like `found`. `None` if `stmt` is neither or its
    /// body doesn't compile.
    ///
    /// Cost: O(statement), to locate the declarations of the body, see [`PlpgsqlBody::locate`].
    /// The body is cached.
    pub(crate) fn plpgsql_declarations(
        &self,
        stmt: &DocumentStatement,
    ) -> Option<Vec<Option<TextRange>>> {
        let body = self.cache.plpgsql(&stmt.id, self.generation)?;
        let function = body.function()?;
        // The parameters are the first datums. A `DO` block has none.
        let parameters = body.parameter_names();
        let locations = body.locate(function);
        let declarations = locations
            .variables
            .iter()
            .enumerate()
            .map(|(dno, variable)| {
                let name = match parameters.get(dno) {
                    Some(parameter) => *parameter,
                    None => variable.name,
                };
                name.map(|name| stmt.document_range(name))
            })
            .collect();
        Some(declarations)
    }

    /// What the walks take of every statement of the document, see [`Self::walk_input`]: built
    /// once per generation of the content, and shared by the analysis and the walks of the
    /// editor features, see [`DocumentCache::walk_input`]. `None` if `should_stop` said to stop
    /// before it was built.
    ///
    /// Cost: what is cached is shared. Otherwise O(statements) parse-cache lookups and a scan of
    /// each statement's text for its parameters, about 20 ms at 20k top-level statements (40k
    /// lines, release build).
    pub(crate) fn document_walk_input(
        &self,
        should_stop: &dyn Fn() -> bool,
    ) -> Option<Arc<DocumentWalkInput>> {
        self.cache.walk_input(self.generation, || {
            let mut stmts = Vec::new();
            let mut syntax_errors = Vec::new();
            let mut unparsable = Vec::new();
            for (i, stmt) in self.statements().enumerate() {
                if (i + 1).is_multiple_of(STOP_CHECK_INTERVAL) && should_stop() {
                    return None;
                }
                let StatementWalkInput {
                    analysable,
                    syntax_error,
                    unparsable: skipped,
                } = self.walk_input(stmt);
                stmts.extend(analysable);
                syntax_errors.extend(syntax_error);
                unparsable.extend(skipped);
            }
            Some(DocumentWalkInput {
                stmts: stmts.into(),
                syntax_errors,
                unparsable,
            })
        })
    }

    /// What the walk takes of `stmt`: the statement if it parses, its syntax error, and the
    /// statement again if it is a top-level statement that doesn't parse. A statement of a
    /// PL/pgSQL body has no syntax error of its own, since the body compiled: one that doesn't
    /// parse, or whose function can't be read, is left out. Constant dynamic SQL, which
    /// Postgres only parses when it runs, has its own.
    pub(crate) fn walk_input(&self, stmt: DocumentStatement) -> StatementWalkInput {
        let plpgsql = stmt.is_plpgsql();
        let dynamic = stmt.kind == Some(EmbeddedKind::PlpgsqlDynamicStatement);
        let DocumentStatement {
            id,
            range,
            offsets,
            function,
            kind,
            ..
        } = stmt;
        if plpgsql && function.is_none() {
            return StatementWalkInput {
                analysable: None,
                syntax_error: None,
                unparsable: None,
            };
        }
        let maybe_node = self.cache.parse(&id, self.generation);

        let mut plpgsql_body = None;
        let (ast_option, syntax_error) = match &*maybe_node {
            Ok(node) => {
                plpgsql_body = self.cache.plpgsql(&id, self.generation);
                if let Some(diag) = plpgsql_body.as_deref().and_then(PlpgsqlBody::syntax_error) {
                    // offset the pgpsql diagnostic from the parent statement start
                    let span = diag.location().span.map(|sp| sp + range.start());
                    (Some(node.clone()), Some(diag.span(span.unwrap_or(range))))
                } else {
                    (Some(node.clone()), None)
                }
            }
            Err(_) if plpgsql && !dynamic => (None, None),
            Err(diag) => (None, Some(diag.clone().span(range))),
        };
        // A template placeholder that can't be read where it is makes the statement a syntax
        // error that says why, also where the text with its placeholder happens to parse.
        let (ast_option, syntax_error) = match self.ambiguity_in(range) {
            Some(ambiguity) => (
                None,
                Some(SyntaxDiagnostic::new(
                    ambiguity.message(&self.content),
                    Some(ambiguity.placeholder),
                )),
            ),
            None => (ast_option, syntax_error),
        };
        let unparsable =
            (ast_option.is_none() && id.parent().is_none()).then(|| UnparsableStatement {
                range,
                sql: id.content().to_owned(),
            });

        StatementWalkInput {
            analysable: ast_option.map(|root| {
                let parameters = self.cache.parameters(&id, self.generation);
                AnalysableStatement {
                    offsets,
                    kind,
                    ..AnalysableStatement::new(root, range).with_sql(id.content())
                }
                .with_function(function.as_deref().cloned())
                .with_plpgsql(plpgsql_body)
                .with_identifier_parameters(parameters.identifier_parameters)
                // Two arguments of a template that got the same placeholder are one parameter.
                .with_unknown_values(
                    parameters.unknown_values
                        || self.touches_unknown_value(range)
                        || self
                            .preprocessed()
                            .is_some_and(|preprocessed| preprocessed.shares_names_in(range)),
                )
            }),
            syntax_error,
            unparsable,
        }
    }
}

/// What the walks take of all statements of a document, in file order, see
/// [`Document::document_walk_input`].
pub(crate) struct DocumentWalkInput {
    /// The statements that parse, in the order of [`Document::statements`].
    pub stmts: Arc<[AnalysableStatement]>,
    /// Why statements don't parse, see [`StatementWalkInput::syntax_error`].
    pub syntax_errors: Vec<SyntaxDiagnostic>,
    /// The top-level statements that don't parse.
    pub unparsable: Vec<UnparsableStatement>,
}

/// What the walk takes of a statement, see [`Document::walk_input`].
pub(crate) struct StatementWalkInput {
    /// The statement, if it parses.
    pub analysable: Option<AnalysableStatement>,
    /// Why the statement doesn't parse, or why the PL/pgSQL body of the function it creates
    /// doesn't.
    pub syntax_error: Option<SyntaxDiagnostic>,
    /// The statement again if it is a top-level statement that doesn't parse.
    pub unparsable: Option<UnparsableStatement>,
}

/// A statement of a document: a top-level statement, or a statement embedded in one, like a
/// statement of a SQL function body. Its text, tree and parse result are read from the
/// [`Document`].
#[derive(Debug, Clone)]
pub(crate) struct DocumentStatement {
    id: StatementId,
    /// Where the statement is in the document.
    range: TextRange,
    /// Maps offsets in the statement text, `id.content()`, to offsets in the document, relative
    /// to the start of `range`. They only differ for embedded statements whose text isn't the
    /// source text, like a function body with escaped quotes.
    offsets: OffsetMap,
    /// What an embedded statement is, `None` for a top-level statement.
    kind: Option<EmbeddedKind>,
    /// The function whose body the statement is in, see
    /// [`Embedded`](super::document_cache::Embedded).
    function: Option<Arc<pgls_resolve::FunctionContext>>,
}

impl DocumentStatement {
    fn top_level(id: StatementId, range: TextRange) -> Self {
        Self {
            id,
            range,
            offsets: OffsetMap::default(),
            kind: None,
            function: None,
        }
    }

    /// Whether the statement is a statement or an expression of a PL/pgSQL body. The formatter
    /// and executing a statement skip them: their SQL refers to the function's variables.
    pub(crate) fn is_plpgsql(&self) -> bool {
        self.kind.is_some_and(EmbeddedKind::is_plpgsql)
    }

    /// The function whose body the statement is in: its parameters, and in a PL/pgSQL body the
    /// names in scope at the statement.
    pub(crate) fn function(&self) -> Option<&pgls_resolve::FunctionContext> {
        self.function.as_deref()
    }

    /// Whether the statement is an expression of a PL/pgSQL body with nothing typed after its
    /// head yet, like `x := ;` or `perform ;`, which PL/pgSQL compiles. It ends right after its
    /// head, and its text is only the `SELECT` that stands for it, see
    /// [`EmbeddedStatement::into_select`](pgls_query_ext::function_body::EmbeddedStatement::into_select).
    fn is_plpgsql_head(&self) -> bool {
        self.is_plpgsql() && self.id.content().trim_end().eq_ignore_ascii_case("select")
    }

    /// The id of the statement, which clients pass back to execute it.
    pub(crate) fn id(&self) -> &StatementId {
        &self.id
    }

    /// Where the statement is in the document.
    pub(crate) fn range(&self) -> TextRange {
        self.range
    }

    /// Maps offsets in the statement text to offsets in the document, relative to the start of
    /// [`Self::range`]. They only differ for embedded statements whose text isn't the source
    /// text, like a function body with escaped quotes.
    pub(crate) fn offsets(&self) -> &OffsetMap {
        &self.offsets
    }

    /// Whether the statement is embedded in a top-level statement, like a statement of a SQL
    /// function body.
    pub(crate) fn is_embedded(&self) -> bool {
        self.id.is_child()
    }

    /// Whether the statement is embedded in the top-level statement `other`.
    pub(crate) fn is_embedded_in(&self, other: &DocumentStatement) -> bool {
        self.id.is_child_of(&other.id)
    }

    /// The range in the document of `range` in the statement text. Like [`Self::statement_offset`],
    /// it can end after the statement text.
    pub(crate) fn document_range(&self, range: TextRange) -> TextRange {
        self.offsets.range_to_source(range) + self.range.start()
    }

    /// The offset in the statement text of `offset` in the document, which is in the
    /// statement's range, or up to two bytes after the end of an unterminated statement, where
    /// [`Self::completes_at`] finds the cursor of a completion.
    pub(crate) fn statement_offset(&self, offset: TextSize) -> TextSize {
        debug_assert!(self.range.start() <= offset);
        self.offsets
            .to_statement(offset.checked_sub(self.range.start()).unwrap_or_default())
    }

    /// Whether a completion at `position` can be in the statement. We allow an offset of two
    /// for the statement:
    ///
    /// ```sql
    /// select * from | <-- we want to suggest items for the next token.
    /// ```
    ///
    /// However, if the statement is terminated by a semicolon, we don't apply any offset:
    ///
    /// ```sql
    /// select * from users; | <-- no autocompletions here.
    /// ```
    ///
    /// A statement or expression of a PL/pgSQL body ends before the `;` or keyword that follows
    /// it, so it only completes up to its end, unless nothing is typed after its head yet, see
    /// [`Self::is_plpgsql_head`]: like an unterminated statement, it then completes the token
    /// written after it.
    fn completes_at(&self, position: TextSize) -> bool {
        let range = self.range;
        if self.is_plpgsql() && !self.is_plpgsql_head() {
            return range.contains_inclusive(position);
        }
        let measuring_range = if self.id.content().ends_with(';') {
            range
        } else {
            range.checked_expand_end(2.into()).unwrap_or(range)
        };
        measuring_range.contains(position)
    }
}

/// See [`Document::text`].
fn text<'a>(content: &'a str, preprocessed: Option<&'a Preprocessed>) -> &'a str {
    preprocessed.map_or(content, |preprocessed| &preprocessed.text)
}

/// The indexes of the statements of the split `old` that an edit changed, given the split `new`
/// of the text after it. The text before `unchanged`, and from `unchanged_from` on in the old
/// text, is the same, and `shift` is the change in length. A statement is unchanged if it is in
/// the same text, and the same range there, as before. Only the statements around the change
/// are compared.
fn changed_statements(
    old: &[TextRange],
    new: &[TextRange],
    unchanged: TextSize,
    unchanged_from: TextSize,
    shift: i64,
) -> std::ops::Range<usize> {
    let before = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new && old.end() <= unchanged)
        .count();
    let shifted = |range: &TextRange| {
        let start = u32::try_from(i64::from(u32::from(range.start())) + shift).ok()?;
        Some(TextRange::at(start.into(), range.len()))
    };
    let after = old
        .get(before..)
        .unwrap_or_default()
        .iter()
        .rev()
        .zip(new.get(before..).unwrap_or_default().iter().rev())
        .take_while(|(old, new)| old.start() >= unchanged_from && shifted(old) == Some(**new))
        .count();
    before..old.len() - after
}

/// The texts of `statements` that aren't the text of one of the statements at `ranges` of
/// `content`. Only the statements of the same length as one of `statements` are compared.
fn statements_not_in<'a>(
    statements: impl Iterator<Item = &'a str>,
    content: &str,
    ranges: &[TextRange],
) -> Vec<&'a str> {
    let mut missing: FxHashSet<&str> = statements.collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let lengths: FxHashSet<usize> = missing.iter().map(|text| text.len()).collect();
    for range in ranges {
        if lengths.contains(&usize::from(range.len())) {
            missing.remove(&content[*range]);
            if missing.is_empty() {
                break;
            }
        }
    }
    missing.into_iter().collect()
}

/// The errors of the statement splitter as diagnostics.
fn split_diagnostics(split: &SplitResult) -> Vec<SDiagnostic> {
    split
        .errors
        .iter()
        .map(|err| SDiagnostic::new(err.clone().with_file_span(err.location().span)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgls_line_index::{LineIndex, PositionEncoding, WideEncoding, WideLineCol};
    use pgls_test_utils::scaling::{CpuTime, LinearTime};
    use proptest::prelude::*;

    impl Document {
        /// The kind, source text and parsed text of each embedded statement.
        fn embedded(&self) -> Vec<(EmbeddedKind, &str, String)> {
            self.statements()
                .filter_map(|stmt| {
                    Some((
                        stmt.kind?,
                        &self.text()[stmt.range()],
                        stmt.id().content().to_owned(),
                    ))
                })
                .collect()
        }

        /// The walk input of every statement.
        fn walk_inputs(&self) -> Vec<StatementWalkInput> {
            self.statements()
                .map(|stmt| self.walk_input(stmt))
                .collect()
        }

        /// Fails unless the document is the document opened on its content with its settings:
        /// the same text, statements, diagnostics, suppressions and migration script, the same
        /// embedded statements and parse results from the cache, and every range inside the text.
        fn equals_a_fresh_document(&self) -> Result<(), TestCaseError> {
            let fresh = Document::open(
                DocumentSettings {
                    project_key: self.project_key,
                    settings_version: self.settings_version,
                    migration_tool: self.migration_tool,
                    template: self.template,
                    max_size: self.max_size,
                },
                self.content.clone(),
                self.version,
                &mut Generations::default(),
            );
            let text = self.text();
            prop_assert_eq!(text, fresh.text());
            prop_assert_eq!(self.too_large, fresh.too_large);
            prop_assert_eq!(&self.split, &fresh.split);
            prop_assert_eq!(
                format!("{:?}", self.diagnostics),
                format!("{:?}", fresh.diagnostics)
            );
            prop_assert_eq!(
                format!("{:?}", self.suppressions),
                format!("{:?}", fresh.suppressions)
            );
            prop_assert_eq!(
                format!("{:?}", self.migration_script),
                format!("{:?}", fresh.migration_script)
            );
            for diagnostic in &self.diagnostics {
                let span = diagnostic.location().span;
                prop_assert!(
                    span.is_none_or(|span| text
                        .get(std::ops::Range::<usize>::from(span))
                        .is_some()),
                    "{span:?} is not inside the text"
                );
            }

            let statements: Vec<_> = self.statements().collect();
            let fresh_statements: Vec<_> = fresh.statements().collect();
            prop_assert_eq!(format!("{statements:?}"), format!("{fresh_statements:?}"));
            for stmt in &statements {
                prop_assert!(
                    text.get(std::ops::Range::<usize>::from(stmt.range()))
                        .is_some(),
                    "{:?} is not inside the text",
                    stmt.range()
                );
                prop_assert_eq!(
                    format!("{:?}", self.parse(stmt)),
                    format!("{:?}", fresh.parse(stmt))
                );
            }
            Ok(())
        }
    }

    /// A change of the content as a client sends it: the text that replaces the content between
    /// two UTF-16 positions, which can be past the end of their line or of the content, or inside
    /// a character.
    #[derive(Debug, Clone)]
    struct ClientChange {
        start: WideLineCol,
        end: WideLineCol,
        text: String,
    }

    impl ClientChange {
        /// The statements that the texts are mostly made of, so that a change has statements on
        /// both sides that it doesn't touch. They have all three line breaks and characters of 2
        /// and 4 bytes in UTF-8 in and between them.
        const STATEMENTS: &[&str] = &[
            "select 1;\n",
            "select x from t where y = 'é😀';\r\n",
            "select é, 😀 from t\rwhere x = 1;\r",
            "create function f() returns int language sql as $$ select 1; select 2 $$;\n",
            "create function g() returns int language sql begin atomic select 1; end;\n",
            "create function h() returns int language sql as 'select 1; select ''é''';\n",
            "copy t from stdin;\n1\n\\.\n",
            "insert into t values (${A}, ${B:-x});\n",
            "select * from %s.{t} where id = %d and x = '%%{{' and y = 7 %% 2;\n",
            "update t set x = 1\n\nselect 2;\n",
        ];

        /// The pieces that a change can open or close a statement, a string, a comment or a
        /// function body with, line breaks, the markers of the migration tools and of
        /// suppressions, and the directives of the templates.
        const PIECES: &[&str] = &[
            "select",
            " ",
            "x",
            "é",
            "😀",
            "\n",
            "\r\n",
            "\r",
            ";",
            "'",
            "\"",
            "$$",
            "$f$",
            "(",
            ")",
            "--",
            "/*",
            "*/",
            "\\",
            "-- pgls-ignore lint\n",
            "-- +goose Up\n",
            "-- +goose Down\n",
            "-- +goose ENVSUB ON\n",
            "-- +goose ENVSUB OFF\n",
            "-- +goose StatementBegin\n",
            "-- +goose StatementEnd\n",
            "-- migrate:up\n",
            "-- migrate:down\n",
            "%",
            "%d",
            "{",
            "}",
            "{x}",
        ];

        /// Up to `parts_max` of [`Self::STATEMENTS`] and [`Self::PIECES`], `statement_weight`
        /// statements to one piece.
        fn text(parts_max: usize, statement_weight: u32) -> impl Strategy<Value = String> {
            proptest::collection::vec(
                prop_oneof![
                    statement_weight => proptest::sample::select(Self::STATEMENTS),
                    1 => proptest::sample::select(Self::PIECES),
                ],
                0..=parts_max,
            )
            .prop_map(|parts| parts.concat())
        }

        fn arbitrary() -> impl Strategy<Value = Self> {
            // Mostly typing: a change of a few characters within one line.
            let lines = prop_oneof![4 => Just(0), 1 => 1..3u32];
            (0..48u32, 0..48u32, lines, 0..16u32, Self::text(2, 1)).prop_map(
                |(line, col, lines, width, text)| ClientChange {
                    start: WideLineCol { line, col },
                    end: WideLineCol {
                        line: line + lines,
                        col: if lines == 0 { col + width } else { width },
                    },
                    text,
                },
            )
        }

        /// Applies the change to `content`, with the positions mapped to offsets like the server
        /// maps them: a position past the end of its line is the end of the line, and one inside
        /// a character is the start of the character.
        fn apply(&self, content: &mut String) {
            let index = LineIndex::new(content);
            let offset = |position| {
                usize::from(index.offset_at(position, PositionEncoding::Wide(WideEncoding::Utf16)))
            };
            let (start, end) = (offset(self.start), offset(self.end));
            content.replace_range(start.min(end)..start.max(end), &self.text);
        }
    }

    /// What happens to an open document: a notification of changes, which the server applies in
    /// order and passes on as one new version, or new settings.
    #[derive(Debug, Clone)]
    enum DocumentEvent {
        Changes(Vec<ClientChange>),
        Settings(MigrationTool, Template, NonZeroU64),
    }

    impl DocumentEvent {
        fn arbitrary() -> impl Strategy<Value = Self> {
            prop_oneof![
                9 => proptest::collection::vec(ClientChange::arbitrary(), 1..3)
                    .prop_map(DocumentEvent::Changes),
                1 => Self::settings().prop_map(|(tool, template, max_size)| {
                    DocumentEvent::Settings(tool, template, max_size)
                }),
            ]
        }

        /// A migration tool, a template syntax, and a size limit that the content is often above.
        fn settings() -> impl Strategy<Value = (MigrationTool, Template, NonZeroU64)> {
            (
                proptest::sample::select(vec![
                    MigrationTool::Plain,
                    MigrationTool::Supabase,
                    MigrationTool::Dbmate,
                    MigrationTool::Goose,
                ]),
                proptest::sample::select(vec![
                    Template::None,
                    Template::GoPrintf,
                    Template::RustFmt,
                ]),
                prop_oneof![
                    3 => Just(NonZeroU64::MAX),
                    1 => (0..256u64).prop_map(|size| NonZeroU64::MIN.saturating_add(size)),
                ],
            )
        }
    }

    proptest! {
        /// rust-analyzer's `reparse` fuzzing for documents: after random changes, like a client
        /// sends them, every version of the document equals the document opened on its content,
        /// although it only splits the text around a change and keeps its cache.
        #[test]
        fn edited_documents_equal_the_documents_opened_on_their_content(
            (tool, template, max_size) in DocumentEvent::settings(),
            content in ClientChange::text(40, 4),
            events in proptest::collection::vec(DocumentEvent::arbitrary(), 1..12),
        ) {
            let mut content = content;
            let mut generations = Generations::default();
            let mut d = Document::open(
                DocumentSettings {
                    project_key: ProjectKey::default(),
                    settings_version: 0,
                    migration_tool: tool,
                    template,
                    max_size,
                },
                content.clone(),
                0,
                &mut generations,
            );
            d.equals_a_fresh_document()?;
            for (version, event) in (1..).zip(events) {
                match event {
                    DocumentEvent::Changes(changes) => {
                        for change in &changes {
                            change.apply(&mut content);
                        }
                        d.update_content(content.clone(), version, &mut generations)
                            .drop_in_background();
                    }
                    DocumentEvent::Settings(tool, template, max_size) => {
                        d.set_settings(
                            DocumentSettings {
                                project_key: ProjectKey::default(),
                                settings_version: version.unsigned_abs().into(),
                                migration_tool: tool,
                                template,
                                max_size,
                            },
                            &mut generations,
                        )
                        .drop_in_background();
                    }
                }
                prop_assert_eq!(d.get_document_content(), content.as_str());
                d.equals_a_fresh_document()?;
            }
        }
    }

    #[test]
    fn sql_function_body() {
        let input = "CREATE FUNCTION add(test0 integer, test1 integer) RETURNS integer
    AS 'select $1 + $2;'
    LANGUAGE SQL
    IMMUTABLE
    RETURNS NULL ON NULL INPUT;";

        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let stmts = d.statements().collect::<Vec<_>>();

        assert_eq!(stmts.len(), 2);
        assert_eq!(d.sql(&stmts[1]), "select $1 + $2;");
    }

    #[test]
    fn sql_function_body_sees_the_parameters() {
        let input =
            "CREATE FUNCTION add(a int, b int) RETURNS int AS 'SELECT a + $2;' LANGUAGE sql;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.walk_inputs();

        assert_eq!(results.len(), 2);
        assert!(results[0].analysable.as_ref().unwrap().function.is_none());
        let body = results[1].analysable.as_ref().unwrap();
        assert_eq!(body.sql.as_deref(), Some("SELECT a + $2;"));
        let function = body.function.as_ref().unwrap();
        assert_eq!(function.function_name, "add");
        assert_eq!(
            function
                .params
                .iter()
                .map(|param| param.name.as_deref())
                .collect::<Vec<_>>(),
            [Some("a"), Some("b")]
        );
    }

    #[test]
    fn sql_function_body_with_several_statements() {
        let input = "create function f(a int) returns int language sql as $$\n  insert into t values (a);\n  select a;\n$$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.walk_inputs();

        assert_eq!(results.len(), 3);
        for result in &results[1..] {
            let syntax_error = &result.syntax_error;
            assert!(syntax_error.is_none(), "{syntax_error:?}");
            let statement = result.analysable.as_ref().unwrap();
            assert!(statement.function.is_some());
            assert_eq!(
                Some(&input[statement.range]),
                statement.sql.as_deref(),
                "the range is the statement's range in the document"
            );
        }
        assert_eq!(
            results[1].analysable.as_ref().unwrap().sql.as_deref(),
            Some("insert into t values (a);")
        );
        assert_eq!(
            results[2].analysable.as_ref().unwrap().sql.as_deref(),
            Some("select a;")
        );
    }

    #[test]
    fn return_bodies_have_no_syntax_error() {
        for input in [
            "create function f(p int) returns int begin atomic return p + 1; end;",
            "create function return(p int) returns int return p + 1;",
            "create function f(return int) returns int return return + 1;",
        ] {
            let d = Document::new(input.to_string(), 1, &mut Generations::default());

            let results = d.walk_inputs();

            assert_eq!(results.len(), 2, "{input}");
            for result in &results {
                let syntax_error = &result.syntax_error;
                assert!(syntax_error.is_none(), "{input}: {syntax_error:?}");
            }
        }
    }

    #[test]
    fn empty_sql_function_body_has_no_syntax_error() {
        let input = "create function f() returns void language sql as $$ $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.walk_inputs();

        assert_eq!(results.len(), 1);
        assert!(results[0].syntax_error.is_none());
    }

    #[test]
    fn walk_input_has_the_plpgsql_syntax_error() {
        let input = "
CREATE FUNCTION test_func()
    RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    -- syntax error: missing semicolon and typo
    DECLAR x integer
    x := 10;
END;
$$;";

        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let results = d.walk_inputs();

        assert_eq!(results.len(), 1);
        let StatementWalkInput {
            analysable: ast,
            syntax_error: diagnostic,
            ..
        } = &results[0];

        // Should have parsed the CREATE FUNCTION statement
        assert!(ast.is_some());

        // Should have a PL/pgSQL syntax error
        assert!(diagnostic.is_some());
        assert_eq!(
            format!("{:?}", diagnostic.as_ref().unwrap().message),
            "Invalid statement: syntax error at or near \"DECLAR\""
        );
    }

    /// The body of a `DO` block is read once: the walk, the analyser and the formatter share it.
    #[test]
    fn a_do_block_body_is_compiled_once() {
        let input = "do $$\nbegin\n  retrun;\nend $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.walk_inputs();

        assert_eq!(results.len(), 1);
        let walked = results[0].analysable.as_ref().unwrap().plpgsql.clone();
        let stmt = d.statements().next().unwrap();
        let formatted = d.plpgsql_body(&stmt);
        assert!(
            walked
                .zip(formatted)
                .is_some_and(|(walked, formatted)| Arc::ptr_eq(&walked, &formatted))
        );
        let diagnostic = results[0].syntax_error.as_ref().expect("a syntax error");
        let span = diagnostic.location().span.expect("a span");
        assert_eq!(&input[span], "retrun");
    }

    #[test]
    fn plpgsql_syntax_errors_are_at_their_line() {
        // The error is on line 3 of the body, counted from the line of its opening quote.
        for (input, near) in [
            (
                "select 1;\ncreate function f() returns void language plpgsql as $$\nbegin\n  raise notice 'x' 'y';\nend $$;",
                "'y'",
            ),
            (
                "select 1;\r\ncreate function f() returns void language plpgsql as $body$\r\nbegin\r\n  raise notice 'x' 'y';\r\nend $body$;",
                "'y'",
            ),
            (
                "select 1;\ncreate function f() returns void language plpgsql as 'begin\n  null;\n  raise notice ''x'' ''y'';\nend';",
                "''y''",
            ),
            (
                "select 1;\ncreate function f() returns void language plpgsql as $$\nbegin null;\n  retur 1;\nend $$;",
                "retur",
            ),
        ] {
            let d = Document::new(input.to_string(), 1, &mut Generations::default());
            let results = d.walk_inputs();
            let diagnostic = results[1].syntax_error.as_ref().expect(input);
            let span = diagnostic.location().span.expect("a span");
            assert_eq!(&input[span], near, "{input}");
            let index = LineIndex::new(input);
            let body_start = TextSize::try_from(input.find(" as ").unwrap()).unwrap();
            let body_line = index.line_col(body_start).unwrap().line;
            let line = index.line_col(span.start()).unwrap().line;
            assert_eq!(line - body_line + 1, 3, "{input}");
        }
    }

    #[test]
    fn walk_input_of_a_valid_plpgsql_function() {
        let input = "
CREATE FUNCTION valid_func()
    RETURNS integer
    LANGUAGE plpgsql
    AS $$
DECLARE
    x integer := 5;
BEGIN
    RETURN x * 2;
END;
$$;";

        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let results = d.walk_inputs();

        // The function, and the expressions `5` and `x * 2` of its body, with `x` in scope.
        assert_eq!(results.len(), 3);
        let expressions: Vec<_> = results[1..]
            .iter()
            .map(|input| {
                let stmt = input.analysable.as_ref().unwrap();
                assert!(stmt.is_plpgsql() && input.syntax_error.is_none());
                stmt.sql.as_deref().unwrap()
            })
            .collect();
        assert_eq!(expressions, ["SELECT 5", "SELECT x * 2"]);
        let StatementWalkInput {
            analysable: ast,
            syntax_error: diagnostic,
            ..
        } = &results[0];

        // Should have parsed the CREATE FUNCTION statement
        assert!(ast.is_some());

        // Should NOT have any PL/pgSQL syntax errors
        assert!(diagnostic.is_none());
    }

    #[test]
    fn walk_input_of_a_plpgsql_function_twice() {
        let input = "
CREATE FUNCTION cached_func()
    RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE NOTICE 'Testing cache';
END;
$$;";

        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results1 = d.walk_inputs();
        assert_eq!(results1.len(), 1);
        assert!(results1[0].analysable.is_some());
        assert!(results1[0].syntax_error.is_none());

        let results2 = d.walk_inputs();
        assert_eq!(results2.len(), 1);
        assert!(results2[0].analysable.is_some());
        assert!(results2[0].syntax_error.is_none());
    }

    #[test]
    fn statements_have_their_text_and_range() {
        let input = "SELECT 1; INSERT INTO users VALUES (1);";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.statements().collect::<Vec<_>>();
        assert_eq!(results.len(), 2);

        assert_eq!(d.sql(&results[0]), "SELECT 1;");
        assert_eq!(d.sql(&results[1]), "INSERT INTO users VALUES (1);");

        assert_eq!(results[0].range(), TextRange::new(0.into(), 9.into()));
        assert_eq!(results[1].range(), TextRange::new(10.into(), 39.into()));
    }

    #[test]
    fn hstore_delete_function_has_no_syntax_diagnostic() {
        let input = "SELECT delete(resource_attributes, 'gen_ai.system');";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        assert!(d.document_diagnostics().is_empty());

        let results = d.walk_inputs();
        assert_eq!(results.len(), 1);
        assert!(results[0].analysable.is_some());
        assert!(results[0].syntax_error.is_none());
    }

    #[test]
    fn statements_parse_or_have_a_syntax_error() {
        let input = "SELECT 1; INVALID SYNTAX HERE;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.statements().collect::<Vec<_>>();
        assert_eq!(results.len(), 2);

        // First statement should parse successfully
        assert_eq!(d.sql(&results[0]), "SELECT 1;");
        assert!(d.parse(&results[0]).is_ok());

        // Second statement should fail to parse
        assert_eq!(d.sql(&results[1]), "INVALID SYNTAX HERE;");
        assert!(d.parse(&results[1]).is_err());
    }

    #[test]
    fn statements_have_a_tree() {
        let input = "
CREATE FUNCTION test_fn() RETURNS integer AS $$
BEGIN
    RETURN 42;
END;
$$ LANGUAGE plpgsql;";

        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let results = d.statements().collect::<Vec<_>>();

        // The function and the expression `42` of its body.
        assert_eq!(results.len(), 2);
        assert!(d.parse(&results[0]).is_ok());
        assert_eq!(d.tree(&results[0]).root_node().kind(), "program");
    }

    #[test]
    fn statements_of_a_sql_function_body_parse() {
        let input =
            "CREATE FUNCTION add(a int, b int) RETURNS int AS 'SELECT $1 + $2;' LANGUAGE sql;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let results = d.statements().collect::<Vec<_>>();
        assert_eq!(results.len(), 2);

        // Check the function body
        assert!(results[1].is_embedded());
        assert!(results[1].is_embedded_in(&results[0]));
        assert_eq!(d.sql(&results[1]), "SELECT $1 + $2;");
        assert!(d.parse(&results[1]).is_ok());
    }

    #[test]
    fn statements_of_a_plpgsql_body_are_embedded() {
        use EmbeddedKind::{PlpgsqlExpression as Expression, PlpgsqlStatement as Statement};
        let input = "select 1;
create function f(n int) returns int language plpgsql as $$
declare
  total int := n * 2;
begin
  select count(*) into total from t where a = n;
  if total > 0 then
    begin
      insert into log values (total);
    end;
  end if;
  return total + 1;
end $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        assert_eq!(
            d.embedded(),
            [
                // Expressions are `SELECT`s of their value.
                (Expression, "n * 2", "SELECT n * 2".to_owned()),
                (
                    Statement,
                    "select count(*) into total from t where a = n",
                    // PL/pgSQL blanks the `INTO` target.
                    "select count(*)            from t where a = n".to_owned()
                ),
                (Expression, "total > 0", "SELECT total > 0".to_owned()),
                (
                    Statement,
                    "insert into log values (total)",
                    "insert into log values (total)".to_owned()
                ),
                (Expression, "total + 1", "SELECT total + 1".to_owned()),
            ]
        );

        let input = "create function f() returns void language plpgsql as 'declare x text := ''a''; begin if x = ''b'' then perform 1; end if; end';";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        assert_eq!(
            d.embedded(),
            [
                (Expression, "''a''", "SELECT 'a'".to_owned()),
                (Expression, "x = ''b''", "SELECT x = 'b'".to_owned()),
                (Statement, "perform 1", "SELECT 1".to_owned()),
            ]
        );
    }

    #[test]
    fn constant_dynamic_sql_of_a_plpgsql_body_is_embedded() {
        use EmbeddedKind::{PlpgsqlDynamicStatement as Dynamic, PlpgsqlExpression as Expression};
        let input = "create function f(n int) returns setof int language plpgsql as $$
declare r record;
begin
  execute 'insert into t values ($1); delete from u' using n;
  for r in execute 'select a from t' loop end loop;
  return query execute E'select \\'x\\'';
  execute 'select ' || n;
end $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        assert_eq!(
            d.embedded(),
            [
                (
                    Expression,
                    "'insert into t values ($1); delete from u'",
                    "SELECT 'insert into t values ($1); delete from u'".to_owned()
                ),
                (
                    Dynamic,
                    "insert into t values ($1);",
                    "insert into t values ($1);".to_owned()
                ),
                (Dynamic, "delete from u", "delete from u".to_owned()),
                (Expression, "n", "SELECT n".to_owned()),
                (
                    Expression,
                    "'select a from t'",
                    "SELECT 'select a from t'".to_owned()
                ),
                (Dynamic, "select a from t", "select a from t".to_owned()),
                (
                    Expression,
                    "E'select \\'x\\''",
                    "SELECT E'select \\'x\\''".to_owned()
                ),
                (Dynamic, "select \\'x\\'", "select 'x'".to_owned()),
                (
                    Expression,
                    "'select ' || n",
                    "SELECT 'select ' || n".to_owned()
                ),
            ]
        );
        // Its statements are walked, and see none of the function's names.
        let walked: Vec<_> = d
            .walk_inputs()
            .into_iter()
            .filter_map(|input| input.analysable)
            .filter(|stmt| stmt.sql.as_deref() == Some("select a from t"))
            .collect();
        let [stmt] = walked.as_slice() else {
            panic!("{walked:?}");
        };
        assert!(stmt.is_plpgsql());
        let function = stmt.function.as_ref().unwrap();
        assert!(function.params.is_empty());
        assert!(
            function
                .plpgsql
                .as_ref()
                .unwrap()
                .names
                .variables
                .is_empty()
        );

        // In a quoted body, the quotes of the constant are doubled again.
        let input = "create function f() returns void language plpgsql as 'begin execute ''select ''''a''''''; end';";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        assert_eq!(
            d.embedded()
                .into_iter()
                .filter(|(kind, ..)| *kind == Dynamic)
                .collect::<Vec<_>>(),
            [(Dynamic, "select ''''a''''", "select 'a'".to_owned())]
        );
    }

    #[test]
    fn constant_dynamic_sql_has_syntax_errors() {
        let input = "create function f() returns void language plpgsql as $$
begin
  execute 'select from from';
end $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let errors: Vec<_> = d
            .walk_inputs()
            .into_iter()
            .filter_map(|input| input.syntax_error)
            .map(|error| &input[error.location().span.expect("a span")])
            .collect();
        assert_eq!(errors, ["select from from"]);
    }

    #[test]
    fn identical_expressions_of_a_plpgsql_body_are_separate_statements() {
        let input = "create function f(n int) returns int language plpgsql as $$
begin
  if n > 0 then return 1; end if;
  if n > 0 then return 2; end if;
  return 3;
end $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let checks: Vec<_> = d
            .statements()
            .filter(|stmt| d.sql(stmt) == "SELECT n > 0")
            .collect();
        let [first, second] = checks.as_slice() else {
            panic!("{checks:?}");
        };
        // The id is the text: both share the cached parse result, and their ranges tell them
        // apart.
        assert_eq!(first.id(), second.id());
        assert!(Arc::ptr_eq(&d.parse(first), &d.parse(second)));
        assert_ne!(first.range(), second.range());
        assert_eq!(&input[first.range()], "n > 0");
        assert_eq!(&input[second.range()], "n > 0");
        assert!(first.range().end() <= second.range().start());
    }

    #[test]
    fn statements_of_a_plpgsql_body_are_walked_but_not_executed() {
        let input = "create function f(n int) returns int language plpgsql as $$
begin
  insert into log values (n);
  return n + 1;
end $$;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let statements: Vec<_> = d.statements().collect();
        assert_eq!(statements.len(), 3, "{statements:?}");
        for stmt in &statements[1..] {
            assert!(stmt.is_plpgsql());
            let input = d.walk_input(stmt.clone());
            let analysable = input.analysable.expect("the walk gets the statement");
            assert!(analysable.is_plpgsql(), "{analysable:?}");
            assert!(input.syntax_error.is_none() && input.unparsable.is_none());
        }
        let cursor = TextSize::try_from(input.find("log").unwrap()).unwrap();
        let actions = crate::features::code_actions::execute_statement::execute_statement_actions(
            &d, cursor, None,
        );
        assert_eq!(actions.len(), 1, "only the function: {actions:?}");
    }

    /// Locating the statements of PL/pgSQL bodies takes O(body), once per function: functions
    /// with five statements and expressions each. In a release build, 20,000 such functions take
    /// 1.3 s the first time, 0.5 s of it to locate their statements, and 11 ms once they are
    /// cached.
    #[test]
    fn plpgsql_bodies_are_located_in_linear_time() {
        LinearTime::new(
            "locating PL/pgSQL statements",
            |functions| {
                let input = (0..functions)
                    .map(|i| {
                        format!(
                            "create function f{i}(a int) returns int language plpgsql as $$
declare
  b int := a + {i};
begin
  insert into t values (a);
  if b > 0 then
    return b + 1;
  end if;
  return a * 2;
end $$;\n"
                        )
                    })
                    .collect::<String>();
                (functions, input)
            },
            |(functions, input)| {
                let input = input.clone();
                let start = CpuTime::now();
                let d = Document::new(input, 1, &mut Generations::default());
                let statements = d.statements().count();
                let elapsed = start.elapsed();
                assert_eq!(statements, functions * 6);
                // The second time, the statements are cached.
                let start = CpuTime::now();
                assert_eq!(d.statements().count(), statements);
                assert!(start.elapsed() < elapsed, "{:?}", start.elapsed());
                elapsed
            },
        )
        .calibrated_to(std::time::Duration::from_millis(30))
        .assert();
    }

    /// An open quote makes the rest of the file a part of the statement. It isn't completed.
    #[test]
    fn completes_a_statement_with_an_open_quote() {
        let rest = "select a from t;\n".repeat(100);
        let complete = |before: &str, after: &str| {
            let d = Document::new(format!("{before}{after}"), 1, &mut Generations::default());
            let position = TextSize::of(before);
            let stmt = d.statements_near(position).last().expect("a statement");
            let (stmt, tree) = d.completion_statement_with_closed_quote(&stmt, position)?;
            assert_eq!(tree.root_node().end_byte(), d.sql(&stmt).len());
            Some((stmt.range(), d.sql(&stmt).to_owned()))
        };
        assert_eq!(
            complete("select 1;\nselect \"", &format!(" from t;\n{rest}")),
            Some((
                TextRange::new(10.into(), 26.into()),
                "select \" from t;".to_owned()
            ))
        );
        // The quote is closed, or nothing is after the statement.
        assert_eq!(complete("select \"a", "\" from t;\nselect 2;"), None);
        assert_eq!(complete("select \"a", " from t;"), None);
    }

    #[test]
    fn statements_near_a_completion() {
        let input = "SELECT * FROM users; INSERT INTO";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        // No completions after the semicolon of the first statement.
        assert_eq!(d.statements_near(20.into()).count(), 0);

        // Up to two characters after the end of an unterminated statement.
        let results = d.statements_near(32.into()).collect::<Vec<_>>();
        assert_eq!(results.len(), 1);
        assert_eq!(d.sql(&results[0]), "INSERT INTO");
    }

    #[test]
    fn statements_at_yields_the_statements_at_the_position() {
        let input =
            "select 1;\ncreate function f() returns int language sql as 'select 2;';\nselect 3;";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());
        let at = |needle: &str| {
            let position = TextSize::try_from(input.find(needle).unwrap()).unwrap();
            d.statements_at(position)
                .map(|stmt| d.sql(&stmt).to_owned())
                .collect::<Vec<_>>()
        };

        assert_eq!(at("1;"), ["select 1;"]);
        // The `CREATE FUNCTION`, then its body.
        assert_eq!(
            at("2;"),
            [
                "create function f() returns int language sql as 'select 2;';",
                "select 2;"
            ]
        );
        assert_eq!(
            at("returns"),
            ["create function f() returns int language sql as 'select 2;';"]
        );
        assert_eq!(at("select 3"), ["select 3;"]);
        // Between two statements, and past the end.
        assert!(at("\ncreate").is_empty());
        assert!(d.statements_at(TextSize::of(input)).next().is_none());
    }

    #[test]
    fn keeps_the_parsed_statements_that_are_still_in_the_document() {
        let mut generations = Generations::default();
        let mut d = Document::new("select 1;\nselect 2;".to_string(), 1, &mut generations);
        let first = StatementId::new("select 1;");
        let second = StatementId::new("select 2;");
        let first_ast = d.cache.parse(&first, d.generation);
        let second_ast = d.cache.parse(&second, d.generation);
        let first_tree = d.cache.tree(&first, d.generation);

        d.update_content("select 1;\nselect 3;".to_string(), 2, &mut generations)
            .drop_in_background();

        assert!(Arc::ptr_eq(
            &first_ast,
            &d.cache.parse(&first, d.generation)
        ));
        assert!(Arc::ptr_eq(
            &first_tree,
            &d.cache.tree(&first, d.generation)
        ));
        assert!(!Arc::ptr_eq(
            &second_ast,
            &d.cache.parse(&second, d.generation)
        ));
    }

    #[test]
    #[cfg(feature = "db")]
    fn statement_finds_the_statement_with_the_id() {
        let input =
            "SELECT 1; SELECT 2;\ncreate function f() returns int language sql as 'select 3;';";
        let d = Document::new(input.to_string(), 1, &mut Generations::default());

        let all = d.statements().collect::<Vec<_>>();
        assert_eq!(all.len(), 4);
        for stmt in &all {
            let found = d.statement(stmt.id()).unwrap();
            assert_eq!(found.range(), stmt.range());
            assert_eq!(d.sql(&found), d.sql(stmt));
        }

        // Neither a statement that isn't in the document, nor a body of another function.
        assert!(d.statement(&StatementId::new("SELECT 3;")).is_none());
        assert!(
            d.statement(&StatementId::new("SELECT 1;").create_child("select 3;"))
                .is_none()
        );
    }

    /// Each change splits only the statements around it, with the same result as splitting the
    /// whole document.
    #[test]
    fn updates_split_like_the_whole_document() {
        let statements = [
            "create table t (id bigint primary key, name text);",
            "create function f(a int) returns int language sql as $$ select a $$;",
            "select c.relname from pg_class c where c.relnatts = 1;",
            "insert into t values (1, 'x');",
            "-- comment\nselect 1;",
            "update t set name = 'y'",
        ];
        let snippets = [
            "x",
            " ",
            "\n",
            "\n\n",
            ";",
            "select 2;",
            "'",
            "$$",
            "(",
            ")",
            "",
        ];
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut content: String = (0..200)
            .map(|i| statements[i % statements.len()])
            .collect::<Vec<_>>()
            .join("\n");
        let mut generations = Generations::default();
        let mut d = Document::new(content.clone(), 0, &mut generations);
        for version in 1..1_000 {
            let at = below(content.len() + 1);
            let end = (at + below(20)).min(content.len());
            let inserted = snippets[below(snippets.len())];
            content = format!("{}{inserted}{}", &content[..at], &content[end..]);
            d.update_content(content.clone(), version, &mut generations)
                .drop_in_background();

            let whole = pgls_statement_splitter::split(&content);
            assert_eq!(d.split, whole, "{content}");
            assert_eq!(
                format!("{:?}", d.diagnostics),
                format!("{:?}", split_diagnostics(&whole))
            );
        }
    }

    /// With goose's `ENVSUB`, the text that is split has placeholders, which can hide a `;`, and an
    /// edit can change it after the edit, like `ENVSUB ON`. Edits split it like the whole text is
    /// split.
    #[test]
    fn edits_split_the_text_with_the_placeholders_of_the_migration_tool() {
        let goose = MigrationTool::Goose;
        let lines = [
            "-- +goose Up",
            "-- +goose ENVSUB ON",
            "create schema ${SCHEMA:-app};",
            "select '${A}'; select ${B};",
            "-- +goose ENVSUB OFF",
            "select ${C};",
        ];
        let edits = [
            (1, "-- +goose ENVSUB OFF"),
            (1, "-- +goose ENVSUB ON"),
            (3, "select ${A; select ${B};"),
            (4, "-- +goose ENVSUB ON"),
            (2, "create schema ${SCHEMA:-app;x};"),
            (4, "-- +goose ENVSUB OFF"),
            (1, "-- +goose ENVSUB OFF"),
            (1, "-- +goose ENVSUB ON"),
        ];
        let mut lines = lines.map(str::to_string);
        let settings = DocumentSettings {
            project_key: ProjectKey::default(),
            settings_version: 0,
            migration_tool: goose,
            template: Template::None,
            max_size: NonZeroU64::MAX,
        };
        let mut generations = Generations::default();
        let mut d = Document::open(settings, lines.join("\n"), 0, &mut generations);
        for (version, (line, text)) in (1..).zip(edits) {
            lines[line] = text.to_string();
            let content = lines.join("\n");
            d.update_content(content.clone(), version, &mut generations)
                .drop_in_background();

            let whole = Document::open(settings, content.clone(), 0, &mut generations);
            assert_eq!(d.split, whole.split, "{content}");
            assert_eq!(d.text(), whole.text(), "{content}");
        }
    }

    /// After every edit, the cache holds what it held for the statements that are still in the
    /// document, and nothing for the others: an edit drops the statements it removed, also when
    /// another statement has the same text, and the statements of their function bodies.
    #[test]
    fn edits_drop_only_the_statements_they_removed() {
        let statements = [
            "create table t (id bigint primary key, name text);",
            "create function f(a int) returns int language sql as $$ select a; select 2 $$;",
            "select 1;",
            "select 1;",
            "insert into t values (1, 'x');",
            "-- comment\nselect 2;",
        ];
        let snippets = ["x", " ", "\n\n", ";", "select 1;", "1", "(", ""];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut content: String = (0..60)
            .map(|i| statements[i % statements.len()])
            .collect::<Vec<_>>()
            .join("\n");
        let mut generations = Generations::default();
        let mut d = Document::new(content.clone(), 0, &mut generations);
        let fill = |d: &Document| {
            for stmt in d.statements() {
                d.tree(&stmt);
                d.parse(&stmt);
            }
        };
        fill(&d);
        for version in 1..300 {
            let at = below(content.len() + 1);
            let end = (at + below(30)).min(content.len());
            let inserted = snippets[below(snippets.len())];
            content = format!("{}{inserted}{}", &content[..at], &content[end..]);
            d.update_content(content.clone(), version, &mut generations)
                .drop_in_background();
            // Nothing is cached for a statement that isn't in the document.
            let stats = d.cache_stats();
            assert!(stats.parse_results <= stats.statements, "{content}");
            assert!(stats.trees <= stats.statements, "{content}");
            // Every statement is cached once.
            fill(&d);
            let stats = d.cache_stats();
            assert_eq!(stats.parse_results, stats.statements, "{content}");
            assert_eq!(stats.trees, stats.statements, "{content}");
        }
    }

    #[test]
    fn finds_the_statements_an_edit_changed() {
        fn changed<'a>(old: &'a str, new: &str) -> Vec<&'a str> {
            let (old_split, new_split) = (
                pgls_statement_splitter::split(old),
                pgls_statement_splitter::split(new),
            );
            let change = TextChange::between(old, new);
            let range = changed_statements(
                &old_split.ranges,
                &new_split.ranges,
                TextSize::try_from(change.start).unwrap(),
                TextSize::try_from(change.old_end).unwrap(),
                new.len() as i64 - old.len() as i64,
            );
            old_split.ranges[range]
                .iter()
                .map(|range| &old[*range])
                .collect()
        }
        assert_eq!(
            changed(
                "select 1;\nselect 2;\nselect 3;",
                "select 1;\nselect 22;\nselect 3;"
            ),
            ["select 2;"]
        );
        // The same text as the statement before it.
        assert_eq!(
            changed(
                "select 1;\nselect 1;\nselect 1;",
                "select 1;\nselect 1;\n\nselect 1;"
            ),
            Vec::<&str>::new()
        );
        assert_eq!(
            changed("select 1;\nselect 2;", "select 1;\nselect 2;\nselect 3;"),
            Vec::<&str>::new()
        );
        // An edit across two statements changes both.
        assert_eq!(
            changed(
                "select 1;\nselect 2;\nselect 3;",
                "select 1;\nselect 4;\nselect 5;"
            ),
            ["select 2;", "select 3;"]
        );
        assert_eq!(
            changed("select 1;\nselect 2;\nselect 3;", "select 1;\nselect 2;\n"),
            ["select 3;"]
        );
        assert_eq!(changed("select 1;", ""), ["select 1;"]);
        // A change in a multi-byte character.
        assert_eq!(
            changed("select 'é';\nselect 2;", "select 'è';\nselect 2;"),
            ["select 'é';"]
        );
    }

    #[test]
    fn requests_on_a_previous_version_add_nothing_to_the_cache() {
        let mut generations = Generations::default();
        let previous = Document::new("select 1;\nselect 2;".into(), 1, &mut generations);
        let mut current = previous.clone();
        current
            .update_content("select 1;\nselect 3;".into(), 2, &mut generations)
            .drop_in_background();
        // `select 2;` is no longer in the document, so it stays out of the cache.
        for stmt in previous.statements() {
            previous.tree(&stmt);
            previous.parse(&stmt);
        }
        let stats = current.cache_stats();
        assert_eq!((stats.parse_results, stats.trees), (0, 0));
        // It still reads what is cached for the current version.
        let first = StatementId::new("select 1;");
        let cached = current.cache.parse(&first, current.generation);
        assert!(Arc::ptr_eq(
            &cached,
            &previous.cache.parse(&first, previous.generation)
        ));
    }

    /// A clone of a document shares its cache, but a request on the previous version neither
    /// reads nor writes what is cached for the new one.
    #[test]
    fn clones_only_see_the_cache_of_their_content() {
        use crate::workspace::{
            ProjectKey,
            server::document_cache::{CacheKey, MigrationContext, ResolvedStatement},
        };

        let mut generations = Generations::default();
        let previous = Document::new("select 1;".into(), 1, &mut generations);
        let mut current = previous.clone();
        current
            .update_content("select 2;".into(), 2, &mut generations)
            .drop_in_background();
        let key = CacheKey::new(0, ProjectKey::default(), None);
        let context = MigrationContext::default();
        let resolved = || -> Arc<[ResolvedStatement]> { Arc::from(Vec::new()) };

        previous
            .cache()
            .with_walk(&key, previous.generation(), &context, |walk| {
                walk.record_resolved(0.into(), resolved())
            });
        assert!(
            current
                .cache()
                .with_walk(&key, current.generation(), &context, |walk| walk
                    .resolved(0.into()))
                .is_none()
        );
        current
            .cache()
            .with_walk(&key, current.generation(), &context, |walk| {
                walk.record_resolved(0.into(), resolved())
            });
        assert!(
            previous
                .cache()
                .with_walk(&key, previous.generation(), &context, |walk| walk
                    .resolved(0.into()))
                .is_none()
        );
        assert!(
            current
                .cache()
                .with_walk(&key, current.generation(), &context, |walk| walk
                    .resolved(0.into()))
                .is_some()
        );
    }
}
