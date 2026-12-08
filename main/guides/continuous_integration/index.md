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
      - run: postgres-language-server check --disable-db sql/
```

`--disable-db` runs the checks that do not need a database. Without it, `check` fails when a database is configured but cannot be reached (see [Connection failures](<https://pg-language-server.com/main/guides/configure_database/#connection-failures>)).

You likely want to setup Postgres to enable more advanced checks:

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
