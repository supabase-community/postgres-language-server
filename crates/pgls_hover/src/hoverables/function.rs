use std::fmt::Write;

use pgls_catalog::{Function, Snapshot};
use pgls_tokenizer::{TokenKind, tokenize};
use pgls_treesitter::TreesitterContext;

use crate::{contextual_priority::ContextualPriority, to_markdown::ToHoverMarkdown};

impl ToHoverMarkdown for Function {
    fn footer_markdown_type(&self) -> &'static str {
        "sql"
    }

    fn hover_headline<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<(), std::fmt::Error> {
        write!(writer, "`{}.{}", self.schema, self.name)?;

        if let Some(args) = &self.argument_types {
            write!(writer, "({args})")?;
        } else {
            write!(writer, "()")?;
        }

        write!(
            writer,
            " → {}`",
            self.return_type.as_ref().unwrap_or(&"void".to_string())
        )?;

        Ok(())
    }

    fn hover_body<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        let kind_text = match self.kind {
            pgls_catalog::ProcKind::Function => "Function",
            pgls_catalog::ProcKind::Procedure => "Procedure",
            pgls_catalog::ProcKind::Aggregate => "Aggregate",
            pgls_catalog::ProcKind::Window => "Window",
            pgls_catalog::ProcKind::Unknown => "Routine",
        };

        write!(writer, "{kind_text}")?;

        let behavior_text = match self.behavior {
            pgls_catalog::Behavior::Immutable => " - Immutable",
            pgls_catalog::Behavior::Stable => " - Stable",
            pgls_catalog::Behavior::Volatile => "",
        };

        write!(writer, "{behavior_text}")?;

        if self.security_definer {
            write!(writer, " - Security DEFINER")?;
        } else {
            write!(writer, " - Security INVOKER")?;
        }

        Ok(true)
    }

    fn hover_footer<W: Write>(
        &self,
        writer: &mut W,
        _snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error> {
        if let Some(def) = self.definition.as_ref() {
            /*
             * We don't want to show 250 lines of functions to the user.
             * If we have more than 30 lines, we'll only show the signature.
             */
            if def.lines().count() > 30 {
                write_signature(writer, def)?;
            } else {
                write!(writer, "\n{def}\n")?;
            }

            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// Writes the name and the parameters of a `CREATE FUNCTION` or `CREATE PROCEDURE` statement, one
/// parameter per line. Reads the statement up to the end of the parameters.
fn write_signature<W: Write>(writer: &mut W, definition: &str) -> Result<(), std::fmt::Error> {
    let mut offset = 0;
    let mut depth = 0;
    let mut in_boilerplate = true;
    let mut line_start = true;
    let mut pending_space = false;

    for token in tokenize(definition) {
        let start = offset;
        offset += token.len as usize;
        let text = definition.get(start..offset).unwrap_or_default();

        match token.kind {
            TokenKind::Space
            | TokenKind::Tab
            | TokenKind::VerticalTab
            | TokenKind::FormFeed
            | TokenKind::LineEnding { .. }
            | TokenKind::LineComment
            | TokenKind::BlockComment { .. } => {
                pending_space = true;
                continue;
            }
            TokenKind::Ident
                if in_boilerplate
                    && ["create", "or", "replace", "function", "procedure"]
                        .iter()
                        .any(|word| text.eq_ignore_ascii_case(word)) =>
            {
                continue;
            }
            _ => in_boilerplate = false,
        }

        match token.kind {
            TokenKind::OpenParen if depth == 0 => {
                write!(writer, "(\n  ")?;
                depth += 1;
                line_start = true;
                continue;
            }
            TokenKind::CloseParen if depth <= 1 => return write!(writer, "\n)\n"),
            TokenKind::Comma if depth == 1 => {
                write!(writer, ",\n  ")?;
                line_start = true;
                continue;
            }
            // `[1, 2]` in a default is one value too.
            TokenKind::OpenParen | TokenKind::OpenBracket => depth += 1,
            TokenKind::CloseParen | TokenKind::CloseBracket => depth -= 1,
            _ => {}
        }

        if pending_space && !line_start {
            write!(writer, " ")?;
        }
        line_start = false;
        pending_space = false;
        write!(writer, "{text}")?;
    }
    Ok(())
}

impl ContextualPriority for Function {
    fn relevance_score(&self, _ctx: &TreesitterContext) -> f32 {
        let mut score = 0.0;

        // built-in functions get higher priority
        if self.language == "internal" {
            score += 100.0;
        }

        // public schema functions get base priority
        if self.schema == "public" {
            score += 50.0;
        } else {
            score += 25.0;
        }

        // aggregate and window functions are commonly used
        match self.kind {
            pgls_catalog::ProcKind::Aggregate => score += 20.0,
            pgls_catalog::ProcKind::Window => score += 15.0,
            pgls_catalog::ProcKind::Function => score += 10.0,
            pgls_catalog::ProcKind::Procedure | pgls_catalog::ProcKind::Unknown => score += 5.0,
        }

        score
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_signature_has_one_parameter_per_line() {
        for (definition, expected) in [
            (
                "CREATE OR REPLACE FUNCTION public.f(a timestamp with time zone DEFAULT now(), b integer DEFAULT 1)\n RETURNS int",
                "public.f(\n  a timestamp with time zone DEFAULT now(),\n  b integer DEFAULT 1\n)\n",
            ),
            (
                "CREATE OR REPLACE FUNCTION public.f(a text DEFAULT 'a,  b)'::text, b integer[] DEFAULT ARRAY[1, 2])\n",
                "public.f(\n  a text DEFAULT 'a,  b)'::text,\n  b integer[] DEFAULT ARRAY[1, 2]\n)\n",
            ),
            (
                "CREATE OR REPLACE FUNCTION public.\"f(x, y)\"(\"p,q\" numeric(10,2))\n",
                "public.\"f(x, y)\"(\n  \"p,q\" numeric(10,2)\n)\n",
            ),
            (
                "CREATE OR REPLACE PROCEDURE public.p(IN a integer)\n LANGUAGE sql",
                "public.p(\n  IN a integer\n)\n",
            ),
        ] {
            let mut signature = String::new();
            super::write_signature(&mut signature, definition).expect("writes to a string");
            assert_eq!(signature, expected);
        }
    }
}
