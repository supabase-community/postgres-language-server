//! Checks that every field and enum value of the parse tree is set by a statement whose round trip
//! is checked, or is listed in `field_coverage_gaps.txt` with the reason it isn't. The round trip
//! compares the AST, so the printer keeps every field that one of these statements sets. A field
//! that none sets is one the printer may drop unnoticed, like `OVERRIDING` in a `MERGE` insert
//! before a fixture had it. The list is exact: the test fails when a gap appears, for example with
//! a new libpg_query version, and when a statement fills one, so that it's removed from the list.
//!
//! The statements are those of `postgres_regress.rs` and the fixtures of `tests.rs`, which check
//! that every one of them round-trips. Only their parse trees are walked here.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

mod common;

use std::collections::BTreeSet;
use std::path::Path;

use prost_reflect::{
    DescriptorPool, DynamicMessage, Kind, MessageDescriptor, ReflectMessage, Value,
};
use rayon::prelude::*;

/// Messages, fields and enum values that no statement sets, with the reason, one per line:
/// `Message`, `Message.field`, `Enum` or `Enum.VALUE`. `#` starts a comment.
const GAPS: &str = include_str!("field_coverage_gaps.txt");

#[test]
fn every_field_is_set_by_a_statement_that_round_trips() {
    let pool = descriptor_pool();
    let parse_result = pool
        .get_message_by_name("pg_query.ParseResult")
        .expect("ParseResult");
    let coverage = round_tripped_sql()
        .par_iter()
        .fold(Coverage::default, |mut coverage, sql| {
            // `postgres_regress.rs` skips the rejected statements that don't parse.
            if let Ok(parsed) = pgls_query::parse(sql) {
                let mut tree = DynamicMessage::new(parse_result.clone());
                tree.transcode_from(&parsed.protobuf).expect("transcode");
                coverage.add(tree);
            }
            coverage
        })
        .reduce(Coverage::default, Coverage::union);
    assert!(!coverage.messages.is_empty(), "no statements to walk");

    let gaps = coverage.gaps(&parse_result);
    let listed = GAPS
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    let unlisted = gaps.difference(&listed).collect::<Vec<_>>();
    let filled = listed.difference(&gaps).collect::<Vec<_>>();
    assert!(
        unlisted.is_empty() && filled.is_empty(),
        "no statement sets these; add a fixture that does, or list them with a reason in \
         tests/field_coverage_gaps.txt:\n{unlisted:#?}\n\
         a statement sets these now; remove them from tests/field_coverage_gaps.txt:\n{filled:#?}"
    );
}

/// The distinct statements of the regression suite, one at a time, and the fixture files, whole.
fn round_tripped_sql() -> Vec<String> {
    let mut sql = common::regress_files()
        .into_iter()
        .flat_map(|(_, file)| {
            file.statements
                .iter()
                .map(|statement| file.sql(statement).to_owned())
                .collect::<Vec<_>>()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    for dir in ["single", "multi"] {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(dir);
        for entry in std::fs::read_dir(&dir).expect("read the fixtures") {
            let path = entry.expect("fixture").path();
            if path.extension().is_some_and(|x| x == "sql") {
                sql.push(std::fs::read_to_string(&path).expect("read a fixture"));
            }
        }
    }
    sql
}

/// The descriptors of the parse tree, from the `pg_query.proto` that `pgls_query` is built from.
fn descriptor_pool() -> DescriptorPool {
    let include =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../pgls_query/vendor/libpg_query/protobuf");
    let files = protox::compile(["pg_query.proto"], [include]).expect("compile pg_query.proto");
    DescriptorPool::from_file_descriptor_set(files).expect("descriptor pool")
}

/// What the walked parse trees set, by full name: messages, `Message.field` and `Enum.VALUE`.
#[derive(Default)]
struct Coverage {
    messages: BTreeSet<String>,
    fields: BTreeSet<String>,
    enum_values: BTreeSet<String>,
}

impl Coverage {
    /// Records the messages, set fields and enum values of a tree, with a loop since a tree is as
    /// deep as the statement.
    fn add(&mut self, root: DynamicMessage) {
        let mut stack = vec![Value::Message(root)];
        while let Some(value) = stack.pop() {
            match value {
                Value::Message(mut message) => {
                    let descriptor = message.descriptor();
                    self.messages.insert(descriptor.name().to_owned());
                    // Proto3 iterates only the fields that differ from their default.
                    for (field, value) in message.take_fields() {
                        self.fields
                            .insert(format!("{}.{}", descriptor.name(), field.name()));
                        if let Kind::Enum(enumeration) = field.kind() {
                            let numbers = match &value {
                                Value::EnumNumber(number) => vec![*number],
                                Value::List(values) => {
                                    values.iter().filter_map(Value::as_enum_number).collect()
                                }
                                _ => Vec::new(),
                            };
                            for number in numbers {
                                if let Some(variant) = enumeration.get_value(number) {
                                    self.enum_values.insert(format!(
                                        "{}.{}",
                                        enumeration.name(),
                                        variant.name()
                                    ));
                                }
                            }
                        }
                        stack.push(value);
                    }
                }
                Value::List(values) => stack.extend(values),
                _ => {}
            }
        }
    }

    /// Both coverages together.
    fn union(mut self, other: Self) -> Self {
        self.messages.extend(other.messages);
        self.fields.extend(other.fields);
        self.enum_values.extend(other.enum_values);
        self
    }

    /// What a parse tree can hold and no walked tree set: the messages reachable from `root`, the
    /// fields of the reached ones and the enum values of their fields, without each enum's
    /// `UNDEFINED` (value 0), the default that no field iterates. An unreached message stands for its fields, an
    /// enum with no value set for its values. The fields of `Node` are the node types, so a node
    /// type is reached when its message is.
    fn gaps(&self, root: &MessageDescriptor) -> BTreeSet<String> {
        let mut gaps = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut enums = BTreeSet::new();
        let mut stack = vec![root.clone()];
        while let Some(message) = stack.pop() {
            if !seen.insert(message.full_name().to_owned()) {
                continue;
            }
            let reached = self.messages.contains(message.name());
            if !reached {
                gaps.insert(message.name().to_owned());
            }
            for field in message.fields() {
                let name = format!("{}.{}", message.name(), field.name());
                if reached && message.name() != "Node" && !self.fields.contains(&name) {
                    gaps.insert(name);
                }
                match field.kind() {
                    Kind::Message(child) => stack.push(child),
                    Kind::Enum(enumeration) => {
                        enums.insert(enumeration.full_name().to_owned());
                    }
                    _ => {}
                }
            }
        }
        let pool = root.parent_pool();
        for name in enums {
            let enumeration = pool.get_enum_by_name(&name).expect("enum");
            let values = enumeration
                .values()
                .filter(|value| value.number() != 0)
                .map(|value| format!("{}.{}", enumeration.name(), value.name()))
                .collect::<Vec<_>>();
            if values.iter().any(|value| self.enum_values.contains(value)) {
                gaps.extend(
                    values
                        .into_iter()
                        .filter(|value| !self.enum_values.contains(value)),
                );
            } else {
                gaps.insert(enumeration.name().to_owned());
            }
        }
        gaps
    }
}
