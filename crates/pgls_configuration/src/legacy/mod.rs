//! The configuration files of the releases before 1.0, as far as `postgres-language-server
//! migrate` reads them: the settings of [`RemovedSetting`] and the `$schema` of the removed npm
//! package. The rewrite edits the text, so that comments and formatting stay.

mod jsonc;
mod safety;

use jsonc::{Jsonc, Member};
use pgls_env::PGLS_WEBSITE;
use pgls_text_edit::RangeEdit;
use pgls_text_size::TextSize;
use safety::LegacySafetyRules;

use crate::removed::{RemovedSetting, SettingMigration};

/// The schema in the npm package that 1.0 removed, and the one that replaces it.
const REMOVED_PACKAGE_SCHEMA: &str = "@postgrestools/postgrestools/schema.json";
const PACKAGE_SCHEMA: &str = "@postgres-language-server/cli/schema.json";
/// The website before the rename, which `$schema` URLs pointed to.
const REMOVED_WEBSITE: &str = "https://pgtools.dev";

/// A configuration file with the settings that 1.0 removed rewritten to their replacements.
#[derive(Debug)]
pub struct ConfigurationMigration {
    /// The rewritten content, equal to the original if it uses no removed setting.
    pub content: String,
    /// What the user has to know about the rewrite, like the rules that replace a removed
    /// setting.
    pub notes: Vec<String>,
}

impl ConfigurationMigration {
    /// Rewrites the removed settings of `content`, the content of a configuration file. Rewriting
    /// the result changes nothing. Fails if `content` isn't JSONC.
    ///
    /// Cost: a parse of the file per removed setting it uses, and two more; a configuration file
    /// is a few KB.
    pub fn new(content: &str) -> Result<Self, String> {
        // Fails early for a file that isn't JSONC.
        Jsonc::parse(content)?;
        let mut migration = Self {
            content: content.to_string(),
            notes: Vec::new(),
        };
        for setting in RemovedSetting::ALL {
            migration.migrate_setting(setting)?;
        }
        migration.migrate_schema()?;
        Ok(migration)
    }

    fn migrate_setting(&mut self, setting: &RemovedSetting) -> Result<(), String> {
        let content = self.content.clone();
        let jsonc = Jsonc::parse(&content)?;
        let Some(member) = jsonc.member_at(setting.path) else {
            return Ok(());
        };
        let name = setting.path.join(".");
        match setting.migration {
            SettingMigration::Delete => {
                self.notes
                    .push(format!("Removed `{name}`: {}", setting.replacement));
                self.apply(jsonc.delete(member))
            }
            SettingMigration::Move(to) => self.move_member(&jsonc, member, &name, to),
            SettingMigration::SafetyRules => {
                self.apply(LegacySafetyRules::new(&jsonc, member).edits())
            }
        }
    }

    /// Moves `member` to the path `to`, creating the objects on the way, unless `to` is set
    /// already: then the member is deleted, and `to` stays as it is.
    fn move_member(
        &mut self,
        jsonc: &Jsonc,
        member: &Member,
        name: &str,
        to: &[&str],
    ) -> Result<(), String> {
        let Some((key, parents)) = to.split_last() else {
            return Ok(());
        };
        if jsonc.member_at(to).is_some() {
            self.notes.push(format!(
                "Removed `{name}`, since `{}` is set and applies.",
                to.join(".")
            ));
            return self.apply(jsonc.delete_with_emptied_object(member));
        }
        if jsonc.object_at(parents).map(|object| object.id) == Some(member.object) {
            return self.apply(vec![Jsonc::rename(member, key)]);
        }

        let indent = jsonc
            .indent(member.key_range.start())
            .unwrap_or_default()
            .to_string();
        // The nearest object on the path that exists, and the keys to create below it.
        let Some((existing, created)) = (0..=parents.len())
            .rev()
            .filter_map(|depth| parents.split_at_checked(depth))
            .find(|(existing, _)| jsonc.object_at(existing).is_some())
        else {
            return Ok(());
        };
        let mut text = format!("{}: {}", Jsonc::quote(key), jsonc.value_text(member.value));
        for created in created.iter().rev() {
            text = format!("{}: {{ {text} }}", Jsonc::quote(created));
        }
        // Delete first and insert into the rewritten text, so that the edits can't overlap.
        self.apply(jsonc.delete_with_emptied_object(member))?;
        let content = self.content.clone();
        let jsonc = Jsonc::parse(&content)?;
        let Some(object) = jsonc.object_at(existing) else {
            return Ok(());
        };
        self.apply(jsonc.insert(object, &text, &indent))
    }

    /// Rewrites the `$schema` of the removed npm package and of the website before the rename.
    fn migrate_schema(&mut self) -> Result<(), String> {
        let content = self.content.clone();
        let jsonc = Jsonc::parse(&content)?;
        let Some(member) = jsonc.member_at(&["$schema"]) else {
            return Ok(());
        };
        let value = member.value;
        let Some(schema) = jsonc.string(value) else {
            return Ok(());
        };
        let mut migrated = schema.replace(REMOVED_PACKAGE_SCHEMA, PACKAGE_SCHEMA);
        if let Some(path) = migrated.strip_prefix(REMOVED_WEBSITE) {
            migrated = format!("{PGLS_WEBSITE}{path}");
        }
        if migrated == schema {
            return Ok(());
        }
        self.apply(vec![RangeEdit::new(value.range, Jsonc::quote(&migrated))])
    }

    /// Applies `edits` to the content.
    fn apply(&mut self, edits: Vec<RangeEdit>) -> Result<(), String> {
        self.content = Jsonc::apply_edits(&self.content, TextSize::from(0), edits)
            .ok_or_else(|| "The rewrite of the configuration overlaps itself.".to_string())?;
        Ok(())
    }
}
