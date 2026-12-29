use std::fmt::Write;

use pgls_catalog::{Schema, Snapshot};
use pgls_treesitter::TreesitterContext;

use crate::{contextual_priority::ContextualPriority, to_markdown::ToHoverMarkdown};

/// A schema to hover, with the size of its relations as `pg_size_pretty` writes it, if it is
/// known. The snapshot has no sizes, see [`crate::RelationSizes`].
#[derive(Debug)]
pub(crate) struct SchemaWithSize<'a> {
    pub(crate) schema: &'a Schema,
    pub(crate) size: Option<String>,
}

impl ToHoverMarkdown for SchemaWithSize<'_> {
    fn hover_headline<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<(), std::fmt::Error> {
        write!(
            writer,
            "`{}` - owned by {}",
            self.schema.name, self.schema.owner
        )?;

        Ok(())
    }

    fn hover_body<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        if let Some(comment) = &self.schema.comment {
            write!(writer, "Comment: '{comment}'")?;
            writeln!(writer)?;
            writeln!(writer)?;
        }

        if !self.schema.allowed_creators.is_empty() {
            write!(writer, "CREATE privileges:")?;
            writeln!(writer)?;

            for creator in &self.schema.allowed_creators {
                write!(writer, "- {creator}")?;
                writeln!(writer)?;
            }

            writeln!(writer)?;
        }

        if !self.schema.allowed_users.is_empty() {
            write!(writer, "USAGE privileges:")?;
            writeln!(writer)?;

            for user in &self.schema.allowed_users {
                write!(writer, "- {user}")?;
                writeln!(writer)?;
            }

            writeln!(writer)?;
        }

        Ok(true)
    }

    fn hover_footer<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        writeln!(writer)?;
        if let Some(size) = &self.size {
            write!(writer, "~{size}, ")?;
        }
        write!(
            writer,
            "{} tables, {} views, {} functions",
            self.schema.table_count, self.schema.view_count, self.schema.function_count,
        )?;
        Ok(true)
    }
}

impl ContextualPriority for Schema {
    // there are no schemas with duplicate names.
    fn relevance_score(&self, _ctx: &TreesitterContext) -> f32 {
        0.0
    }
}
