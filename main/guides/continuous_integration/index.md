# Continuous Integration

Running the Postgres Language Server in a CI environment can boost your team's confidence by linting your schema changes and catching errors early.

## GitHub Actions

We provide a first-party [GitHub Action](<https://github.com/supabase-community/postgres-language-server-cli-action>) to set up the CLI in your runner. Here's what a simple workflow might look like:

```
jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: supabase-community/postgres-language-server-cli-action@main
        with:
          version: latest
      - run: postgres-language-server check --disable-db --schema-file schema.json sql/
```

`schema.json` is the schema of your database, which you export once and commit:

```
postgres-language-server schema-export --connection-string <url> --output schema.json
```

With it, `check` runs the [type checks](<https://pg-language-server.com/main/features/type_checking/index.md>) and the other rules that need the schema without database credentials, and its results don't depend on a database. Export it again after a migration changes the schema. `--disable-db` keeps `check` from connecting to a database that is configured, for example through `DATABASE_URL`, which would take precedence over the schema file, and fail the job when it cannot be reached (see [Connection failures](<https://pg-language-server.com/main/guides/configure_database/#connection-failures>)). Without `--schema-file`, `--disable-db` runs only the checks that do not need the schema.

To check against a live database instead, set up Postgres in the job:

```
jobs:
  lint:
    runs-on: ubuntu-latest
    services:
      postgres:
        image: postgres:latest
        env:
          POSTGRES_USER: postgres
          POSTGRES_PASSWORD: postgres
          POSTGRES_DB: postgres
        ports:
          - 5432:5432
    steps:
      - uses: actions/checkout@v4
      - uses: supabase-community/postgres-language-server-cli-action@main
        with:
          version: latest
      - run: postgres-language-server check sql/
```

## Checking formatting

Without `--write`, `format` fails the job if a file is not formatted (see [check mode](<https://pg-language-server.com/main/features/formatting/#check-mode>)):

```
jobs:
  format:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: supabase-community/postgres-language-server-cli-action@main
        with:
          version: latest
      - run: postgres-language-server format sql/
```

## Checking migrations

A common use-case is to check your migration files. Check out [the dedicated guide](<https://pg-language-server.com/main/guides/checking_migrations/index.md>) for details.
