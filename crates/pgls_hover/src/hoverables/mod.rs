use pgls_catalog::Snapshot;

use crate::{contextual_priority::ContextualPriority, to_markdown::ToHoverMarkdown};

mod column;
mod derived_column;
mod function;
mod postgres_type;
mod role;
mod schema;
mod table;
mod variable;

mod test_helper;

pub(crate) use derived_column::DerivedColumn;
pub(crate) use schema::SchemaWithSize;
pub(crate) use table::TableWithSize;
pub(crate) use variable::Variable;

/// Mapper type that will be used for filtering and turning data to markdown.
#[derive(Debug)]
pub(crate) enum Hoverable<'a> {
    Table(TableWithSize<'a>),
    Column(&'a pgls_catalog::Column),
    Function(&'a pgls_catalog::Function),
    Role(&'a pgls_catalog::Role),
    Schema(SchemaWithSize<'a>),
    PostgresType(&'a pgls_catalog::PostgresType),
    DerivedColumn(DerivedColumn),
    Variable(Variable),
}

impl<'a> From<&'a pgls_catalog::Schema> for Hoverable<'a> {
    fn from(value: &'a pgls_catalog::Schema) -> Self {
        Hoverable::Schema(SchemaWithSize {
            schema: value,
            size: None,
        })
    }
}

impl<'a> From<&'a pgls_catalog::Table> for Hoverable<'a> {
    fn from(value: &'a pgls_catalog::Table) -> Self {
        Hoverable::Table(TableWithSize {
            table: value,
            bytes: None,
        })
    }
}

impl<'a> From<&'a pgls_catalog::Column> for Hoverable<'a> {
    fn from(value: &'a pgls_catalog::Column) -> Self {
        Hoverable::Column(value)
    }
}

impl<'a> From<&'a pgls_catalog::Function> for Hoverable<'a> {
    fn from(value: &'a pgls_catalog::Function) -> Self {
        Hoverable::Function(value)
    }
}

impl<'a> From<&'a pgls_catalog::Role> for Hoverable<'a> {
    fn from(value: &'a pgls_catalog::Role) -> Self {
        Hoverable::Role(value)
    }
}

impl<'a> From<&'a pgls_catalog::PostgresType> for Hoverable<'a> {
    fn from(value: &'a pgls_catalog::PostgresType) -> Self {
        Hoverable::PostgresType(value)
    }
}

impl Hoverable<'_> {
    /// The schema of the object, `""` if it has none, and its name, for a column that of its table.
    pub(crate) fn schema_and_name(&self) -> (&str, &str) {
        match self {
            Hoverable::Table(table) => (&table.table.schema, &table.table.name),
            Hoverable::Column(column) => (&column.schema_name, &column.table_name),
            Hoverable::Function(function) => (&function.schema, &function.name),
            Hoverable::PostgresType(type_) => (&type_.schema, &type_.name),
            Hoverable::Role(role) => ("", &role.name),
            Hoverable::Schema(schema) => ("", &schema.schema.name),
            Hoverable::DerivedColumn(_) | Hoverable::Variable(_) => ("", ""),
        }
    }

    /// Looks up the size of a table or schema in `sizes`, if `lookups_left` allows another
    /// lookup, and counts it.
    pub(crate) fn with_size(
        mut self,
        sizes: &dyn crate::RelationSizes,
        lookups_left: &mut usize,
    ) -> Self {
        let wants_size = matches!(
            self,
            Hoverable::Table(TableWithSize { bytes: None, .. })
                | Hoverable::Schema(SchemaWithSize { size: None, .. })
        );
        if !wants_size {
            return self;
        }
        if *lookups_left == 0 {
            tracing::debug!(
                "not looking up more than {} sizes for one hover",
                crate::HOVER_SIZE_LOOKUPS_MAX
            );
            return self;
        }
        *lookups_left -= 1;
        match &mut self {
            Hoverable::Table(table) => table.bytes = sizes.table_bytes(table.table),
            Hoverable::Schema(schema) => schema.size = sizes.schema_size(schema.schema),
            _ => {}
        }
        self
    }
}

impl ContextualPriority for Hoverable<'_> {
    fn relevance_score(&self, ctx: &pgls_treesitter::TreesitterContext) -> f32 {
        match self {
            Hoverable::Table(table) => table.table.relevance_score(ctx),
            Hoverable::Column(column) => column.relevance_score(ctx),
            Hoverable::Function(function) => function.relevance_score(ctx),
            Hoverable::Role(role) => role.relevance_score(ctx),
            Hoverable::Schema(schema) => schema.schema.relevance_score(ctx),
            Hoverable::PostgresType(type_) => type_.relevance_score(ctx),
            Hoverable::DerivedColumn(column) => column.relevance_score(ctx),
            Hoverable::Variable(variable) => variable.relevance_score(ctx),
        }
    }
}

impl ToHoverMarkdown for Hoverable<'_> {
    fn hover_headline<W: std::fmt::Write>(
        &self,
        writer: &mut W,
        snapshot: &Snapshot,
    ) -> Result<(), std::fmt::Error> {
        match self {
            Hoverable::Table(table) => ToHoverMarkdown::hover_headline(table, writer, snapshot),
            Hoverable::Column(column) => ToHoverMarkdown::hover_headline(*column, writer, snapshot),
            Hoverable::Function(function) => {
                ToHoverMarkdown::hover_headline(*function, writer, snapshot)
            }
            Hoverable::Role(role) => ToHoverMarkdown::hover_headline(*role, writer, snapshot),
            Hoverable::Schema(schema) => ToHoverMarkdown::hover_headline(schema, writer, snapshot),
            Hoverable::PostgresType(type_) => {
                ToHoverMarkdown::hover_headline(*type_, writer, snapshot)
            }
            Hoverable::DerivedColumn(column) => {
                ToHoverMarkdown::hover_headline(column, writer, snapshot)
            }
            Hoverable::Variable(variable) => {
                ToHoverMarkdown::hover_headline(variable, writer, snapshot)
            }
        }
    }

    fn hover_body<W: std::fmt::Write>(
        &self,
        writer: &mut W,
        snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        match self {
            Hoverable::Table(table) => ToHoverMarkdown::hover_body(table, writer, snapshot),
            Hoverable::Column(column) => ToHoverMarkdown::hover_body(*column, writer, snapshot),
            Hoverable::Function(function) => {
                ToHoverMarkdown::hover_body(*function, writer, snapshot)
            }
            Hoverable::Role(role) => ToHoverMarkdown::hover_body(*role, writer, snapshot),
            Hoverable::Schema(schema) => ToHoverMarkdown::hover_body(schema, writer, snapshot),
            Hoverable::PostgresType(type_) => ToHoverMarkdown::hover_body(*type_, writer, snapshot),
            Hoverable::DerivedColumn(column) => {
                ToHoverMarkdown::hover_body(column, writer, snapshot)
            }
            Hoverable::Variable(variable) => {
                ToHoverMarkdown::hover_body(variable, writer, snapshot)
            }
        }
    }

    fn hover_footer<W: std::fmt::Write>(
        &self,
        writer: &mut W,
        snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        match self {
            Hoverable::Table(table) => ToHoverMarkdown::hover_footer(table, writer, snapshot),
            Hoverable::Column(column) => ToHoverMarkdown::hover_footer(*column, writer, snapshot),
            Hoverable::Function(function) => {
                ToHoverMarkdown::hover_footer(*function, writer, snapshot)
            }
            Hoverable::Role(role) => ToHoverMarkdown::hover_footer(*role, writer, snapshot),
            Hoverable::Schema(schema) => ToHoverMarkdown::hover_footer(schema, writer, snapshot),
            Hoverable::PostgresType(type_) => {
                ToHoverMarkdown::hover_footer(*type_, writer, snapshot)
            }
            Hoverable::DerivedColumn(column) => {
                ToHoverMarkdown::hover_footer(column, writer, snapshot)
            }
            Hoverable::Variable(variable) => {
                ToHoverMarkdown::hover_footer(variable, writer, snapshot)
            }
        }
    }

    fn body_markdown_type(&self) -> &'static str {
        match self {
            Hoverable::Table(table) => table.body_markdown_type(),
            Hoverable::Column(column) => column.body_markdown_type(),
            Hoverable::Function(function) => function.body_markdown_type(),
            Hoverable::Role(role) => role.body_markdown_type(),
            Hoverable::Schema(schema) => schema.body_markdown_type(),
            Hoverable::PostgresType(type_) => type_.body_markdown_type(),
            Hoverable::DerivedColumn(column) => column.body_markdown_type(),
            Hoverable::Variable(variable) => variable.body_markdown_type(),
        }
    }

    fn footer_markdown_type(&self) -> &'static str {
        match self {
            Hoverable::Table(table) => table.footer_markdown_type(),
            Hoverable::Column(column) => column.footer_markdown_type(),
            Hoverable::Function(function) => function.footer_markdown_type(),
            Hoverable::Role(role) => role.footer_markdown_type(),
            Hoverable::Schema(schema) => schema.footer_markdown_type(),
            Hoverable::PostgresType(type_) => type_.footer_markdown_type(),
            Hoverable::DerivedColumn(column) => column.footer_markdown_type(),
            Hoverable::Variable(variable) => variable.footer_markdown_type(),
        }
    }
}
