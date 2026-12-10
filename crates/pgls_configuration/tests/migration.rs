#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::path::Path;

use pgls_configuration::{ConfigurationMigration, PartialConfiguration};

/// Each configuration file in `tests/migration`, rewritten, with the notes of the rewrite. The
/// rewrite loads, and rewriting it again changes nothing.
#[test]
fn migrates_the_fixtures() {
    let mut fixtures: Vec<_> = std::fs::read_dir("tests/migration")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonc")
        })
        .collect();
    fixtures.sort();
    assert!(!fixtures.is_empty());
    for fixture in fixtures {
        let name = fixture.file_stem().unwrap().to_str().unwrap().to_string();
        let content = std::fs::read_to_string(&fixture).unwrap();
        let migration = ConfigurationMigration::new(&content).unwrap();
        assert_loads(&fixture, &migration.content);

        let again = ConfigurationMigration::new(&migration.content).unwrap();
        assert_eq!(again.content, migration.content, "{name} changes again");
        assert!(again.notes.is_empty(), "{name}: {:?}", again.notes);

        let mut snapshot = migration.content;
        for note in &migration.notes {
            snapshot.push_str(&format!("\n# {note}"));
        }
        insta::assert_snapshot!(name, snapshot);
    }
}

#[test]
fn fails_on_text_that_is_not_jsonc() {
    for content in ["{ \"a\": }", "{ \"a\": 1", "/* {}", "{} {}", "{ \"a\" 1 }"] {
        assert!(ConfigurationMigration::new(content).is_err(), "{content}");
    }
}

fn assert_loads(fixture: &Path, content: &str) {
    let mut json = content.to_string();
    json_strip_comments::strip(&mut json).unwrap();
    if let Err(error) = serde_json::from_str::<PartialConfiguration>(&json) {
        panic!(
            "{} doesn't load after the rewrite: {error}\n{content}",
            fixture.display()
        );
    }
}
