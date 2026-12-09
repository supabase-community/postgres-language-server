# Formatting Declarative Schemas

Tools that generate SQL, like the Supabase CLI with [pg-delta](<https://github.com/supabase/pg-toolbelt>), print just enough formatting to keep their output readable. They don't format the SQL you write by hand, and they keep your function bodies as written. Run the formatter after each generation to give the generated and the handwritten SQL the same style, the same way you would run Prettier on a generated JSON file before committing it.

## Supabase declarative schemas

The Supabase CLI writes your schema to `supabase/schemas/` (or the directory set by `experimental.pgdelta.declarative_schema_path`) and the migrations to `supabase/migrations/`. Format both after any command that writes them, such as `supabase db schema declarative generate`, `supabase db schema declarative sync`, or `supabase db pull --declarative`:

```
supabase db schema declarative sync
postgres-language-server format supabase/schemas supabase/migrations --write
```

The first run also formats the migrations you already have. Once they are formatted, each run only changes the files that were just generated. To leave existing migrations as they are, pass the new migration file instead of the `supabase/migrations` directory.

pg-delta loads the schema files through Postgres, so formatting doesn't change the diff, with one exception: Postgres stores the body of a `language sql` or `language plpgsql` function written as a string as it was written, and the formatter reformats these bodies by default. Set `skipFnBodies` to keep function bodies as written, so that a formatted schema still syncs without changes:

```
{
  "format": {
    "skipFnBodies": true
  }
}
```

Bodies written with `begin atomic` are stored as a parsed tree and are not affected.

## Checking formatting in CI

Run `postgres-language-server format supabase/schemas supabase/migrations` without `--write` in CI to catch a schema or migration that was generated but not formatted. See [Continuous Integration](<https://pg-language-server.com/main/guides/continuous_integration/#checking-formatting>).
