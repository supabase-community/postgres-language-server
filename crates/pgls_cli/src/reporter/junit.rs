use crate::diagnostics::CliDiagnostic;
use crate::reporter::{Report, ReportConfig, ReportWriter};
use pgls_console::{Console, ConsoleExt, markup};
use pgls_diagnostics::display::SourceFile;
use pgls_diagnostics::{Error, Resource};
use quick_junit::{NonSuccessKind, Report as JunitReport, TestCase, TestCaseStatus, TestSuite};
use std::fmt::{Display, Formatter};

pub(crate) struct JunitReportWriter;

impl ReportWriter for JunitReportWriter {
    fn write(
        &mut self,
        console: &mut dyn Console,
        command_name: &str,
        report: &Report,
        config: &ReportConfig,
    ) -> Result<(), CliDiagnostic> {
        let mut junit = JunitReport::new(command_name);
        junit.time = Some(report.duration);
        junit.errors = report.errors as usize;
        append_diagnostics(&mut junit, config, &report.diagnostics)?;

        let junit = junit
            .to_string()
            .map_err(|error| CliDiagnostic::io_error(std::io::Error::other(error)))?;
        console.log(markup! {{junit}});
        Ok(())
    }
}

fn append_diagnostics(
    report: &mut JunitReport,
    config: &ReportConfig,
    diagnostics: &[Error],
) -> Result<(), CliDiagnostic> {
    for diagnostic in diagnostics.iter().filter(|diag| config.should_emit(diag)) {
        let mut status = TestCaseStatus::non_success(NonSuccessKind::Failure);
        let message = format!("{}", JunitDiagnostic { diagnostic });
        status.set_message(message.clone());

        let location = diagnostic.location();
        let start = match (location.span, location.source_code) {
            (Some(span), Some(source_code)) => Some(
                SourceFile::new(source_code)
                    .location(span.start())
                    .map_err(CliDiagnostic::io_error)?,
            ),
            _ => None,
        };

        status.set_description(match &start {
            Some(start) => format!(
                "line {row:?}, col {col:?}, {body}",
                row = start.line_number.to_zero_indexed(),
                col = start.column_number.to_zero_indexed(),
                body = message
            ),
            None => message,
        });
        let mut case = TestCase::new(
            format!(
                "org.pgls.{}",
                diagnostic
                    .category()
                    .map(|c| c.name())
                    .unwrap_or_default()
                    .replace('/', ".")
            ),
            status,
        );
        if let Some(start) = start {
            case.extra
                .insert("line".into(), start.line_number.get().to_string().into());
            case.extra.insert(
                "column".into(),
                start.column_number.get().to_string().into(),
            );
        }

        // A diagnostic without a file, like a finding of `dblint` or a failed database
        // connection, is in the suite of the command.
        let mut test_suite = match location.resource {
            Some(Resource::File(path)) => TestSuite::new(path),
            _ => TestSuite::new(report.name.clone()),
        };
        test_suite.extra.insert("package".into(), "org.pgls".into());
        test_suite.add_test_case(case);
        report.add_test_suite(test_suite);
    }

    Ok(())
}

struct JunitDiagnostic<'a> {
    diagnostic: &'a Error,
}

impl Display for JunitDiagnostic<'_> {
    fn fmt(&self, fmt: &mut Formatter<'_>) -> std::fmt::Result {
        self.diagnostic.description(fmt)
    }
}
