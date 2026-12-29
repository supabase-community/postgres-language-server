use crate::diagnostics::CliDiagnostic;
use crate::reporter::{Report, ReportConfig, ReportWriter, TraversalData};
use pgls_console::fmt::Formatter;
use pgls_console::{Console, ConsoleExt, LogLevel, fmt, markup};
use pgls_diagnostics::advice::ListAdvice;
use pgls_diagnostics::{Diagnostic, Error, PrintDiagnostic};
use pgls_fs::PgLSPath;
use std::borrow::Cow;
use std::collections::BTreeSet;

pub(crate) struct TerminalReportWriter;

impl ReportWriter for TerminalReportWriter {
    fn write(
        &mut self,
        console: &mut dyn Console,
        command_name: &str,
        report: &Report,
        config: &ReportConfig,
    ) -> Result<(), CliDiagnostic> {
        log_diagnostics(console, config, &report.diagnostics);
        if !report.rendered.is_empty() {
            console.write_bytes(LogLevel::Error, &report.rendered);
        }

        if let Some(traversal) = &report.traversal {
            console.log(markup! {
                {ConsoleTraversalSummary(command_name, report, traversal)}
            });
            if config.verbose {
                log_evaluated_paths(console, &traversal.evaluated_paths);
            }
        } else {
            console.log(markup! {
                {ConsoleDiagnosticSummary(command_name, report)}
            });
        }

        Ok(())
    }
}

fn log_diagnostics(console: &mut dyn Console, config: &ReportConfig, diagnostics: &[Error]) {
    for diagnostic in diagnostics {
        if !config.should_emit(diagnostic) {
            continue;
        }

        if diagnostic.tags().is_verbose() {
            console.error(markup! {{PrintDiagnostic::verbose(diagnostic)}});
        } else {
            console.error(markup! {{PrintDiagnostic::simple(diagnostic)}});
        }
    }
}

/// Renders `diagnostic` to `bytes` as [log_diagnostics] prints it, for a console whose
/// [Console::byte_colors] is `colors`.
pub(crate) fn render_diagnostic(bytes: &mut Vec<u8>, colors: bool, diagnostic: &Error) {
    let rendered = if diagnostic.tags().is_verbose() {
        pgls_console::render_line(
            bytes,
            colors,
            markup! {{PrintDiagnostic::verbose(diagnostic)}},
        )
    } else {
        pgls_console::render_line(
            bytes,
            colors,
            markup! {{PrintDiagnostic::simple(diagnostic)}},
        )
    };
    // Writing to a `Vec` only fails if a `Display` implementation of the diagnostic fails, which
    // the console would have turned into a panic.
    if let Err(error) = rendered {
        tracing::error!("failed to render a diagnostic: {error}");
    }
}

fn log_evaluated_paths(console: &mut dyn Console, evaluated_paths: &BTreeSet<PgLSPath>) {
    let evaluated_paths_diagnostic = EvaluatedPathsDiagnostic {
        advice: ListAdvice {
            list: evaluated_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
        },
    };

    let fixed_paths_diagnostic = FixedPathsDiagnostic {
        advice: ListAdvice {
            list: evaluated_paths
                .iter()
                .filter(|p| p.was_written())
                .map(|p| p.display().to_string())
                .collect(),
        },
    };

    console.log(markup! {
        {PrintDiagnostic::verbose(&evaluated_paths_diagnostic)}
    });
    console.log(markup! {
        {PrintDiagnostic::verbose(&fixed_paths_diagnostic)}
    });
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    tags(VERBOSE),
    severity = Information,
    message = "Files processed:"
)]
struct EvaluatedPathsDiagnostic {
    #[advice]
    advice: ListAdvice<String>,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    tags(VERBOSE),
    severity = Information,
    message = "Files fixed:"
)]
struct FixedPathsDiagnostic {
    #[advice]
    advice: ListAdvice<String>,
}

struct Files(usize);

impl fmt::Display for Files {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        fmt.write_markup(markup!({self.0} " "))?;
        if self.0 == 1 {
            fmt.write_str("file")
        } else {
            fmt.write_str("files")
        }
    }
}

/// What `--fix` and `--write` did.
struct SummaryDetail<'a>(&'a TraversalData);

impl fmt::Display for SummaryDetail<'_> {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        if !self.0.writes {
            return Ok(());
        }
        if self.0.changed > 0 {
            fmt.write_markup(markup! {
                " Fixed "{Files(self.0.changed)}"."
            })
        } else {
            fmt.write_markup(markup! {
                " No fixes applied."
            })
        }
    }
}

/// The fixes that are left to apply.
struct FixesLeft<'a>(&'a TraversalData);

impl fmt::Display for FixesLeft<'_> {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        let skipped = self.0.suggested_fixes_skipped;
        if skipped > 0 {
            let fixes = if skipped == 1 { "fix" } else { "fixes" };
            return fmt.write_markup(markup! {
                "\n"<Info>"Skipped "{skipped}" unsafe "{fixes}". Rerun with "<Emphasis>"--fix --unsafe"</Emphasis>" to apply them."</Info>
            });
        }
        let fixable = self.0.fixable_diagnostics;
        if !self.0.writes && fixable > 0 {
            let diagnostics = if fixable == 1 {
                "diagnostic has"
            } else {
                "diagnostics have"
            };
            return fmt.write_markup(markup! {
                "\n"<Info>{fixable}" "{diagnostics}" a fix. Run with "<Emphasis>"--fix"</Emphasis>" to apply the safe fixes, and with "<Emphasis>"--fix --unsafe"</Emphasis>" to apply all of them."</Info>
            });
        }
        Ok(())
    }
}

/// The number of errors, warnings and infos that a report found, one line each.
struct Found<'a>(&'a Report);

impl fmt::Display for Found<'_> {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        let Report {
            errors,
            warnings,
            infos,
            ..
        } = self.0;
        if *errors > 0 {
            let noun = if *errors == 1 { "error" } else { "errors" };
            fmt.write_markup(markup!("\n"<Error>"Found "{errors}" "{noun}"."</Error>))?;
        }
        if *warnings > 0 {
            let noun = if *warnings == 1 {
                "warning"
            } else {
                "warnings"
            };
            fmt.write_markup(markup!("\n"<Warn>"Found "{warnings}" "{noun}"."</Warn>))?;
        }
        if *infos > 0 {
            let noun = if *infos == 1 { "info" } else { "infos" };
            fmt.write_markup(markup!("\n"<Info>"Found "{infos}" "{noun}"."</Info>))?;
        }
        Ok(())
    }
}

/// The diagnostics that `--max-diagnostics` kept from being printed.
struct NotShown<'a>(&'a Report);

impl fmt::Display for NotShown<'_> {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        let not_shown = self.0.skipped_diagnostics;
        if not_shown == 0 {
            return Ok(());
        }
        let noun = if not_shown == 1 {
            "diagnostic"
        } else {
            "diagnostics"
        };
        fmt.write_markup(markup! {
            "\n"<Info>{not_shown}" "{noun}" not shown. Rerun with "<Emphasis>"--max-diagnostics=none"</Emphasis>" to show all of them."</Info>
        })
    }
}

pub(crate) struct ConsoleTraversalSummary<'a>(pub &'a str, pub &'a Report, pub &'a TraversalData);

impl fmt::Display for ConsoleTraversalSummary<'_> {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        let action = traversal_action(self.0);
        let files = Files(self.2.changed + self.2.unchanged);
        fmt.write_markup(markup!(
            <Info>
                {action} " "{files}" in "{self.1.duration}"." {SummaryDetail(self.2)}
            </Info>
        ))?;

        fmt.write_markup(markup!({ Found(self.1) }))?;
        fmt.write_markup(markup!({ NotShown(self.1) }))?;
        fmt.write_markup(markup!({ FixesLeft(self.2) }))
    }
}

pub(crate) struct ConsoleDiagnosticSummary<'a>(pub &'a str, pub &'a Report);

impl fmt::Display for ConsoleDiagnosticSummary<'_> {
    fn fmt(&self, fmt: &mut Formatter) -> std::io::Result<()> {
        let action = diagnostic_action(self.0);
        fmt.write_markup(markup! {
            <Info>
                {action} " completed in "{self.1.duration}"."
            </Info>
        })?;

        fmt.write_markup(markup!({ Found(self.1) }))?;
        fmt.write_markup(markup!({ NotShown(self.1) }))
    }
}

fn traversal_action(command: &str) -> Cow<'static, str> {
    match command {
        "check" => Cow::Borrowed("Checked"),
        _ => Cow::Borrowed("Processed"),
    }
}

fn diagnostic_action(command: &str) -> Cow<'static, str> {
    match command {
        "check" => Cow::Borrowed("Check"),
        _ => Cow::Borrowed("Command"),
    }
}
