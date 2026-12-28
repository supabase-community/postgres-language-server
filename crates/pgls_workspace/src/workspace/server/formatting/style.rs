//! The style that statements are printed in.

use pgls_pretty_print::FormatConfig;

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
        Self {
            config: FormatConfig {
                line_width: usize::from(*line_width),
                indent_size: usize::from(*indent_size),
                indent_style: (*indent_style).into(),
                keyword_case: (*keyword_case).into(),
                constant_case: (*constant_case).into(),
                type_case: (*type_case).into(),
                comma_style: (*comma_style).into(),
                logical_operator_placement: (*logical_operator_placement).into(),
                layout: (*layout).into(),
                values_row_layout: (*values_row_layout).into(),
                cast_style: (*cast_style).into(),
                clause_body_style: (*clause_body_style).into(),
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
