//! The style that statements are printed in.

use pgls_configuration::format as settings;
use pgls_pretty_print::{
    CastStyle, ClauseBodyStyle, CommaStyle, FormatConfig, IndentStyle, KeywordCase, Layout,
    LogicalOperatorPlacement,
};

use crate::settings::FormatterSettings;

/// The settings that the output of the formatter depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormatStyle {
    pub(crate) config: FormatConfig,
    /// `format.skipFnBodies`.
    pub(crate) skip_fn_bodies: bool,
}

impl FormatStyle {
    /// The style of `settings`. Every setting is named, so that a new one can't be left out.
    pub(super) fn of(settings: &FormatterSettings) -> Self {
        let FormatterSettings {
            // Which files are formatted.
            enabled: _,
            paths: _,
            line_width,
            indent_size,
            indent_style,
            keyword_case,
            constant_case,
            type_case,
            comma_style,
            logical_operator_placement,
            layout,
            values_row_layout,
            cast_style,
            clause_body_style,
            isolate_semicolon,
            function_argument_groups,
            skip_fn_bodies,
        } = settings;
        let case_of = |case| match case {
            settings::KeywordCase::Upper => KeywordCase::Upper,
            settings::KeywordCase::Lower => KeywordCase::Lower,
        };
        let layout_of = |layout| match layout {
            settings::Layout::Fit => Layout::Fit,
            settings::Layout::Expanded => Layout::Expanded,
        };
        Self {
            config: FormatConfig {
                line_width: usize::from(*line_width),
                indent_size: usize::from(*indent_size),
                indent_style: match indent_style {
                    settings::IndentStyle::Spaces => IndentStyle::Spaces,
                    settings::IndentStyle::Tabs => IndentStyle::Tabs,
                },
                keyword_case: case_of(*keyword_case),
                constant_case: case_of(*constant_case),
                type_case: case_of(*type_case),
                comma_style: match comma_style {
                    settings::CommaStyle::Trailing => CommaStyle::Trailing,
                    settings::CommaStyle::Leading => CommaStyle::Leading,
                },
                logical_operator_placement: match logical_operator_placement {
                    settings::LogicalOperatorPlacement::Trailing => {
                        LogicalOperatorPlacement::Trailing
                    }
                    settings::LogicalOperatorPlacement::Leading => {
                        LogicalOperatorPlacement::Leading
                    }
                },
                layout: layout_of(*layout),
                values_row_layout: layout_of(*values_row_layout),
                cast_style: match cast_style {
                    settings::CastStyle::Cast => CastStyle::Cast,
                    settings::CastStyle::Operator => CastStyle::Operator,
                },
                clause_body_style: match clause_body_style {
                    settings::ClauseBodyStyle::Break => ClauseBodyStyle::Break,
                    settings::ClauseBodyStyle::Compact => ClauseBodyStyle::Compact,
                },
                isolate_semicolon: *isolate_semicolon,
                function_argument_groups: function_argument_groups
                    .iter()
                    .map(|(name, size)| (name.to_lowercase(), usize::from(size.get())))
                    .collect(),
            },
            skip_fn_bodies: *skip_fn_bodies,
        }
    }
}
