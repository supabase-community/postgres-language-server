use std::fmt::Write;

use pgls_catalog::Snapshot;
use pgls_query::protobuf::FunctionParameterMode;
use pgls_resolve::{FunctionContext, PlpgsqlLabelKind, PlpgsqlVariableKind};
use pgls_treesitter::TreesitterContext;

use crate::{contextual_priority::ContextualPriority, to_markdown::ToHoverMarkdown};

/// A parameter of the function whose body the statement is in, or a variable or label of a
/// PL/pgSQL function, which aren't in the snapshot.
#[derive(Debug)]
pub(crate) struct Variable {
    pub name: String,
    /// The type as declared, if it is known.
    pub type_name: Option<String>,
    pub kind: VariableKind,
    /// The name of the function.
    pub function: String,
}

#[derive(Debug)]
pub(crate) enum VariableKind {
    /// The parameter `$number`, passed as `mode`.
    Parameter {
        number: usize,
        mode: FunctionParameterMode,
    },
    Plpgsql {
        kind: PlpgsqlVariableKind,
        /// The line of the declaration, counted like Postgres does in the context of its errors,
        /// from the line of the opening `$$` of the body. `None` for the variables that
        /// PL/pgSQL declares itself.
        lineno: Option<i32>,
    },
    /// The label of a block or loop, or of the function's own block.
    Label {
        kind: PlpgsqlLabelKind,
        /// The line of the block or loop, counted like that of a variable.
        lineno: i32,
    },
}

impl Variable {
    /// The parameter at `index` of `function`.
    pub(crate) fn parameter(function: &FunctionContext, index: usize) -> Option<Self> {
        let param = function.params.get(index)?;
        let number = index + 1;
        Some(Self {
            name: param.name.clone().unwrap_or_else(|| format!("${number}")),
            type_name: Some(param.type_label()),
            kind: VariableKind::Parameter {
                number,
                mode: param.mode,
            },
            function: function.function_name.clone(),
        })
    }

    /// The PL/pgSQL variable at `index` of the names of `function`.
    pub(crate) fn plpgsql(function: &FunctionContext, index: usize) -> Option<Self> {
        let variable = function.plpgsql.as_ref()?.names.variables.get(index)?;
        // Without a declaration, a record is certainly one, like `NEW` or the record of a loop.
        // An array type of `pg_catalog` is named after its element, like `_text` of `TG_ARGV`.
        let type_name = variable
            .declared_type
            .clone()
            .or_else(|| {
                let name = variable.type_name.as_deref()?;
                Some(match name.strip_prefix('_') {
                    Some(element) => format!("{element}[]"),
                    None => name.to_owned(),
                })
            })
            .or_else(|| variable.record.then(|| "record".to_owned()));
        Some(Self {
            name: variable.name.clone(),
            type_name,
            kind: VariableKind::Plpgsql {
                kind: variable.kind,
                lineno: (variable.lineno > 0 && variable.kind != PlpgsqlVariableKind::Special)
                    .then_some(variable.lineno),
            },
            function: function.function_name.clone(),
        })
    }

    /// The PL/pgSQL label at `index` of the names of `function`.
    pub(crate) fn label(function: &FunctionContext, index: usize) -> Option<Self> {
        let label = function.plpgsql.as_ref()?.names.labels.get(index)?;
        // The label of a cursor's arguments is the cursor.
        if let PlpgsqlLabelKind::Cursor(cursor) = label.kind {
            return Self::plpgsql(function, cursor);
        }
        Some(Self {
            name: label.name.clone(),
            type_name: None,
            kind: VariableKind::Label {
                kind: label.kind,
                lineno: label.lineno,
            },
            function: function.function_name.clone(),
        })
    }
}

impl ToHoverMarkdown for Variable {
    fn hover_headline<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<(), std::fmt::Error> {
        write!(writer, "`{}`", self.name)
    }

    fn hover_body<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        let kind = match &self.kind {
            VariableKind::Label { kind, .. } => {
                let of = match kind {
                    PlpgsqlLabelKind::Loop => "a loop",
                    PlpgsqlLabelKind::Function => "the function's block",
                    PlpgsqlLabelKind::Block | PlpgsqlLabelKind::Cursor(_) => "a block",
                };
                writeln!(writer, "label of {of}")?;
                return Ok(true);
            }
            // The columns of `RETURNS TABLE` are `OUT` parameters in the body.
            VariableKind::Parameter { mode, .. } => match mode {
                FunctionParameterMode::FuncParamOut | FunctionParameterMode::FuncParamTable => {
                    "OUT parameter"
                }
                FunctionParameterMode::FuncParamInout => "INOUT parameter",
                FunctionParameterMode::FuncParamVariadic => "VARIADIC parameter",
                FunctionParameterMode::FuncParamIn
                | FunctionParameterMode::FuncParamDefault
                | FunctionParameterMode::Undefined => "parameter",
            },
            VariableKind::Plpgsql { kind, .. } => match kind {
                PlpgsqlVariableKind::Variable => "variable",
                PlpgsqlVariableKind::Constant => "constant",
                PlpgsqlVariableKind::Cursor => "cursor",
                PlpgsqlVariableKind::LoopVariable => "loop variable",
                PlpgsqlVariableKind::Special => "special variable",
            },
        };
        writeln!(
            writer,
            "{} - {kind}",
            self.type_name.as_deref().unwrap_or("unknown type")
        )?;
        Ok(true)
    }

    fn hover_footer<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        match &self.kind {
            VariableKind::Parameter { number, .. } => {
                writeln!(writer, "${number} of function {}", self.function)?;
            }
            VariableKind::Plpgsql {
                lineno: Some(lineno),
                ..
            } => writeln!(
                writer,
                "Declared on line {lineno} of function {}",
                self.function
            )?,
            VariableKind::Plpgsql { lineno: None, .. } => {
                writeln!(writer, "Declared by PL/pgSQL in function {}", self.function)?;
            }
            VariableKind::Label {
                kind: PlpgsqlLabelKind::Function,
                ..
            } => writeln!(writer, "The name of function {}", self.function)?,
            VariableKind::Label { kind, lineno } => {
                let of = if *kind == PlpgsqlLabelKind::Loop {
                    "loop"
                } else {
                    "block"
                };
                writeln!(
                    writer,
                    "Labels the {of} on line {lineno} of function {}",
                    self.function
                )?;
            }
        }
        Ok(true)
    }
}

impl ContextualPriority for Variable {
    fn relevance_score(&self, _ctx: &TreesitterContext) -> f32 {
        0.0
    }
}
