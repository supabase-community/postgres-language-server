// Generated file, do not edit by hand, see `xtask/codegen`
import type { Transport } from "./transport";
export interface PullFileDiagnosticsParams {
  categories: RuleCategories;
  /**
   * Whether to check the statements against the database. Defaults to [`DatabaseChecks::Run`].
   */
  database_checks?: DatabaseChecks;
  /**
   * At most this many diagnostics are returned, the most severe first.
   */
  max_diagnostics: number;
  only: RuleCode[];
  path: PgLSPath;
  project_key: ProjectKey;
  skip: RuleCode[];
}
export type RuleCategories = RuleCategory[];
/**
 * Whether a diagnostics pull checks the statements against the database: EXPLAIN for the statements whose references all come unchanged from the database, and plpgsql_check for PL/pgSQL functions. The checks take a round trip per statement, seconds on long files, so the language server runs them when a file is opened or saved, and reuses their results while the user types.
 */
export type DatabaseChecks = "run" | "reuse";
export type RuleCode = string;
/**
 * A path of a file of the workspace.
 */
export interface PgLSPath {
  path: string;
  /**
   * Whether this path (usually a file) was fixed as a result of a format/lint/check command with the `--write` filag.
   */
  was_written: boolean;
}
/**
 * Identifies a project of the workspace. [ProjectKey] is serialized like this.
 */
export interface ProjectKey {
  idx: number;
  version: number;
}
export type RuleCategory = "Lint";
export interface PullDiagnosticsResult {
  diagnostics: Diagnostic[];
  /**
   * How many diagnostics `max_diagnostics` left out.
   */
  skipped_diagnostics: number;
  /**
   * Whether the pull stopped before it finished, because the request was cancelled or the document changed, e.g. by an edit or by a settings change. It has no diagnostics then, which doesn't mean that the document has none.
   */
  stopped: boolean;
  /**
   * The client's version of the document whose text the diagnostics are for. `None` if they don't depend on it: the path is ignored or no settings apply, or they are the database's.
   */
  version?: number;
  /**
   * Whether the settings use a database that the pull couldn't use, e.g. because it can't be reached: the diagnostics lack those that need its catalog.
   */
  without_database: boolean;
}
/**
 * Serializable representation for a [Diagnostic](super::Diagnostic).
 */
export interface Diagnostic {
  advices: Advices;
  category?: Category;
  description: string;
  location: Location;
  message: MarkupBuf;
  severity: Severity;
  source?: Diagnostic;
  tags: DiagnosticTags;
  verboseAdvices: Advices;
}
/**
 * Implementation of [Visitor] collecting serializable [Advice] into a vector.
 */
export interface Advices {
  advices: Advice[];
}
export type Category =
  | "lint/addSerialColumn"
  | "lint/addingFieldWithDefault"
  | "lint/addingForeignKeyConstraint"
  | "lint/addingNotNullField"
  | "lint/addingPrimaryKeyConstraint"
  | "lint/addingRequiredField"
  | "lint/ambiguousColumn"
  | "lint/assignmentTypeMismatch"
  | "lint/avoidAddingExclusionConstraint"
  | "lint/avoidAlterEnumAddValue"
  | "lint/avoidAttachingPartition"
  | "lint/avoidCreateTrigger"
  | "lint/avoidEnableDisableTrigger"
  | "lint/avoidWideLockWindow"
  | "lint/banAlterDatabaseOptions"
  | "lint/banAlterDomainWithAddConstraint"
  | "lint/banAlterExtension"
  | "lint/banAlterFunctionOptions"
  | "lint/banAlterGeneratedExpression"
  | "lint/banAlterIdentity"
  | "lint/banAlterPolicyCondition"
  | "lint/banAlterPolicyRoles"
  | "lint/banAlterRoleOptions"
  | "lint/banAlterRowLevelSecurity"
  | "lint/banAlterSystemOptions"
  | "lint/banAlterViewOptions"
  | "lint/banCharField"
  | "lint/banConcurrentIndexCreationInTransaction"
  | "lint/banCreateDomainWithConstraint"
  | "lint/banDeleteWithoutWhere"
  | "lint/banDropColumn"
  | "lint/banDropConstraint"
  | "lint/banDropDatabase"
  | "lint/banDropDefault"
  | "lint/banDropDomain"
  | "lint/banDropExtension"
  | "lint/banDropFunction"
  | "lint/banDropGeneratedExpression"
  | "lint/banDropNotNull"
  | "lint/banDropPolicy"
  | "lint/banDropSchema"
  | "lint/banDropSequence"
  | "lint/banDropTable"
  | "lint/banDropTrigger"
  | "lint/banDropType"
  | "lint/banDropView"
  | "lint/banDuplicateColumnAssignments"
  | "lint/banNonTransactionalStatementInTransaction"
  | "lint/banReplaceViewFunction"
  | "lint/banReplicaIdentity"
  | "lint/banSetSchema"
  | "lint/banTruncate"
  | "lint/banTruncateCascade"
  | "lint/banUncommittedTransaction"
  | "lint/banUpdateWithoutWhere"
  | "lint/banVacuumFull"
  | "lint/changingColumnType"
  | "lint/constraintMissingNotValid"
  | "lint/creatingEnum"
  | "lint/disallowUniqueConstraint"
  | "lint/functionArgumentMismatch"
  | "lint/functionReturnTypeMismatch"
  | "lint/generatedColumnAssignment"
  | "lint/identifierTooLong"
  | "lint/insertColumnMismatch"
  | "lint/intoTargetMismatch"
  | "lint/invalidCallArgument"
  | "lint/invalidCast"
  | "lint/invalidDropTypeSignature"
  | "lint/invalidFormatString"
  | "lint/invalidMerge"
  | "lint/invalidSelectInto"
  | "lint/invalidSequenceReference"
  | "lint/lockTimeoutWarning"
  | "lint/missingFromClauseEntry"
  | "lint/multipleAlterTable"
  | "lint/noAutomaticVariableAssignment"
  | "lint/noCompositeOutParameter"
  | "lint/noConstantAssignment"
  | "lint/noConstantExecute"
  | "lint/noCopyClientInFunction"
  | "lint/noImplicitAssignmentCast"
  | "lint/noIntoWithoutReturning"
  | "lint/noLabeledExpression"
  | "lint/noMultiColumnExpression"
  | "lint/noQueryInExpression"
  | "lint/noRefcursorName"
  | "lint/noReraiseOutsideHandler"
  | "lint/noReservedKeywordNames"
  | "lint/noShadowedParameters"
  | "lint/noShadowedVariables"
  | "lint/noStackedDiagnosticsOutsideHandler"
  | "lint/noTransactionControlInFunction"
  | "lint/noUnassignedOutParameters"
  | "lint/noUnassignedRecord"
  | "lint/noUndefinedExecuteParameters"
  | "lint/noUnreachableCode"
  | "lint/noUnreadParameters"
  | "lint/noUnreadVariables"
  | "lint/noUnsafeDynamicSql"
  | "lint/noUnusedExecuteParameters"
  | "lint/noUnusedFormatArguments"
  | "lint/noUnusedParameters"
  | "lint/noUnusedVariables"
  | "lint/noWriteInStableFunction"
  | "lint/operatorTypeMismatch"
  | "lint/plpgsqlReturnTypeMismatch"
  | "lint/plpgsqlTypeMismatch"
  | "lint/preferAssignment"
  | "lint/preferBigInt"
  | "lint/preferIdentity"
  | "lint/preferJsonb"
  | "lint/preferLowerVolatility"
  | "lint/preferRobustStmts"
  | "lint/preferTextField"
  | "lint/preferTimestamptz"
  | "lint/renamingColumn"
  | "lint/renamingObject"
  | "lint/renamingTable"
  | "lint/requireColumnQualifier"
  | "lint/requireConcurrentDetachPartition"
  | "lint/requireConcurrentIndexCreation"
  | "lint/requireConcurrentIndexDeletion"
  | "lint/requireConcurrentRefreshMatview"
  | "lint/requireConcurrentReindex"
  | "lint/requireEnumValueOrdering"
  | "lint/requireFunctionSchema"
  | "lint/requireFunctionSearchPath"
  | "lint/requireIdleInTransactionTimeout"
  | "lint/requireOperatorSchema"
  | "lint/requireRelationSchema"
  | "lint/requireReturn"
  | "lint/requireSelectInto"
  | "lint/requireSeparateConstraintValidation"
  | "lint/requireStatementTimeout"
  | "lint/requireTableSchema"
  | "lint/requireTypeSchema"
  | "lint/runningStatementWhileHoldingAccessExclusive"
  | "lint/transactionNesting"
  | "lint/unknownColumn"
  | "lint/unknownFunction"
  | "lint/unknownRelation"
  | "lint/unknownSchema"
  | "lint/unknownType"
  | "lint/volatilityMismatch"
  | "pglinter/extensionNotInstalled"
  | "pglinter/ruleDisabledInExtension"
  | "pglinter/base/compositePrimaryKeyTooManyColumns"
  | "pglinter/base/howManyObjectsWithUppercase"
  | "pglinter/base/howManyRedudantIndex"
  | "pglinter/base/howManyTableWithoutIndexOnFk"
  | "pglinter/base/howManyTableWithoutPrimaryKey"
  | "pglinter/base/howManyTablesNeverSelected"
  | "pglinter/base/howManyTablesWithFkMismatch"
  | "pglinter/base/howManyTablesWithFkOutsideSchema"
  | "pglinter/base/howManyTablesWithReservedKeywords"
  | "pglinter/base/howManyTablesWithSameTrigger"
  | "pglinter/base/howManyUnusedIndex"
  | "pglinter/base/severalTableOwnerInSchema"
  | "pglinter/cluster/passwordEncryptionIsMd5"
  | "pglinter/cluster/pgHbaEntriesWithMethodTrustOrPasswordShouldNotExists"
  | "pglinter/cluster/pgHbaEntriesWithMethodTrustShouldNotExists"
  | "pglinter/schema/ownerSchemaIsInternalRole"
  | "pglinter/schema/schemaOwnerDoNotMatchTableOwner"
  | "pglinter/schema/schemaPrefixedOrSuffixedWithEnvt"
  | "pglinter/schema/schemaWithDefaultRoleNotGranted"
  | "pglinter/schema/unsecuredPublicSchema"
  | "splinter/performance/authRlsInitplan"
  | "splinter/performance/duplicateIndex"
  | "splinter/performance/multiplePermissivePolicies"
  | "splinter/performance/noPrimaryKey"
  | "splinter/performance/tableBloat"
  | "splinter/performance/unindexedForeignKeys"
  | "splinter/performance/unusedIndex"
  | "splinter/security/authUsersExposed"
  | "splinter/security/extensionInPublic"
  | "splinter/security/extensionVersionsOutdated"
  | "splinter/security/fkeyToAuthUnique"
  | "splinter/security/foreignTableInApi"
  | "splinter/security/functionSearchPathMutable"
  | "splinter/security/insecureQueueExposedInApi"
  | "splinter/security/materializedViewInApi"
  | "splinter/security/policyExistsRlsDisabled"
  | "splinter/security/rlsDisabledInPublic"
  | "splinter/security/rlsEnabledNoPolicy"
  | "splinter/security/rlsPolicyAlwaysTrue"
  | "splinter/security/rlsReferencesUserMetadata"
  | "splinter/security/securityDefinerView"
  | "splinter/security/sensitiveColumnsExposed"
  | "splinter/security/unsupportedRegTypes"
  | "stdin"
  | "check"
  | "dblint"
  | "format"
  | "configuration"
  | "database/connection"
  | "internalError/io"
  | "internalError/runtime"
  | "internalError/fs"
  | "flags/invalid"
  | "project"
  | "typecheck"
  | "plpgsql_check"
  | "internalError/panic"
  | "syntax"
  | "migrations/psqlSyntax"
  | "migrations/sectionMarkers"
  | "dummy"
  | "lint"
  | "splinter"
  | "splinter/performance"
  | "splinter/security"
  | "pglinter"
  | "pglinter/base"
  | "pglinter/cluster"
  | "pglinter/schema";
export interface Location {
  path?: Resource_for_String;
  sourceCode?: string;
  span?: TextRange;
}
export type MarkupBuf = MarkupNodeBuf[];
/**
 * The severity to associate to a diagnostic.
 */
export type Severity = "hint" | "information" | "warning" | "error" | "fatal";
export type DiagnosticTags = DiagnosticTag[];
/**
 * Serializable representation of a [Diagnostic](super::Diagnostic) advice

See the [Visitor] trait for additional documentation on all the supported advice types.
 */
export type Advice =
  | { log: [LogCategory, MarkupBuf] }
  | { list: MarkupBuf[] }
  | { frame: Location }
  | { diff: TextEdit }
  | { diffWithOffset: [TextEdit, number] }
  | { backtrace: [MarkupBuf, Backtrace] }
  | { command: string }
  | { group: [MarkupBuf, Advices] };
/**
 * Represents the resource a diagnostic is associated with.
 */
export type Resource_for_String = "argv" | "memory" | { file: string };
export type TextRange = [TextSize, TextSize];
export interface MarkupNodeBuf {
  content: string;
  elements: MarkupElement[];
}
/**
 * Internal enum used to automatically generate bit offsets for [DiagnosticTags] and help with the implementation of `serde` and `schemars` for tags.
 */
export type DiagnosticTag =
  | "fixable"
  | "internal"
  | "unnecessaryCode"
  | "deprecatedCode"
  | "verbose";
/**
 * The category for a log advice, defines how the message should be presented to the user.
 */
export type LogCategory = "none" | "info" | "warn" | "error";
export interface TextEdit {
  dictionary: string;
  ops: CompressedOp[];
}
export type Backtrace = BacktraceFrame[];
export type TextSize = number;
/**
 * Enumeration of all the supported markup elements
 */
export type MarkupElement =
  | "Emphasis"
  | "Dim"
  | "Italic"
  | "Underline"
  | "Error"
  | "Success"
  | "Warn"
  | "Info"
  | "Debug"
  | "Trace"
  | "Inverse"
  | { Hyperlink: { href: string } };
export type CompressedOp = { diffOp: DiffOp } | { equalLines: { line_count: number } };
/**
 * Serializable representation of a backtrace frame.
 */
export interface BacktraceFrame {
  ip: number;
  symbols: BacktraceSymbol[];
}
export type DiffOp =
  | { equal: { range: TextRange } }
  | { insert: { range: TextRange } }
  | { delete: { range: TextRange } };
/**
 * Serializable representation of a backtrace frame symbol.
 */
export interface BacktraceSymbol {
  colno?: number;
  filename?: string;
  lineno?: number;
  name?: string;
}
export interface PullFileFormattingParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  path: PgLSPath;
  project_key: ProjectKey;
  /**
   * Optional range to format. If None, format the entire file.
   */
  range?: TextRange;
}
export interface PullFormattingResult {
  diagnostics: Diagnostic[];
  formatted: string;
  original: string;
  statements: StatementFormatResult[];
}
export interface StatementFormatResult {
  formatted: string;
  original: string;
  range: TextRange;
}
export interface PullDatabaseDiagnosticsParams {
  categories: RuleCategories;
  /**
   * At most this many diagnostics are returned, the most severe first.
   */
  max_diagnostics: number;
  only: RuleCode[];
  project_key: ProjectKey;
  skip: RuleCode[];
}
export interface CheckDatabaseConnectionParams {
  /**
   * The project whose databases are checked: the one of its root settings and of every nested configuration file.
   */
  project_key: ProjectKey;
}
export interface CheckDatabaseConnectionResult {
  /**
   * Why the configured databases cannot be used, one message per database that can't.
   */
  errors: string[];
  /**
   * In how many milliseconds the first of the databases that can't be used is tried again, if they are backed off. A check before then finds them unusable without connecting.
   */
  retry_after_ms?: number;
}
export interface CodeActionsParams {
  cursor_position: TextSize;
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  only: RuleCode[];
  path: PgLSPath;
  project_key: ProjectKey;
  skip: RuleCode[];
}
export interface CodeActionsResult {
  actions: CodeAction[];
}
export interface CodeAction {
  disabled_reason?: string;
  kind: CodeActionKind;
  title: string;
}
export type CodeActionKind =
  | { Edit: EditAction }
  | { Command: CommandAction }
  | { EditAndCommand: [EditAction, CommandAction] };
export interface EditAction {
  applicability: Applicability;
  category: ActionCategory;
  /**
   * Non-overlapping edits of the file, ordered by their position.
   */
  edits: RangeEdit[];
  /**
   * The category of the diagnostic the action fixes or suppresses, e.g. `lint/banDropTable`. `None` for refactors.
   */
  rule?: string;
}
export interface CommandAction {
  category: CommandActionCategory;
}
/**
 * Whether a fix can be applied without reviewing it.
 */
export type Applicability = "always" | "maybeIncorrect";
/**
 * The category of a code action, this type maps directly to the [CodeActionKind] type in the Language Server Protocol specification

[CodeActionKind]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#codeActionKind
 */
export type ActionCategory =
  | { QuickFix: string }
  | { Refactor: RefactorKind }
  | { Source: SourceActionKind }
  | { Other: string };
/**
 * Replaces the text in `range` with `new_text`, e.g. an edit of a fix or a code action. Unlike `TextEdit`, which is a diff of a whole text, it only knows the range it replaces.

The ranges come from rules and frontends, so every application checks them, in release builds too: an edit out of order, or one that doesn't lie on char boundaries, is rejected instead of panicking or changing the wrong text.
 */
export interface RangeEdit {
  new_text: string;
  range: TextRange;
}
export type CommandActionCategory = "InvalidateSchemaCache" | { ExecuteStatement: StatementId };
/**
 * The sub-category of a refactor code action.

[Check the LSP spec](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#codeActionKind) for more information:
 */
export type RefactorKind = "None" | "Extract" | "Inline" | "Rewrite" | { Other: string };
/**
 * The sub-category of a source code action
 */
export type SourceActionKind = "FixAll" | "None" | "OrganizeImports" | { Other: string };
/**
 * `StatementId` can represent IDs for nested statements.

For example, an SQL function really consist of two statements; the function creation and the body:

```sql create or replace function get_product_name(product_id INT) -- the root statement returns varchar as $$ select * from … -- the child statement $$ LANGUAGE plpgsql; ```

For now, we only support SQL functions – no complex, nested statements.
 */
export type StatementId =
  | { Root: { content: string } }
  | { Child: { content: string; parent_content: string } };
export interface FixFileParams {
  fix_file_mode: FixFileMode;
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  only: RuleCode[];
  path: PgLSPath;
  project_key: ProjectKey;
  skip: RuleCode[];
}
/**
 * Which fixes `fix_file` applies.
 */
export type FixFileMode = "SafeFixes" | "SafeAndUnsafeFixes";
export interface FixFileResult {
  /**
   * The content of the file with the fixes applied.
   */
  code: string;
  /**
   * The number of fixes that were applied.
   */
  fixes_applied: number;
  /**
   * The number of unsafe fixes that were not applied with [FixFileMode::SafeFixes].
   */
  skipped_suggested_fixes: number;
}
export interface GetCompletionsParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  /**
   * The File for which a completion is requested.
   */
  path: PgLSPath;
  /**
   * The Cursor position in the file for which a completion is requested.
   */
  position: TextSize;
  project_key: ProjectKey;
}
export interface CompletionsResult {
  items: CompletionItem[];
}
export interface CompletionItem {
  completion_text?: CompletionText;
  description: string;
  detail?: string;
  kind: CompletionItemKind;
  label: string;
  preselected: boolean;
  /**
   * String used for sorting by LSP clients.
   */
  sort_text: string;
}
/**
 * The text that the editor should fill in. If `None`, the `label` should be used. Tables, for example, might have different completion_texts:

label: "users", description: "Schema: auth", completion_text: "auth.users".
 */
export interface CompletionText {
  is_snippet: boolean;
  /**
   * A `range` is required because some editors replace the current token, others naively insert the text. Having a range where start == end makes it an insertion.
   */
  range: TextRange;
  text: string;
}
export type CompletionItemKind =
  | "table"
  | "function"
  | "column"
  | "parameter"
  | "schema"
  | "policy"
  | "role"
  | "keyword"
  | "variable";
export interface OnHoverParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  path: PgLSPath;
  position: TextSize;
  project_key: ProjectKey;
}
export interface OnHoverResult {
  /**
   * Can contain multiple blocks of markdown if the hovered-on item is ambiguous.
   */
  markdown_blocks: string[];
}
export interface GoToDefinitionParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  path: PgLSPath;
  position: TextSize;
  project_key: ProjectKey;
}
export interface GoToDefinitionResult {
  /**
   * Where the name at the position is declared, in the same file. Empty if it isn't a variable or parameter of a PL/pgSQL function, or its declaration wasn't found.
   */
  ranges: TextRange[];
}
export interface FindReferencesParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  /**
   * Whether the declaration is one of the references.
   */
  include_declaration: boolean;
  path: PgLSPath;
  position: TextSize;
  project_key: ProjectKey;
}
export interface FindReferencesResult {
  /**
   * The uses of the name at the position in the same file, in order. Empty if it isn't a variable or parameter of a PL/pgSQL function.
   */
  ranges: TextRange[];
}
export interface PullInlayHintsParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  path: PgLSPath;
  project_key: ProjectKey;
  /**
   * The hints of the statements that overlap this range are returned.
   */
  range: TextRange;
}
export interface PullInlayHintsResult {
  hints: InlayHint[];
}
export interface InlayHint {
  kind: InlayHintKind;
  label: string;
  /**
   * The offset in the file that the hint is shown before.
   */
  offset: TextSize;
}
export type InlayHintKind = "parameter";
export interface PullSemanticTokensParams {
  /**
   * The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  path: PgLSPath;
  project_key: ProjectKey;
  /**
   * The tokens of the statements that overlap this range are returned. `None` for the whole file.
   */
  range?: TextRange;
}
export interface PullSemanticTokensResult {
  /**
   * The tokens, ordered by their start. Tokens don't overlap, and each is on a single line.
   */
  tokens: SemanticToken[];
}
export interface SemanticToken {
  /**
   * Whether the object is built into Postgres: it is in `pg_catalog` or `information_schema`.
   */
  defaultLibrary: boolean;
  kind: SemanticTokenKind;
  /**
   * The range in the file.
   */
  range: TextRange;
}
/**
 * What a token refers to.
 */
export type SemanticTokenKind =
  | "function"
  | "type"
  | "namespace"
  | "class"
  | "property"
  | "parameter"
  | "enumMember"
  | "variable";
export interface RegisterProjectFolderParams {
  /**
   * The folder of the project. A project without a folder contains every path.
   */
  path?: string;
  /**
   * The folder with symlinks resolved, if that differs from `path`, e.g. for a folder opened through a symlink. The paths below it belong to the project too.
   */
  realPath?: string;
}
export interface FindProjectParams {
  path: PgLSPath;
}
export type Nullable_ProjectKey = ProjectKey | null;
export interface UnregisterProjectFolderParams {
  path: PgLSPath;
}
export interface UpdateSettingsParams {
  configuration: PartialConfiguration;
  gitignore_matches: string[];
  /**
   * The project whose root settings are updated.
   */
  project_key: ProjectKey;
  /**
   * Whether the configuration replaces the root settings. Otherwise it is merged into them, and the sections it doesn't set keep their values.
   */
  replace?: boolean;
  vcs_base_path?: string;
  /**
   * The folder that relative paths and globs of the configuration are resolved against: the folder of the configuration file.
   */
  workspace_directory?: string;
}
/**
 * The configuration that is contained inside the configuration file.
 */
export interface PartialConfiguration {
  /**
   * A field for the [JSON schema](https://json-schema.org/) specification
   */
  $schema?: string;
  /**
   * The configuration of the database connection
   */
  db?: PartialDatabaseConfiguration;
  /**
   * A list of paths to other JSON files, used to extends the current configuration.
   */
  extends?: StringSet;
  /**
   * The configuration of the filesystem
   */
  files?: PartialFilesConfiguration;
  /**
   * The configuration for the SQL formatter
   */
  format?: PartialFormatConfiguration;
  /**
   * The configuration for inlay hints in editors
   */
  inlayHints?: PartialInlayHintsConfiguration;
  /**
   * The configuration for the linter
   */
  linter?: PartialLinterConfiguration;
  /**
   * Configure migrations
   */
  migrations?: PartialMigrationsConfiguration;
  /**
   * The configuration for pglinter
   */
  pglinter?: PartialPglinterConfiguration;
  /**
   * The configuration for plpgsql_check
   */
  plpgsqlCheck?: PartialPlPgSqlCheckConfiguration;
  /**
   * The configuration for semantic highlighting in editors
   */
  semanticTokens?: PartialSemanticTokensConfiguration;
  /**
   * The configuration for splinter
   */
  splinter?: PartialSplinterConfiguration;
  /**
   * The configuration of SQL files that are format strings of a host language
   */
  templating?: PartialTemplatingConfiguration;
  /**
   * The configuration for type checking
   */
  typecheck?: PartialTypecheckConfiguration;
  /**
   * The configuration of the VCS integration
   */
  vcs?: PartialVcsConfiguration;
}
/**
 * The configuration of the database connection.
 */
export interface PartialDatabaseConfiguration {
  /**
   * Glob patterns of the databases that code actions may execute statements against, matched against `host:port/database`. A pattern without a port, e.g. `localhost/*`, is matched against `host/database` and allows every port.
   */
  allowStatementExecutionsAgainst?: StringSet;
  /**
   * The connection timeout in seconds.
   */
  connTimeoutSecs?: number;
  /**
   * A connection string that encodes the full connection setup. When provided, it takes precedence over the individual fields. Can also be set via the `DATABASE_URL` environment variable.
   */
  connectionString?: string;
  /**
   * The name of the database. Can also be set via the `PGDATABASE` environment variable.
   */
  database?: string;
  /**
   * The host of the database. Required if you want database-related features. All else falls back to sensible defaults. Can also be set via the `PGHOST` environment variable.
   */
  host?: string;
  /**
   * The password to connect to the database. Can also be set via the `PGPASSWORD` environment variable.
   */
  password?: string;
  /**
   * The port of the database. Can also be set via the `PGPORT` environment variable.
   */
  port?: number;
  /**
   * How long a statement executed from the editor may run, in seconds, before Postgres cancels it. `0` keeps the `statement_timeout` of the database. Default: `60`.
   */
  statementTimeoutSecs?: number;
  /**
   * The username to connect to the database. Can also be set via the `PGUSER` environment variable.
   */
  username?: string;
}
export type StringSet = string[];
/**
 * The configuration of the filesystem
 */
export interface PartialFilesConfiguration {
  /**
   * A list of Unix shell style patterns. Will ignore files/folders that will match these patterns.
   */
  ignore?: StringSet;
  /**
   * A list of Unix shell style patterns. Will handle only those files/folders that will match these patterns.
   */
  include?: StringSet;
  /**
   * The maximum allowed size for source code files in bytes. Files above this limit are not checked for performance reasons, and get a warning that says so. Defaults to 10 MiB
   */
  maxSize?: number;
}
/**
 * The configuration for SQL formatting.
 */
export interface PartialFormatConfiguration {
  /**
   * How an explicit cast is spelled: "cast" for `CAST(x AS t)`, "operator" for `x::t`. Default: "cast".
   */
  castStyle?: CastStyle;
  /**
   * Where the body of a clause starts: "break" for a new line, "compact" to keep the first element on the keyword line. Compact also keeps a select list of a single item on the select line. Default: "break".
   */
  clauseBodyStyle?: ClauseBodyStyle;
  /**
   * Where a comma sits when a list breaks: "trailing" or "leading". Default: "trailing".
   */
  commaStyle?: CommaStyle;
  /**
   * Constant casing (NULL, TRUE, FALSE): "upper" or "lower". Default: "lower".
   */
  constantCase?: KeywordCase;
  /**
   * If `false`, it disables the formatter. `true` by default.
   */
  enabled?: boolean;
  /**
   * Function names mapped to the number of adjacent arguments in one logical group. `json_build_object` and `jsonb_build_object` are grouped in pairs by default; configure a size of `1` to opt out.
   */
  functionArgumentGroups?: { [key: string]: number };
  /**
   * A list of Unix shell style patterns. The formatter will ignore files/folders that will match these patterns.
   */
  ignore?: StringSet;
  /**
   * A list of Unix shell style patterns. The formatter will include files/folders that will match these patterns.
   */
  include?: StringSet;
  /**
   * Number of spaces (or tab width) for indentation. Default: 2.
   */
  indentSize?: number;
  /**
   * Indentation style: "spaces" or "tabs". Default: "spaces".
   */
  indentStyle?: IndentStyle;
  /**
   * If `true`, the terminating semicolon goes on its own line when the statement spans several lines. Default: `false`.
   */
  isolateSemicolon?: boolean;
  /**
   * Keyword casing: "upper" or "lower". Default: "lower".
   */
  keywordCase?: KeywordCase;
  /**
   * How a statement is laid out: "fit" breaks only when a line would exceed the line width, "expanded" always breaks between clauses, between the items of a select list, before every AND/OR of a condition and before every CASE branch. Default: "fit".
   */
  layout?: Layout;
  /**
   * Maximum line width before breaking. Default: 100.
   */
  lineWidth?: number;
  /**
   * Where a boolean operator sits when a condition breaks: "trailing" or "leading". Default: "trailing".
   */
  logicalOperatorPlacement?: LogicalOperatorPlacement;
  /**
   * If `true`, skip formatting of SQL and PL/pgSQL function and `DO` bodies (keep them verbatim). Default: `false`.
   */
  skipFnBodies?: boolean;
  /**
   * Data type casing (text, varchar, int): "upper" or "lower". Default: "lower".
   */
  typeCase?: KeywordCase;
  /**
   * How VALUES rows are laid out: "fit" breaks only past the line width, "expanded" puts each row on its own indented line. Default: "fit".
   */
  valuesRowLayout?: Layout;
}
/**
 * The configuration for inlay hints.
 */
export interface PartialInlayHintsConfiguration {
  /**
   * if `false`, the language server sends no inlay hints. `true` by default
   */
  enabled?: boolean;
  /**
   * Which arguments of function calls show the name of their parameter: "all", "literals" (only constants like `1`, `'a'`, `true` or `null`) or "none". Default: "all".
   */
  parameterNames?: ParameterNameHints;
}
export interface PartialLinterConfiguration {
  /**
   * if `false`, it disables the feature and the linter won't be executed. `true` by default
   */
  enabled?: boolean;
  /**
   * The level of all rules of a group, unless a rule is configured individually.
   */
  groups?: LinterGroups;
  /**
   * A list of Unix shell style patterns. The linter will ignore files/folders that will match these patterns.
   */
  ignore?: StringSet;
  /**
   * A list of Unix shell style patterns. The linter will include files/folders that will match these patterns.
   */
  include?: StringSet;
  /**
   * List of rules
   */
  rules?: LinterRules;
}
/**
 * The configuration of the migration files
 */
export interface PartialMigrationsConfiguration {
  /**
   * Ignore the migrations up to this version, in the version format of the migration tool: a number like `20250301120000`, or a string like `"0042"`. The version of a migration is the number its file name starts with.
   */
  after?: MigrationVersion;
  /**
   * If `false`, the down sections of migration files are not linted. Default: `true`.
   */
  lintDown?: boolean;
  /**
   * The directory where the migration files are stored
   */
  migrationsDir?: string;
  /**
   * Deprecated: use `tool`, which wins if both are set.
   */
  sectionMarkers?: MigrationTool;
  /**
   * The migration tool that runs the migration files: "supabase", "dbmate", "goose" or "none". The marker comments of the tool split a migration file into up and down sections, which are analysed as migrations of their own: `-- migrate:up` and `-- migrate:down` of dbmate, `-- +goose Up` and `-- +goose Down` of goose. The Supabase CLI runs every file as one migration. Default: "none", every file is one migration.
   */
  tool?: MigrationTool;
}
export interface PartialPglinterConfiguration {
  /**
   * if `false`, it disables the feature and the linter won't be executed. `false` by default
   */
  enabled?: boolean;
  /**
   * List of rules
   */
  rules?: PglinterRules;
}
/**
 * The configuration for plpgsql_check.
 */
export interface PartialPlPgSqlCheckConfiguration {
  /**
   * Enable all warnings, overriding individual warning parameters. `false` by default.
   */
  allWarnings?: boolean;
  /**
   * Detect deprecated patterns like explicit cursor name assignments in refcursor variables. `false` by default.
   */
  compatibilityWarnings?: boolean;
  /**
   * Permit variables holding constant values to be used like constants. `true` by default.
   */
  constantTracing?: boolean;
  /**
   * if `false`, it disables the feature and plpgsql_check won't be executed. `true` by default
   */
  enabled?: boolean;
  /**
   * Show warnings regarding missing RETURN statements, shadowed variables, dead code, and unused parameters. `true` by default.
   */
  extraWarnings?: boolean;
  /**
   * Stop processing at the first error. `true` by default.
   */
  fatalErrors?: boolean;
  /**
   * Raise warnings when in-comment options are utilized. `false` by default.
   */
  incommentOptionsUsageWarning?: boolean;
  /**
   * Show warnings about attribute count mismatches, variable overlaps, unused variables, and unwanted casting. `true` by default.
   */
  otherWarnings?: boolean;
  /**
   * Flag performance issues like declared types with modifiers and implicit casts that may prevent index usage. `false` by default.
   */
  performanceWarnings?: boolean;
  /**
   * Identify potential SQL injection vulnerabilities in dynamic statements. `false` by default.
   */
  securityWarnings?: boolean;
  /**
   * Activate in-comment options embedded in function source code. `true` by default.
   */
  useIncommentOptions?: boolean;
  /**
   * Disable all warnings, overriding individual warning parameters. `false` by default.
   */
  withoutWarnings?: boolean;
}
/**
 * The configuration for semantic highlighting.
 */
export interface PartialSemanticTokensConfiguration {
  /**
   * if `false`, the language server sends no semantic tokens, and editors keep the highlighting of their grammar. `true` by default
   */
  enabled?: boolean;
}
export interface PartialSplinterConfiguration {
  /**
   * if `false`, it disables the feature and the linter won't be executed. `true` by default
   */
  enabled?: boolean;
  /**
   * A list of glob patterns for database objects to ignore across all rules. Patterns use Unix-style globs where `*` matches any sequence of characters. Format: `schema.object_name`, e.g., "public.my_table", "audit.*"
   */
  ignore?: StringSet;
  /**
   * List of rules
   */
  rules?: SplinterRules;
}
/**
 * The configuration of SQL files that are format strings of a host language.
 */
export interface PartialTemplatingConfiguration {
  /**
   * A list of Unix shell style patterns. The files that match them are no templates.
   */
  ignore?: StringSet;
  /**
   * A list of Unix shell style patterns. Only the files that match them are templates.
   */
  include?: StringSet;
  /**
   * The format strings that the files are: "go-printf" for Go's `fmt.Sprintf` (`%s`, `%d`, `%[1]v`, `%%`), "rust-fmt" for Rust's `format!` (`{}`, `{0}`, `{name}`, `{{`), or "none". The analysis reads the SQL around the placeholders. Default: "none".
   */
  syntax?: Template;
}
/**
 * The configuration for type checking.
 */
export interface PartialTypecheckConfiguration {
  /**
   * if `false`, it disables the feature and the typechecker won't be executed. `true` by default
   */
  enabled?: boolean;
  /**
   * Default search path schemas for type checking. Can be a list of schema names or glob patterns like ["public", "app_*"]. If not specified, defaults to ["public"].
   */
  searchPath?: StringSet;
}
/**
 * Set of properties to integrate with a VCS software.
 */
export interface PartialVcsConfiguration {
  /**
   * The kind of client.
   */
  clientKind?: VcsClientKind;
  /**
   * The main branch of the project
   */
  defaultBranch?: string;
  /**
   * Whether we should integrate itself with the VCS client
   */
  enabled?: boolean;
  /**
	 * The folder where we should check for VCS files. By default, we will use the same folder where `postgres-language-server.jsonc` was found.

If we can't find the configuration, it will attempt to use the current working directory. If no current working directory can't be found, we won't use the VCS integration, and a diagnostic will be emitted
	 */
  root?: string;
  /**
   * Whether we should use the VCS ignore file. When [true], we will ignore the files specified in the ignore file.
   */
  useIgnoreFile?: boolean;
}
/**
 * How an explicit cast is spelled.
 */
export type CastStyle = "cast" | "operator";
/**
 * Where the body of a clause starts.
 */
export type ClauseBodyStyle = "break" | "compact";
/**
 * Where a comma sits when a list breaks across lines.
 */
export type CommaStyle = "trailing" | "leading";
/**
 * Keyword casing style for the formatter.
 */
export type KeywordCase = "upper" | "lower";
/**
 * Indentation style for the formatter.
 */
export type IndentStyle = "spaces" | "tabs";
/**
 * How a statement is laid out across lines.
 */
export type Layout = "fit" | "expanded";
/**
 * Where a boolean operator sits when a condition breaks across lines.
 */
export type LogicalOperatorPlacement = "trailing" | "leading";
/**
 * Which arguments of function calls show the name of their parameter.
 */
export type ParameterNameHints = "all" | "literals" | "none";
/**
 * The level of all rules of a group, unless a rule is configured individually.
 */
export interface LinterGroups {
  /**
   * Code that fails at runtime for reasons other than names or types.
   */
  correctness?: RulePlainConfiguration;
  /**
   * Code that loses data or breaks existing clients.
   */
  destructive?: RulePlainConfiguration;
  /**
   * New rules that are still being tested. Never enabled by presets.
   */
  nursery?: RulePlainConfiguration;
  /**
   * Valid code that is slower than it needs to be. Not enabled by the recommended preset.
   */
  performance?: RulePlainConfiguration;
  /**
   * Valid code that may be dangerous against a live database: locks, rewrites, or blocking.
   */
  safety?: RulePlainConfiguration;
  /**
   * Code that can be exploited or that depends on an attacker-controlled search path. Not enabled by the recommended preset.
   */
  security?: RulePlainConfiguration;
  /**
   * Schema design preferences. Not enabled by the recommended preset.
   */
  style?: RulePlainConfiguration;
  /**
   * Code that fails at runtime because of names or types. Needs a database connection.
   */
  typecheck?: RulePlainConfiguration;
}
export interface LinterRules {
  /**
   * Adding a column with a SERIAL type or GENERATED ALWAYS AS ... STORED causes a full table rewrite.
   */
  addSerialColumn?: RuleConfiguration_for_Null;
  /**
   * Adding a column with a DEFAULT value may lead to a table rewrite while holding an ACCESS EXCLUSIVE lock.
   */
  addingFieldWithDefault?: RuleConfiguration_for_Null;
  /**
   * Adding a foreign key constraint requires a table scan and a SHARE ROW EXCLUSIVE lock on both tables, which blocks writes.
   */
  addingForeignKeyConstraint?: RuleConfiguration_for_Null;
  /**
   * Setting a column NOT NULL blocks reads while the table is scanned.
   */
  addingNotNullField?: RuleConfiguration_for_Null;
  /**
   * Adding a primary key constraint results in locks and table rewrites.
   */
  addingPrimaryKeyConstraint?: RuleConfiguration_for_Null;
  /**
   * Adding a new column that is NOT NULL and has no default value to an existing table effectively makes it required.
   */
  addingRequiredField?: RuleConfiguration_for_Null;
  /**
   * It enables ALL rules. The rules that belong to `nursery` won't be enabled.
   */
  all?: boolean;
  /**
   * An unqualified column name matches columns of more than one relation in scope.
   */
  ambiguousColumn?: RuleConfiguration_for_Null;
  /**
   * An expression assigned to a column or a PL/pgSQL variable cannot be coerced to its type.
   */
  assignmentTypeMismatch?: RuleConfiguration_for_Null;
  /**
   * Adding an exclusion constraint acquires an ACCESS EXCLUSIVE lock.
   */
  avoidAddingExclusionConstraint?: RuleConfiguration_for_Null;
  /**
   * ALTER TYPE ... ADD VALUE cannot run inside a transaction block in older Postgres versions.
   */
  avoidAlterEnumAddValue?: RuleConfiguration_for_Null;
  /**
   * Attaching a partition acquires an ACCESS EXCLUSIVE lock on the partition.
   */
  avoidAttachingPartition?: RuleConfiguration_for_Null;
  /**
   * Creating a trigger acquires a SHARE ROW EXCLUSIVE lock on the table.
   */
  avoidCreateTrigger?: RuleConfiguration_for_Null;
  /**
   * Enabling or disabling a trigger acquires a SHARE ROW EXCLUSIVE lock.
   */
  avoidEnableDisableTrigger?: RuleConfiguration_for_Null;
  /**
   * Acquiring ACCESS EXCLUSIVE locks on multiple tables widens the lock window.
   */
  avoidWideLockWindow?: RuleConfiguration_for_Null;
  /**
   * Changing the options or settings of a database may change behaviour for existing clients.
   */
  banAlterDatabaseOptions?: RuleConfiguration_for_Null;
  /**
   * Adding a constraint to a domain has poor support for online migrations.
   */
  banAlterDomainWithAddConstraint?: RuleConfiguration_for_Null;
  /**
   * Updating an extension or removing an object from it may break existing clients.
   */
  banAlterExtension?: RuleConfiguration_for_Null;
  /**
   * Changing the options of a function, procedure or routine may change behaviour for existing clients.
   */
  banAlterFunctionOptions?: RuleConfiguration_for_Null;
  /**
   * Adding a generated column or changing its expression may break existing clients.
   */
  banAlterGeneratedExpression?: RuleConfiguration_for_Null;
  /**
   * Changing the identity of a column may break inserts from existing clients.
   */
  banAlterIdentity?: RuleConfiguration_for_Null;
  /**
   * Changing the condition of a policy may change access for existing clients.
   */
  banAlterPolicyCondition?: RuleConfiguration_for_Null;
  /**
   * Changing the roles of a policy may change access for existing clients.
   */
  banAlterPolicyRoles?: RuleConfiguration_for_Null;
  /**
   * Changing the options or settings of a role may change access or behaviour for existing clients.
   */
  banAlterRoleOptions?: RuleConfiguration_for_Null;
  /**
   * Changing row level security on a table may change access for existing clients.
   */
  banAlterRowLevelSecurity?: RuleConfiguration_for_Null;
  /**
   * Changing the server configuration may change behaviour for existing clients.
   */
  banAlterSystemOptions?: RuleConfiguration_for_Null;
  /**
   * Changing the options of a view may change behaviour for existing clients.
   */
  banAlterViewOptions?: RuleConfiguration_for_Null;
  /**
   * Using CHAR(n) or CHARACTER(n) types is discouraged.
   */
  banCharField?: RuleConfiguration_for_Null;
  /**
   * Concurrent index operations are not allowed within a transaction.
   */
  banConcurrentIndexCreationInTransaction?: RuleConfiguration_for_Null;
  /**
   * Domains with constraints have poor support for online migrations.
   */
  banCreateDomainWithConstraint?: RuleConfiguration_for_Null;
  /**
   * A DELETE statement without a WHERE clause will remove all rows from the table.
   */
  banDeleteWithoutWhere?: RuleConfiguration_for_Null;
  /**
   * Dropping a column may break existing clients.
   */
  banDropColumn?: RuleConfiguration_for_Null;
  /**
   * Dropping a constraint may break existing clients.
   */
  banDropConstraint?: RuleConfiguration_for_Null;
  /**
   * Dropping a database may break existing clients (and everything else, really).
   */
  banDropDatabase?: RuleConfiguration_for_Null;
  /**
   * Dropping a column or domain default may break existing clients.
   */
  banDropDefault?: RuleConfiguration_for_Null;
  /**
   * Dropping a domain may break existing clients.
   */
  banDropDomain?: RuleConfiguration_for_Null;
  /**
   * Dropping an extension may break existing clients.
   */
  banDropExtension?: RuleConfiguration_for_Null;
  /**
   * Dropping a function, procedure, routine, or aggregate may break existing clients.
   */
  banDropFunction?: RuleConfiguration_for_Null;
  /**
   * Dropping the expression of a generated column may break existing clients.
   */
  banDropGeneratedExpression?: RuleConfiguration_for_Null;
  /**
   * Dropping a NOT NULL constraint may break existing clients.
   */
  banDropNotNull?: RuleConfiguration_for_Null;
  /**
   * Dropping a policy or rule may change behaviour for existing clients.
   */
  banDropPolicy?: RuleConfiguration_for_Null;
  /**
   * Dropping a schema will remove all objects within it and may break existing clients.
   */
  banDropSchema?: RuleConfiguration_for_Null;
  /**
   * Dropping a sequence may break existing clients.
   */
  banDropSequence?: RuleConfiguration_for_Null;
  /**
   * Dropping a table may break existing clients.
   */
  banDropTable?: RuleConfiguration_for_Null;
  /**
   * Dropping a trigger acquires an ACCESS EXCLUSIVE lock on the table.
   */
  banDropTrigger?: RuleConfiguration_for_Null;
  /**
   * Dropping a type, cast, operator, operator class, or operator family may break existing clients.
   */
  banDropType?: RuleConfiguration_for_Null;
  /**
   * Dropping a view or materialized view may break existing clients.
   */
  banDropView?: RuleConfiguration_for_Null;
  /**
   * A column is assigned or declared more than once.
   */
  banDuplicateColumnAssignments?: RuleConfiguration_for_Null;
  /**
   * Statements that Postgres can't run inside a transaction block.
   */
  banNonTransactionalStatementInTransaction?: RuleConfiguration_for_Null;
  /**
   * Replacing a view, function, procedure, trigger, rule or aggregate may change behaviour for existing clients.
   */
  banReplaceViewFunction?: RuleConfiguration_for_Null;
  /**
   * Changing the replica identity of a table or a publication may break logical replication consumers.
   */
  banReplicaIdentity?: RuleConfiguration_for_Null;
  /**
   * Moving an object to another schema may break existing clients.
   */
  banSetSchema?: RuleConfiguration_for_Null;
  /**
   * Truncating a table removes all rows and can cause data loss in production.
   */
  banTruncate?: RuleConfiguration_for_Null;
  /**
   * Using TRUNCATE's CASCADE option will truncate any tables that are also foreign-keyed to the specified tables.
   */
  banTruncateCascade?: RuleConfiguration_for_Null;
  /**
   * A transaction is started but never committed or rolled back.
   */
  banUncommittedTransaction?: RuleConfiguration_for_Null;
  /**
   * An UPDATE statement without a WHERE clause will modify all rows in the table.
   */
  banUpdateWithoutWhere?: RuleConfiguration_for_Null;
  /**
   * VACUUM FULL rewrites the entire table and acquires an ACCESS EXCLUSIVE lock.
   */
  banVacuumFull?: RuleConfiguration_for_Null;
  /**
   * Changing a column type may require a table rewrite and break existing clients.
   */
  changingColumnType?: RuleConfiguration_for_Null;
  /**
   * Adding constraints without NOT VALID blocks all reads and writes.
   */
  constraintMissingNotValid?: RuleConfiguration_for_Null;
  /**
   * Creating enum types is not recommended for new applications.
   */
  creatingEnum?: RuleConfiguration_for_Null;
  /**
   * Disallow adding a UNIQUE constraint without using an existing index.
   */
  disallowUniqueConstraint?: RuleConfiguration_for_Null;
  /**
   * A function name and argument count exist, but its argument types do not select exactly one overload, or CALL selects a function that isn't a procedure.
   */
  functionArgumentMismatch?: RuleConfiguration_for_Null;
  /**
   * The final statement of a SQL function doesn't return what the function is declared to return.
   */
  functionReturnTypeMismatch?: RuleConfiguration_for_Null;
  /**
   * An INSERT or UPDATE assigns a value to a generated column or a GENERATED ALWAYS identity column.
   */
  generatedColumnAssignment?: RuleConfiguration_for_Null;
  /**
   * Identifiers longer than 63 bytes are silently truncated.
   */
  identifierTooLong?: RuleConfiguration_for_Null;
  /**
   * An INSERT has a different number of target columns than values.
   */
  insertColumnMismatch?: RuleConfiguration_for_Null;
  /**
   * A query of a PL/pgSQL function or DO block returns more or fewer columns than the variables it is assigned to.
   */
  intoTargetMismatch?: RuleConfiguration_for_Null;
  /**
   * A CALL in a PL/pgSQL function or DO block passes something other than a variable to an output parameter of the procedure.
   */
  invalidCallArgument?: RuleConfiguration_for_Null;
  /**
   * An explicit cast is not permitted between the source and target types.
   */
  invalidCast?: RuleConfiguration_for_Null;
  /**
   * DROP TYPE and DROP DOMAIN don't take a parameter list.
   */
  invalidDropTypeSignature?: RuleConfiguration_for_Null;
  /**
   * A format() call whose format string Postgres rejects.
   */
  invalidFormatString?: RuleConfiguration_for_Null;
  /**
   * A MERGE, or merge_action(), that Postgres rejects.
   */
  invalidMerge?: RuleConfiguration_for_Null;
  /**
   * A SELECT ... INTO that Postgres rejects.
   */
  invalidSelectInto?: RuleConfiguration_for_Null;
  /**
   * nextval, currval or setval of a relation that isn't a sequence.
   */
  invalidSequenceReference?: RuleConfiguration_for_Null;
  /**
   * Taking a dangerous lock without setting a lock timeout can cause indefinite blocking.
   */
  lockTimeoutWarning?: RuleConfiguration_for_Null;
  /**
   * A column is qualified with a name that is not in the FROM clause.
   */
  missingFromClauseEntry?: RuleConfiguration_for_Null;
  /**
   * Multiple ALTER TABLE statements on the same table should be combined into a single statement.
   */
  multipleAlterTable?: RuleConfiguration_for_Null;
  /**
   * Assignments to the variables that PL/pgSQL sets itself: the variable of an integer FOR loop, FOUND and the TG_ variables.
   */
  noAutomaticVariableAssignment?: RuleConfiguration_for_Null;
  /**
   * Composite OUT parameters of a PL/pgSQL function or procedure with other OUT parameters.
   */
  noCompositeOutParameter?: RuleConfiguration_for_Null;
  /**
   * A CONSTANT variable passed to an output parameter of a procedure, or opened as a cursor without a name.
   */
  noConstantAssignment?: RuleConfiguration_for_Null;
  /**
   * A PL/pgSQL EXECUTE of a string constant without parameters, which can be a plain SQL statement.
   */
  noConstantExecute?: RuleConfiguration_for_Null;
  /**
   * COPY FROM STDIN or COPY TO STDOUT in PL/pgSQL.
   */
  noCopyClientInFunction?: RuleConfiguration_for_Null;
  /**
   * A value of a PL/pgSQL function or DO block that is converted to the type of the variable it is assigned to each time it runs.
   */
  noImplicitAssignmentCast?: RuleConfiguration_for_Null;
  /**
   * INTO on an INSERT, UPDATE, DELETE or MERGE without RETURNING, or RETURN QUERY of a statement that returns no rows.
   */
  noIntoWithoutReturning?: RuleConfiguration_for_Null;
  /**
   * An expression of a PL/pgSQL function or DO block that ends in a word Postgres reads as a label.
   */
  noLabeledExpression?: RuleConfiguration_for_Null;
  /**
   * An expression of a PL/pgSQL function or DO block that returns several columns, like x := 1, 2.
   */
  noMultiColumnExpression?: RuleConfiguration_for_Null;
  /**
   * An expression of a PL/pgSQL function or DO block that is a query, like x := a from t.
   */
  noQueryInExpression?: RuleConfiguration_for_Null;
  /**
   * A cursor name given as a string in a PL/pgSQL function or DO block, like curs := 'mycursor'.
   */
  noRefcursorName?: RuleConfiguration_for_Null;
  /**
   * RAISE without parameters outside an exception handler.
   */
  noReraiseOutsideHandler?: RuleConfiguration_for_Null;
  /**
   * A parameter, variable or label of a PL/pgSQL function or DO block whose name is a reserved keyword of SQL.
   */
  noReservedKeywordNames?: RuleConfiguration_for_Null;
  /**
   * A variable of a PL/pgSQL function that has the name of a parameter of the function.
   */
  noShadowedParameters?: RuleConfiguration_for_Null;
  /**
   * A variable of a PL/pgSQL function or DO block that has the name of a variable of an enclosing block.
   */
  noShadowedVariables?: RuleConfiguration_for_Null;
  /**
   * GET STACKED DIAGNOSTICS outside an exception handler.
   */
  noStackedDiagnosticsOutsideHandler?: RuleConfiguration_for_Null;
  /**
   * Transaction control that PL/pgSQL rejects when it runs.
   */
  noTransactionControlInFunction?: RuleConfiguration_for_Null;
  /**
   * OUT parameters of a PL/pgSQL function or procedure that its body never assigns.
   */
  noUnassignedOutParameters?: RuleConfiguration_for_Null;
  /**
   * A record variable of a PL/pgSQL function or DO block whose fields are used, but that is never assigned.
   */
  noUnassignedRecord?: RuleConfiguration_for_Null;
  /**
   * A $n in the SQL of a PL/pgSQL EXECUTE that its USING clause passes no value for.
   */
  noUndefinedExecuteParameters?: RuleConfiguration_for_Null;
  /**
   * Statements that control can never reach in a PL/pgSQL function or DO block.
   */
  noUnreachableCode?: RuleConfiguration_for_Null;
  /**
   * Parameters of a PL/pgSQL function or procedure that its body assigns but never reads.
   */
  noUnreadParameters?: RuleConfiguration_for_Null;
  /**
   * Variables of a PL/pgSQL function or DO block that are assigned but never read.
   */
  noUnreadVariables?: RuleConfiguration_for_Null;
  /**
   * A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it.
   */
  noUnsafeDynamicSql?: RuleConfiguration_for_Null;
  /**
   * A value of the USING clause of a PL/pgSQL EXECUTE that its SQL never reads.
   */
  noUnusedExecuteParameters?: RuleConfiguration_for_Null;
  /**
   * A format() call passes an argument that its format string never reads.
   */
  noUnusedFormatArguments?: RuleConfiguration_for_Null;
  /**
   * Parameters of a PL/pgSQL function or procedure that its body never uses.
   */
  noUnusedParameters?: RuleConfiguration_for_Null;
  /**
   * Variables that a PL/pgSQL function or DO block declares but never uses.
   */
  noUnusedVariables?: RuleConfiguration_for_Null;
  /**
   * A statement that writes in a STABLE or IMMUTABLE PL/pgSQL function.
   */
  noWriteInStableFunction?: RuleConfiguration_for_Null;
  /**
   * An operator exists by name but cannot be resolved for the operand types, or has multiple equally suitable candidates.
   */
  operatorTypeMismatch?: RuleConfiguration_for_Null;
  /**
   * A PL/pgSQL function returns a row that doesn't match its declared result.
   */
  plpgsqlReturnTypeMismatch?: RuleConfiguration_for_Null;
  /**
   * A FOREACH loop of a PL/pgSQL function or DO block over a value that isn't an array, or with a loop variable that doesn't match its SLICE.
   */
  plpgsqlTypeMismatch?: RuleConfiguration_for_Null;
  /**
   * SELECT expr INTO variable without a FROM in a PL/pgSQL function or DO block, where an assignment variable := expr does the same.
   */
  preferAssignment?: RuleConfiguration_for_Null;
  /**
   * Prefer BIGINT over smaller integer types.
   */
  preferBigInt?: RuleConfiguration_for_PreferBigIntOptions;
  /**
   * Prefer using IDENTITY columns over serial columns.
   */
  preferIdentity?: RuleConfiguration_for_Null;
  /**
   * Prefer JSONB over JSON types.
   */
  preferJsonb?: RuleConfiguration_for_Null;
  /**
   * A PL/pgSQL function that could be declared STABLE or IMMUTABLE.
   */
  preferLowerVolatility?: RuleConfiguration_for_Null;
  /**
   * Prefer statements with guards for robustness in migrations.
   */
  preferRobustStmts?: RuleConfiguration_for_Null;
  /**
   * Prefer using TEXT over VARCHAR(n) types.
   */
  preferTextField?: RuleConfiguration_for_Null;
  /**
   * Prefer TIMESTAMPTZ over TIMESTAMP types.
   */
  preferTimestamptz?: RuleConfiguration_for_Null;
  /**
   * It enables the lint rules recommended by Postgres Language Server. `true` by default.
   */
  recommended?: boolean;
  /**
   * Renaming columns may break existing queries and application code.
   */
  renamingColumn?: RuleConfiguration_for_Null;
  /**
   * Renaming an object or an enum value may break existing clients.
   */
  renamingObject?: RuleConfiguration_for_Null;
  /**
   * Renaming tables may break existing queries and application code.
   */
  renamingTable?: RuleConfiguration_for_Null;
  /**
   * Columns in queries should be qualified with their table.
   */
  requireColumnQualifier?: RuleConfiguration_for_Null;
  /**
   * Detaching a partition without CONCURRENTLY acquires an ACCESS EXCLUSIVE lock.
   */
  requireConcurrentDetachPartition?: RuleConfiguration_for_Null;
  /**
   * Creating indexes non-concurrently can lock the table for writes.
   */
  requireConcurrentIndexCreation?: RuleConfiguration_for_Null;
  /**
   * Dropping indexes non-concurrently can lock the table for reads.
   */
  requireConcurrentIndexDeletion?: RuleConfiguration_for_Null;
  /**
   * REFRESH MATERIALIZED VIEW without CONCURRENTLY acquires an ACCESS EXCLUSIVE lock.
   */
  requireConcurrentRefreshMatview?: RuleConfiguration_for_Null;
  /**
   * REINDEX without CONCURRENTLY acquires an ACCESS EXCLUSIVE lock on the table.
   */
  requireConcurrentReindex?: RuleConfiguration_for_Null;
  /**
   * ALTER TYPE ... ADD VALUE without BEFORE or AFTER appends the value to the end of the enum.
   */
  requireEnumValueOrdering?: RuleConfiguration_for_Null;
  /**
   * Function calls should be schema-qualified.
   */
  requireFunctionSchema?: RuleConfiguration_for_Null;
  /**
   * A SQL or PL/pgSQL function or procedure without a safe search_path of its own.
   */
  requireFunctionSearchPath?: RuleConfiguration_for_Null;
  /**
   * Dangerous lock statements should be preceded by SET idle_in_transaction_session_timeout.
   */
  requireIdleInTransactionTimeout?: RuleConfiguration_for_Null;
  /**
   * Operators should be schema-qualified.
   */
  requireOperatorSchema?: RuleConfiguration_for_Null;
  /**
   * Relations in queries should be schema-qualified.
   */
  requireRelationSchema?: RuleConfiguration_for_Null;
  /**
   * PL/pgSQL functions whose control reaches the end of the body without a RETURN.
   */
  requireReturn?: RuleConfiguration_for_RequireReturnOptions;
  /**
   * A query in PL/pgSQL whose rows go nowhere.
   */
  requireSelectInto?: RuleConfiguration_for_Null;
  /**
   * Validating a constraint in the same transaction it was added as NOT VALID defeats the purpose.
   */
  requireSeparateConstraintValidation?: RuleConfiguration_for_Null;
  /**
   * Dangerous lock statements should be preceded by SET statement_timeout.
   */
  requireStatementTimeout?: RuleConfiguration_for_Null;
  /**
   * Table names in DDL should be schema-qualified.
   */
  requireTableSchema?: RuleConfiguration_for_Null;
  /**
   * Type names should be schema-qualified.
   */
  requireTypeSchema?: RuleConfiguration_for_Null;
  /**
   * Running additional statements while holding an ACCESS EXCLUSIVE lock blocks all table access.
   */
  runningStatementWhileHoldingAccessExclusive?: RuleConfiguration_for_Null;
  /**
   * Deprecated: configure rules directly in `linter.rules`, and groups in `linter.groups`.
   */
  safety?: Safety;
  /**
   * Detects problematic transaction nesting that could lead to unexpected behavior.
   */
  transactionNesting?: RuleConfiguration_for_Null;
  /**
   * A column does not exist on the relation or record it is taken from.
   */
  unknownColumn?: RuleConfiguration_for_Null;
  /**
   * No function with this name accepts this number of arguments.
   */
  unknownFunction?: RuleConfiguration_for_Null;
  /**
   * A table, view, or materialized view does not exist.
   */
  unknownRelation?: RuleConfiguration_for_Null;
  /**
   * A schema does not exist.
   */
  unknownSchema?: RuleConfiguration_for_Null;
  /**
   * A type does not exist.
   */
  unknownType?: RuleConfiguration_for_Null;
  /**
   * A query in an IMMUTABLE or STABLE function that is more volatile than the function.
   */
  volatilityMismatch?: RuleConfiguration_for_Null;
}
/**
 * The version of a migration, as the configuration writes it: a number, or a string that the migration tool reads in its own format.
 */
export type MigrationVersion = number | string;
/**
 * The migration tool that runs the migration files.
 */
export type MigrationTool = "none" | "supabase" | "dbmate" | "goose";
export interface PglinterRules {
  /**
   * It enables all rules.
   */
  all?: boolean;
  base?: Base;
  cluster?: Cluster;
  /**
   * It enables the recommended rules. `true` by default.
   */
  recommended?: boolean;
  schema?: Schema;
}
export interface SplinterRules {
  /**
   * It enables all rules.
   */
  all?: boolean;
  performance?: Performance;
  /**
   * It enables the recommended rules. `true` by default.
   */
  recommended?: boolean;
  security?: Security;
}
/**
 * The format strings of a host language that the SQL files are.
 */
export type Template = "none" | "go-printf" | "rust-fmt";
export type VcsClientKind = "git";
export type RulePlainConfiguration = "warn" | "error" | "info" | "off";
export type RuleConfiguration_for_Null = RulePlainConfiguration | RuleWithOptions_for_Null;
export type RuleConfiguration_for_PreferBigIntOptions =
  | RulePlainConfiguration
  | RuleWithOptions_for_PreferBigIntOptions;
export type RuleConfiguration_for_RequireReturnOptions =
  | RulePlainConfiguration
  | RuleWithOptions_for_RequireReturnOptions;
/**
 * The former `linter.rules.safety` group, which contained all rules at the time.
 */
export interface Safety {
  addSerialColumn?: RuleConfiguration_for_Null;
  addingFieldWithDefault?: RuleConfiguration_for_Null;
  addingForeignKeyConstraint?: RuleConfiguration_for_Null;
  addingNotNullField?: RuleConfiguration_for_Null;
  addingPrimaryKeyConstraint?: RuleConfiguration_for_Null;
  addingRequiredField?: RuleConfiguration_for_Null;
  all?: boolean;
  avoidAddingExclusionConstraint?: RuleConfiguration_for_Null;
  avoidAlterEnumAddValue?: RuleConfiguration_for_Null;
  avoidAttachingPartition?: RuleConfiguration_for_Null;
  avoidCreateTrigger?: RuleConfiguration_for_Null;
  avoidEnableDisableTrigger?: RuleConfiguration_for_Null;
  avoidWideLockWindow?: RuleConfiguration_for_Null;
  banCharField?: RuleConfiguration_for_Null;
  banConcurrentIndexCreationInTransaction?: RuleConfiguration_for_Null;
  banDeleteWithoutWhere?: RuleConfiguration_for_Null;
  banDropColumn?: RuleConfiguration_for_Null;
  banDropDatabase?: RuleConfiguration_for_Null;
  banDropNotNull?: RuleConfiguration_for_Null;
  banDropSchema?: RuleConfiguration_for_Null;
  banDropTable?: RuleConfiguration_for_Null;
  banDropTrigger?: RuleConfiguration_for_Null;
  banTruncate?: RuleConfiguration_for_Null;
  banTruncateCascade?: RuleConfiguration_for_Null;
  banUpdateWithoutWhere?: RuleConfiguration_for_Null;
  banVacuumFull?: RuleConfiguration_for_Null;
  changingColumnType?: RuleConfiguration_for_Null;
  concurrentRefreshMatviewLock?: RuleConfiguration_for_Null;
  constraintMissingNotValid?: RuleConfiguration_for_Null;
  creatingEnum?: RuleConfiguration_for_Null;
  disallowUniqueConstraint?: RuleConfiguration_for_Null;
  lockTimeoutWarning?: RuleConfiguration_for_Null;
  multipleAlterTable?: RuleConfiguration_for_Null;
  preferBigInt?: RuleConfiguration_for_PreferBigIntOptions;
  preferBigintOverInt?: RuleConfiguration_for_Null;
  preferBigintOverSmallint?: RuleConfiguration_for_Null;
  preferIdentity?: RuleConfiguration_for_Null;
  preferJsonb?: RuleConfiguration_for_Null;
  preferRobustStmts?: RuleConfiguration_for_Null;
  preferTextField?: RuleConfiguration_for_Null;
  preferTimestamptz?: RuleConfiguration_for_Null;
  recommended?: boolean;
  renamingColumn?: RuleConfiguration_for_Null;
  renamingTable?: RuleConfiguration_for_Null;
  requireConcurrentDetachPartition?: RuleConfiguration_for_Null;
  requireConcurrentIndexCreation?: RuleConfiguration_for_Null;
  requireConcurrentIndexDeletion?: RuleConfiguration_for_Null;
  requireConcurrentRefreshMatview?: RuleConfiguration_for_Null;
  requireConcurrentReindex?: RuleConfiguration_for_Null;
  requireIdleInTransactionTimeout?: RuleConfiguration_for_Null;
  requireSeparateConstraintValidation?: RuleConfiguration_for_Null;
  requireStatementTimeout?: RuleConfiguration_for_Null;
  runningStatementWhileHoldingAccessExclusive?: RuleConfiguration_for_Null;
  transactionNesting?: RuleConfiguration_for_Null;
}
/**
 * A list of rules that belong to this group
 */
export interface Base {
  /**
   * It enables ALL rules for this group.
   */
  all?: boolean;
  /**
   * CompositePrimaryKeyTooManyColumns (B012): Detect tables with composite primary keys involving more than 4 columns
   */
  compositePrimaryKeyTooManyColumns?: RuleConfiguration_for_Null;
  /**
   * HowManyObjectsWithUppercase (B005): Count number of objects with uppercase in name or in columns.
   */
  howManyObjectsWithUppercase?: RuleConfiguration_for_Null;
  /**
   * HowManyRedudantIndex (B002): Count number of redundant index vs nb index.
   */
  howManyRedudantIndex?: RuleConfiguration_for_Null;
  /**
   * HowManyTableWithoutIndexOnFk (B003): Count number of tables without index on foreign key.
   */
  howManyTableWithoutIndexOnFk?: RuleConfiguration_for_Null;
  /**
   * HowManyTableWithoutPrimaryKey (B001): Count number of tables without primary key.
   */
  howManyTableWithoutPrimaryKey?: RuleConfiguration_for_Null;
  /**
   * HowManyTablesNeverSelected (B006): Count number of table(s) that has never been selected.
   */
  howManyTablesNeverSelected?: RuleConfiguration_for_Null;
  /**
   * HowManyTablesWithFkMismatch (B008): Count number of tables with foreign keys that do not match the key reference type.
   */
  howManyTablesWithFkMismatch?: RuleConfiguration_for_Null;
  /**
   * HowManyTablesWithFkOutsideSchema (B007): Count number of tables with foreign keys outside their schema.
   */
  howManyTablesWithFkOutsideSchema?: RuleConfiguration_for_Null;
  /**
   * HowManyTablesWithReservedKeywords (B010): Count number of database objects using reserved keywords in their names.
   */
  howManyTablesWithReservedKeywords?: RuleConfiguration_for_Null;
  /**
   * HowManyTablesWithSameTrigger (B009): Count number of tables using the same trigger vs nb table with their own triggers.
   */
  howManyTablesWithSameTrigger?: RuleConfiguration_for_Null;
  /**
   * HowManyUnusedIndex (B004): Count number of unused index vs nb index (base on pg_stat_user_indexes, indexes associated to unique constraints are discard.)
   */
  howManyUnusedIndex?: RuleConfiguration_for_Null;
  /**
   * It enables the recommended rules for this group
   */
  recommended?: boolean;
  /**
   * SeveralTableOwnerInSchema (B011): In a schema there are several tables owned by different owners.
   */
  severalTableOwnerInSchema?: RuleConfiguration_for_Null;
}
/**
 * A list of rules that belong to this group
 */
export interface Cluster {
  /**
   * It enables ALL rules for this group.
   */
  all?: boolean;
  /**
   * PasswordEncryptionIsMd5 (C003): This configuration is not secure anymore and will prevent an upgrade to Postgres 18. Warning, you will need to reset all passwords after this is changed to scram-sha-256.
   */
  passwordEncryptionIsMd5?: RuleConfiguration_for_Null;
  /**
   * PgHbaEntriesWithMethodTrustOrPasswordShouldNotExists (C002): This configuration is extremely insecure and should only be used in a controlled, non-production environment for testing purposes. In a production environment, you should use more secure authentication methods such as md5, scram-sha-256, or cert, and restrict access to trusted IP addresses only.
   */
  pgHbaEntriesWithMethodTrustOrPasswordShouldNotExists?: RuleConfiguration_for_Null;
  /**
   * PgHbaEntriesWithMethodTrustShouldNotExists (C001): This configuration is extremely insecure and should only be used in a controlled, non-production environment for testing purposes. In a production environment, you should use more secure authentication methods such as md5, scram-sha-256, or cert, and restrict access to trusted IP addresses only.
   */
  pgHbaEntriesWithMethodTrustShouldNotExists?: RuleConfiguration_for_Null;
  /**
   * It enables the recommended rules for this group
   */
  recommended?: boolean;
}
/**
 * A list of rules that belong to this group
 */
export interface Schema {
  /**
   * It enables ALL rules for this group.
   */
  all?: boolean;
  /**
   * OwnerSchemaIsInternalRole (S004): Owner of schema should not be any internal pg roles, or owner is a superuser (not sure it is necesary).
   */
  ownerSchemaIsInternalRole?: RuleConfiguration_for_Null;
  /**
   * It enables the recommended rules for this group
   */
  recommended?: boolean;
  /**
   * SchemaOwnerDoNotMatchTableOwner (S005): The schema owner and tables in the schema do not match.
   */
  schemaOwnerDoNotMatchTableOwner?: RuleConfiguration_for_Null;
  /**
   * SchemaPrefixedOrSuffixedWithEnvt (S002): The schema is prefixed with one of staging,stg,preprod,prod,sandbox,sbox string. Means that when you refresh your preprod, staging environments from production, you have to rename the target schema from prod_ to stg_ or something like. It is possible, but it is never easy.
   */
  schemaPrefixedOrSuffixedWithEnvt?: RuleConfiguration_for_Null;
  /**
   * SchemaWithDefaultRoleNotGranted (S001): The schema has no default role. Means that futur table will not be granted through a role. So you will have to re-execute grants on it.
   */
  schemaWithDefaultRoleNotGranted?: RuleConfiguration_for_Null;
  /**
   * UnsecuredPublicSchema (S003): Only authorized users should be allowed to create objects.
   */
  unsecuredPublicSchema?: RuleConfiguration_for_Null;
}
/**
 * A list of rules that belong to this group
 */
export interface Performance {
  /**
   * It enables ALL rules for this group.
   */
  all?: boolean;
  /**
   * Auth RLS Initialization Plan: Detects if calls to `current_setting()` and `auth.()` in RLS policies are being unnecessarily re-evaluated for each row
   */
  authRlsInitplan?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Duplicate Index: Detects cases where two ore more identical indexes exist.
   */
  duplicateIndex?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Multiple Permissive Policies: Detects if multiple permissive row level security policies are present on a table for the same `role` and `action` (e.g. insert). Multiple permissive policies are suboptimal for performance as each policy must be executed for every relevant query.
   */
  multiplePermissivePolicies?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * No Primary Key: Detects if a table does not have a primary key. Tables without a primary key can be inefficient to interact with at scale.
   */
  noPrimaryKey?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * It enables the recommended rules for this group
   */
  recommended?: boolean;
  /**
   * Table Bloat: Detects if a table has excess bloat and may benefit from maintenance operations like vacuum full or cluster.
   */
  tableBloat?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Unindexed foreign keys: Identifies foreign key constraints without a covering index, which can impact database performance.
   */
  unindexedForeignKeys?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Unused Index: Detects if an index has never been used and may be a candidate for removal.
   */
  unusedIndex?: RuleConfiguration_for_SplinterRuleOptions;
}
/**
 * A list of rules that belong to this group
 */
export interface Security {
  /**
   * It enables ALL rules for this group.
   */
  all?: boolean;
  /**
   * Exposed Auth Users: Detects if auth.users is exposed to anon or authenticated roles via a view or materialized view in schemas exposed to PostgREST, potentially compromising user data security.
   */
  authUsersExposed?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Extension in Public: Detects extensions installed in the `public` schema.
   */
  extensionInPublic?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Extension Versions Outdated: Detects extensions that are not using the default (recommended) version.
   */
  extensionVersionsOutdated?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Foreign Key to Auth Unique Constraint: Detects user defined foreign keys to unique constraints in the auth schema.
   */
  fkeyToAuthUnique?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Foreign Table in API: Detects foreign tables that are accessible over APIs. Foreign tables do not respect row level security policies.
   */
  foreignTableInApi?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Function Search Path Mutable: Detects functions where the search_path parameter is not set.
   */
  functionSearchPathMutable?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Insecure Queue Exposed in API: Detects cases where an insecure Queue is exposed over Data APIs
   */
  insecureQueueExposedInApi?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Materialized View in API: Detects materialized views that are accessible over the Data APIs.
   */
  materializedViewInApi?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Policy Exists RLS Disabled: Detects cases where row level security (RLS) policies have been created, but RLS has not been enabled for the underlying table.
   */
  policyExistsRlsDisabled?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * It enables the recommended rules for this group
   */
  recommended?: boolean;
  /**
   * RLS Disabled in Public: Detects cases where row level security (RLS) has not been enabled on tables in schemas exposed to PostgREST
   */
  rlsDisabledInPublic?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * RLS Enabled No Policy: Detects cases where row level security (RLS) has been enabled on a table but no RLS policies have been created.
   */
  rlsEnabledNoPolicy?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * RLS Policy Always True: Detects RLS policies that use overly permissive expressions like USING (true) or WITH CHECK (true) for UPDATE, DELETE, or INSERT operations. SELECT policies with USING (true) are intentionally excluded as this pattern is often used deliberately for public read access.
   */
  rlsPolicyAlwaysTrue?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * RLS references user metadata: Detects when Supabase Auth user_metadata is referenced insecurely in a row level security (RLS) policy.
   */
  rlsReferencesUserMetadata?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Security Definer View: Detects views defined with the SECURITY DEFINER property. These views enforce Postgres permissions and row level security policies (RLS) of the view creator, rather than that of the querying user
   */
  securityDefinerView?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Sensitive Columns Exposed: Detects tables exposed via API that contain columns with potentially sensitive data (PII, credentials, financial info) without RLS protection.
   */
  sensitiveColumnsExposed?: RuleConfiguration_for_SplinterRuleOptions;
  /**
   * Unsupported reg types: Identifies columns using unsupported reg* types outside pg_catalog schema, which prevents database upgrades using pg_upgrade.
   */
  unsupportedRegTypes?: RuleConfiguration_for_SplinterRuleOptions;
}
export interface RuleWithOptions_for_Null {
  /**
   * The severity of the emitted diagnostics by the rule
   */
  level: RulePlainConfiguration;
  /**
   * Rule's options
   */
  options: null;
}
export interface RuleWithOptions_for_PreferBigIntOptions {
  /**
   * The severity of the emitted diagnostics by the rule
   */
  level: RulePlainConfiguration;
  /**
   * Rule's options
   */
  options: PreferBigIntOptions;
}
export interface RuleWithOptions_for_RequireReturnOptions {
  /**
   * The severity of the emitted diagnostics by the rule
   */
  level: RulePlainConfiguration;
  /**
   * Rule's options
   */
  options: RequireReturnOptions;
}
export type RuleConfiguration_for_SplinterRuleOptions =
  | RulePlainConfiguration
  | RuleWithOptions_for_SplinterRuleOptions;
export interface PreferBigIntOptions {
  checkInt?: boolean;
  checkSmallint?: boolean;
}
export interface RequireReturnOptions {
  /**
   * Which functions to report: `"certain"`, those in which no `RETURN` of the body can be reached, or `"possible"`, also those in which some path reaches the end (the default).
   */
  report?: RequireReturnReport;
}
export interface RuleWithOptions_for_SplinterRuleOptions {
  /**
   * The severity of the emitted diagnostics by the rule
   */
  level: RulePlainConfiguration;
  /**
   * Rule's options
   */
  options: SplinterRuleOptions;
}
/**
 * Which functions `requireReturn` reports.
 */
export type RequireReturnReport = "certain" | "possible";
/**
 * Shared options for all splinter rules.

These options allow configuring per-rule filtering of database objects.
 */
export interface SplinterRuleOptions {
  /**
	 * A list of glob patterns for database objects to ignore.

Patterns use Unix-style globs where: - `*` matches any sequence of characters - `?` matches any single character

Each pattern should be in the format `schema.object_name`, for example: - `"public.my_table"` - ignores a specific table - `"audit.*"` - ignores all objects in the audit schema - `"*.audit_*"` - ignores objects with audit_ prefix in any schema
	 */
  ignore?: string[];
}
export interface UpdateNestedSettingsParams {
  /**
   * Every configuration file below the root of the project. They replace the previous ones.
   */
  nested: NestedSettingsParams[];
  projectKey: ProjectKey;
}
/**
 * The configuration file of a folder below the root of a project.
 */
export interface NestedSettingsParams {
  configuration: PartialConfiguration;
  /**
   * The folder of the configuration file. Its settings apply to the files below it.
   */
  directory: string;
  gitignoreMatches: string[];
  vcsBasePath?: string;
}
export interface UpdateNestedSettingsResult {
  /**
   * The folders whose settings now apply. The others are ignored by the settings above them, or are not below the root of the project.
   */
  applied: string[];
  /**
   * The folders whose configuration could not be applied, with the reason. Their files use the default settings, never the ones of the configuration above them.
   */
  errors: NestedSettingsError[];
}
export interface NestedSettingsError {
  directory: string;
  message: string;
}
export interface OpenFileParams {
  content: string;
  path: PgLSPath;
  project_key: ProjectKey;
  version: number;
}
/**
 * What `open_file` did.
 */
export interface OpenFileResult {
  /**
   * The generation of the file's content, `None` if the workspace ignores the file. It is unique across all files and contents, and a change of the settings keeps it. The reads that take a `generation` then work on exactly this content.
   */
  generation?: number;
}
export interface CloseFileParams {
  path: PgLSPath;
  project_key: ProjectKey;
}
export interface ChangeFileParams {
  content: string;
  path: PgLSPath;
  project_key: ProjectKey;
  version: number;
}
/**
 * What `change_file` did.
 */
export interface ChangeFileResult {
  /**
   * The generation of the new content, see [`OpenFileResult::generation`].
   */
  generation?: number;
}
export interface GetFileContentParams {
  /**
   * The content to read, see [`OpenFileResult::generation`]. If the file has another one, the request fails with `DocumentChanged`. `None` reads the content the file has.
   */
  generation?: number;
  path: PgLSPath;
  project_key: ProjectKey;
}
export interface IsPathIgnoredParams {
  pgls_path: PgLSPath;
  project_key: ProjectKey;
}
export interface ExecuteStatementParams {
  path: PgLSPath;
  project_key: ProjectKey;
  statement_id: StatementId;
}
/**
 * The outcome of executing a statement.

A statement that returns rows (`select`, `values`, `returning`, `show`, `explain`, ...) fills `columns` and `rows`. Any other statement sets `rows_affected` instead.
 */
export interface ExecuteStatementResult {
  /**
   * The names of the returned columns.
   */
  columns?: string[];
  /**
   * Why Postgres rejected the statement, if it did.
   */
  error?: ExecuteStatementError;
  /**
   * A short summary for the user.
   */
  message: string;
  /**
   * The notices and warnings Postgres sent, e.g. for `raise notice`, as `NOTICE: message`. `message` ends with them as well.
   */
  notices: string[];
  /**
   * The returned rows, at most [`EXECUTE_STATEMENT_MAX_ROWS`]. Each value is in its Postgres text representation, as `psql` shows it, and `null` for SQL `NULL`.
   */
  rows?: (string | null)[][];
  /**
   * The number of rows affected, for a statement that returns no rows.
   */
  rowsAffected?: number;
  /**
   * Whether the statement returned more rows than `rows` holds.
   */
  truncated?: boolean;
  /**
   * Whether a value in `rows` was cut to [`EXECUTE_STATEMENT_MAX_VALUE_SIZE`] bytes.
   */
  truncatedValues: boolean;
}
/**
 * An error that Postgres raised while executing a statement.
 */
export interface ExecuteStatementError {
  /**
   * The SQLSTATE error code, e.g. `22012`.
   */
  code: string;
  detail?: string;
  hint?: string;
  /**
   * The primary error message, e.g. `division by zero`.
   */
  message: string;
  /**
   * The offset of the error in the document, if Postgres reported a position.
   */
  position?: TextSize;
}
export interface InvalidateSchemaCacheParams {
  scope: SchemaCacheScope;
}
/**
 * The schemas that `invalidate_schema_cache` clears.
 */
export type SchemaCacheScope = "connections" | "all";
export type Configuration = PartialConfiguration;
export interface Workspace {
  pullFileDiagnostics(params: PullFileDiagnosticsParams): Promise<PullDiagnosticsResult>;
  pullFileFormatting(params: PullFileFormattingParams): Promise<PullFormattingResult>;
  pullDbDiagnostics(params: PullDatabaseDiagnosticsParams): Promise<PullDiagnosticsResult>;
  checkDatabaseConnection(
    params: CheckDatabaseConnectionParams,
  ): Promise<CheckDatabaseConnectionResult>;
  pullCodeActions(params: CodeActionsParams): Promise<CodeActionsResult>;
  fixFile(params: FixFileParams): Promise<FixFileResult>;
  getCompletions(params: GetCompletionsParams): Promise<CompletionsResult>;
  onHover(params: OnHoverParams): Promise<OnHoverResult>;
  goToDefinition(params: GoToDefinitionParams): Promise<GoToDefinitionResult>;
  findReferences(params: FindReferencesParams): Promise<FindReferencesResult>;
  pullInlayHints(params: PullInlayHintsParams): Promise<PullInlayHintsResult>;
  pullSemanticTokens(params: PullSemanticTokensParams): Promise<PullSemanticTokensResult>;
  registerProjectFolder(params: RegisterProjectFolderParams): Promise<ProjectKey>;
  findProject(params: FindProjectParams): Promise<Nullable_ProjectKey>;
  unregisterProjectFolder(params: UnregisterProjectFolderParams): Promise<void>;
  updateSettings(params: UpdateSettingsParams): Promise<void>;
  updateNestedSettings(params: UpdateNestedSettingsParams): Promise<UpdateNestedSettingsResult>;
  openFile(params: OpenFileParams): Promise<OpenFileResult>;
  closeFile(params: CloseFileParams): Promise<void>;
  changeFile(params: ChangeFileParams): Promise<ChangeFileResult>;
  getFileContent(params: GetFileContentParams): Promise<string>;
  isPathIgnored(params: IsPathIgnoredParams): Promise<boolean>;
  executeStatement(params: ExecuteStatementParams): Promise<ExecuteStatementResult>;
  cancelStatementExecution(params: ExecuteStatementParams): Promise<void>;
  invalidateSchemaCache(params: InvalidateSchemaCacheParams): Promise<void>;
  destroy(): void;
}
export function createWorkspace(transport: Transport): Workspace {
  return {
    pullFileDiagnostics(params) {
      return transport.request("pgls/pull_file_diagnostics", params);
    },
    pullFileFormatting(params) {
      return transport.request("pgls/pull_file_formatting", params);
    },
    pullDbDiagnostics(params) {
      return transport.request("pgls/pull_db_diagnostics", params);
    },
    checkDatabaseConnection(params) {
      return transport.request("pgls/check_database_connection", params);
    },
    pullCodeActions(params) {
      return transport.request("pgls/pull_code_actions", params);
    },
    fixFile(params) {
      return transport.request("pgls/fix_file", params);
    },
    getCompletions(params) {
      return transport.request("pgls/get_completions", params);
    },
    onHover(params) {
      return transport.request("pgls/on_hover", params);
    },
    goToDefinition(params) {
      return transport.request("pgls/go_to_definition", params);
    },
    findReferences(params) {
      return transport.request("pgls/find_references", params);
    },
    pullInlayHints(params) {
      return transport.request("pgls/pull_inlay_hints", params);
    },
    pullSemanticTokens(params) {
      return transport.request("pgls/pull_semantic_tokens", params);
    },
    registerProjectFolder(params) {
      return transport.request("pgls/register_project_folder", params);
    },
    findProject(params) {
      return transport.request("pgls/find_project", params);
    },
    unregisterProjectFolder(params) {
      return transport.request("pgls/unregister_project_folder", params);
    },
    updateSettings(params) {
      return transport.request("pgls/update_settings", params);
    },
    updateNestedSettings(params) {
      return transport.request("pgls/update_nested_settings", params);
    },
    openFile(params) {
      return transport.request("pgls/open_file", params);
    },
    closeFile(params) {
      return transport.request("pgls/close_file", params);
    },
    changeFile(params) {
      return transport.request("pgls/change_file", params);
    },
    getFileContent(params) {
      return transport.request("pgls/get_file_content", params);
    },
    isPathIgnored(params) {
      return transport.request("pgls/is_path_ignored", params);
    },
    executeStatement(params) {
      return transport.request("pgls/execute_statement", params);
    },
    cancelStatementExecution(params) {
      return transport.request("pgls/cancel_statement_execution", params);
    },
    invalidateSchemaCache(params) {
      return transport.request("pgls/invalidate_schema_cache", params);
    },
    destroy() {
      transport.destroy();
    },
  };
}
