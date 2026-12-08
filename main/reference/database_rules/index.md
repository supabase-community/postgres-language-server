# Database Linter Rules

Below is the list of database linting rules supported by the Postgres Language Server, divided by group. These rules analyze your live database schema to detect issues.

The rules come from [Splinter](<https://github.com/supabase/splinter>). [pglinter](<https://pg-language-server.com/main/features/database_linting/#pglinter>) adds more rules when enabled.

- ✅ The rule is part of the recommended preset.
- ⚡ The rule needs a Supabase database.

## Performance

Rules that detect potential performance issues in your database schema.

| Rule | Description |
| --- | --- |
| [authRlsInitplan](<https://pg-language-server.com/main/reference/database-rules/auth-rls-initplan/index.md>) ✅ ⚡ | Detects if calls to `current_setting()` and `auth.<function>()` in RLS policies are being unnecessarily re-evaluated for each row |
| [duplicateIndex](<https://pg-language-server.com/main/reference/database-rules/duplicate-index/index.md>) ✅ | Detects cases where two ore more identical indexes exist. |
| [multiplePermissivePolicies](<https://pg-language-server.com/main/reference/database-rules/multiple-permissive-policies/index.md>) ✅ | Detects if multiple permissive row level security policies are present on a table for the same `role` and `action` (e.g. insert). Multiple permissive policies are suboptimal for performance as each policy must be executed for every relevant query. |
| [noPrimaryKey](<https://pg-language-server.com/main/reference/database-rules/no-primary-key/index.md>) ✅ | Detects if a table does not have a primary key. Tables without a primary key can be inefficient to interact with at scale. |
| [tableBloat](<https://pg-language-server.com/main/reference/database-rules/table-bloat/index.md>) ✅ | Detects if a table has excess bloat and may benefit from maintenance operations like vacuum full or cluster. |
| [unindexedForeignKeys](<https://pg-language-server.com/main/reference/database-rules/unindexed-foreign-keys/index.md>) ✅ | Identifies foreign key constraints without a covering index, which can impact database performance. |
| [unusedIndex](<https://pg-language-server.com/main/reference/database-rules/unused-index/index.md>) ✅ | Detects if an index has never been used and may be a candidate for removal. |

## Security

Rules that detect potential security vulnerabilities in your database schema.

| Rule | Description |
| --- | --- |
| [authUsersExposed](<https://pg-language-server.com/main/reference/database-rules/auth-users-exposed/index.md>) ✅ ⚡ | Detects if auth.users is exposed to anon or authenticated roles via a view or materialized view in schemas exposed to PostgREST, potentially compromising user data security. |
| [extensionInPublic](<https://pg-language-server.com/main/reference/database-rules/extension-in-public/index.md>) ✅ | Detects extensions installed in the `public` schema. |
| [extensionVersionsOutdated](<https://pg-language-server.com/main/reference/database-rules/extension-versions-outdated/index.md>) ✅ | Detects extensions that are not using the default (recommended) version. |
| [fkeyToAuthUnique](<https://pg-language-server.com/main/reference/database-rules/fkey-to-auth-unique/index.md>) ✅ ⚡ | Detects user defined foreign keys to unique constraints in the auth schema. |
| [foreignTableInApi](<https://pg-language-server.com/main/reference/database-rules/foreign-table-in-api/index.md>) ✅ ⚡ | Detects foreign tables that are accessible over APIs. Foreign tables do not respect row level security policies. |
| [functionSearchPathMutable](<https://pg-language-server.com/main/reference/database-rules/function-search-path-mutable/index.md>) ✅ | Detects functions where the search\_path parameter is not set. |
| [insecureQueueExposedInApi](<https://pg-language-server.com/main/reference/database-rules/insecure-queue-exposed-in-api/index.md>) ✅ ⚡ | Detects cases where an insecure Queue is exposed over Data APIs |
| [materializedViewInApi](<https://pg-language-server.com/main/reference/database-rules/materialized-view-in-api/index.md>) ✅ ⚡ | Detects materialized views that are accessible over the Data APIs. |
| [policyExistsRlsDisabled](<https://pg-language-server.com/main/reference/database-rules/policy-exists-rls-disabled/index.md>) ✅ | Detects cases where row level security (RLS) policies have been created, but RLS has not been enabled for the underlying table. |
| [rlsDisabledInPublic](<https://pg-language-server.com/main/reference/database-rules/rls-disabled-in-public/index.md>) ✅ ⚡ | Detects cases where row level security (RLS) has not been enabled on tables in schemas exposed to PostgREST |
| [rlsEnabledNoPolicy](<https://pg-language-server.com/main/reference/database-rules/rls-enabled-no-policy/index.md>) ✅ | Detects cases where row level security (RLS) has been enabled on a table but no RLS policies have been created. |
| [rlsPolicyAlwaysTrue](<https://pg-language-server.com/main/reference/database-rules/rls-policy-always-true/index.md>) ✅ ⚡ | Detects RLS policies that use overly permissive expressions like USING (true) or WITH CHECK (true) for UPDATE, DELETE, or INSERT operations. SELECT policies with USING (true) are intentionally excluded as this pattern is often used deliberately for public read access. |
| [rlsReferencesUserMetadata](<https://pg-language-server.com/main/reference/database-rules/rls-references-user-metadata/index.md>) ✅ ⚡ | Detects when Supabase Auth user\_metadata is referenced insecurely in a row level security (RLS) policy. |
| [securityDefinerView](<https://pg-language-server.com/main/reference/database-rules/security-definer-view/index.md>) ✅ ⚡ | Detects views defined with the SECURITY DEFINER property. These views enforce Postgres permissions and row level security policies (RLS) of the view creator, rather than that of the querying user |
| [sensitiveColumnsExposed](<https://pg-language-server.com/main/reference/database-rules/sensitive-columns-exposed/index.md>) ✅ ⚡ | Detects tables exposed via API that contain columns with potentially sensitive data (PII, credentials, financial info) without RLS protection. |
| [unsupportedRegTypes](<https://pg-language-server.com/main/reference/database-rules/unsupported-reg-types/index.md>) ✅ | Identifies columns using unsupported reg\* types outside pg\_catalog schema, which prevents database upgrades using pg\_upgrade. |
