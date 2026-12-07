//! The switches of [plpgsql_check](https://github.com/okbob/plpgsql_check) that turn its checks
//! on and off, and which of them turns off each check that a rule ports, see
//! [`RuleSource::PlpgsqlCheck`].
//!
//! Code written for plpgsql_check turns its checks off with pragmas in the body, like
//! `PERFORM plpgsql_check_pragma('disable:extra_warnings')` ([`pragma_apply`]), and with options
//! in a comment of the body, like `-- @plpgsql_check_options: extra_warnings = false`
//! ([`comment_options_parser`]). The analyser turns them into suppressions of the ported rules.
//!
//! [`pragma_apply`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/pragma.c#L70
//! [`comment_options_parser`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1624

use enumflags2::{BitFlags, bitflags};

use crate::RuleSource;

/// A switch of plpgsql_check: `check`, which turns all checks off, or a class of warnings, which
/// turns off the checks of its level ([`plpgsql_check_put_error`]).
///
/// [`plpgsql_check_put_error`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/format.c#L472
#[bitflags]
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlCheckSwitch {
    /// Every check, errors included. Off, it turns off all lint rules, since plpgsql_check also
    /// reports the errors of the embedded queries and their unqualified names.
    Check,
    OtherWarnings,
    ExtraWarnings,
    PerformanceWarnings,
    SecurityWarnings,
    /// The checks of `extra_security_warnings_level`.
    ExtraSecurityWarnings,
    CompatibilityWarnings,
}

/// The longest name of a switch, `extra_security_warnings`, or of an in-comment option,
/// `extra_security_warnings_level`, so that a longer word isn't compared.
const NAME_LEN_MAX: usize = "extra_security_warnings_level".len();

impl PlpgsqlCheckSwitch {
    const ALL: [Self; 7] = [
        Self::Check,
        Self::OtherWarnings,
        Self::ExtraWarnings,
        Self::PerformanceWarnings,
        Self::SecurityWarnings,
        Self::ExtraSecurityWarnings,
        Self::CompatibilityWarnings,
    ];

    /// The name of the switch in a pragma and of its option.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::OtherWarnings => "other_warnings",
            Self::ExtraWarnings => "extra_warnings",
            Self::PerformanceWarnings => "performance_warnings",
            Self::SecurityWarnings => "security_warnings",
            Self::ExtraSecurityWarnings => "extra_security_warnings",
            Self::CompatibilityWarnings => "compatibility_warnings",
        }
    }

    /// The switch named `name`, in any case, like plpgsql_check's `strcasecmp`.
    fn named(name: &str) -> Option<Self> {
        if name.len() > NAME_LEN_MAX {
            return None;
        }
        Self::ALL
            .into_iter()
            .find(|switch| switch.name().eq_ignore_ascii_case(name))
    }

    /// The class of warnings that the check of plpgsql_check with id `check` belongs to, as in
    /// the level that it reports ([`plpgsql_check.h`]). `None` for an error, which only `check`
    /// turns off, and for an id that isn't one of plpgsql_check's checks.
    ///
    /// A check that reports an error in one case and a warning in another, like
    /// `missing-return`, counts as an error: a pragma doesn't hide what certainly fails.
    ///
    /// [`plpgsql_check.h`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/plpgsql_check.h#L23
    pub fn of_check(check: &str) -> Option<Self> {
        match check {
            "unused-variable"
            | "shadowed-parameter"
            | "reserved-keyword-param"
            | "reserved-keyword-variable"
            | "reserved-keyword-label"
            | "execute-unused-using"
            | "dynsql-unknown-result"
            | "format-unused-args"
            | "assign-cast-no-assign"
            | "assign-cast-none"
            | "into-target-count"
            | "into-composite-count"
            | "volatility-too-low" => Some(Self::OtherWarnings),
            "never-read-variable"
            | "unused-parameter"
            | "never-read-parameter"
            | "unmodified-out"
            | "composite-out-not-single"
            | "modified-auto-variable"
            | "unreachable-code"
            | "shadowed-variable"
            | "expression-label"
            | "impure-expression" => Some(Self::ExtraWarnings),
            "select-into-assign"
            | "execute-constant"
            | "assign-cast-perf"
            | "volatility-too-high" => Some(Self::PerformanceWarnings),
            "sql-injection" => Some(Self::SecurityWarnings),
            "no-search-path"
            | "search-path-public-create"
            | "search-path-catalog-first"
            | "search-path-pg-temp"
            | "unqualified-function"
            | "unqualified-type"
            | "unqualified-table"
            | "unqualified-column"
            | "unqualified-operator" => Some(Self::ExtraSecurityWarnings),
            "refcursor-name" => Some(Self::CompatibilityWarnings),
            _ => None,
        }
    }
}

impl RuleSource {
    /// The class of warnings of plpgsql_check that the check this rule ports belongs to, see
    /// [`PlpgsqlCheckSwitch::of_check`]. `None` for the sources of other linters.
    pub fn plpgsql_check_switch(&self) -> Option<PlpgsqlCheckSwitch> {
        match self {
            Self::PlpgsqlCheck(check) => PlpgsqlCheckSwitch::of_check(check),
            _ => None,
        }
    }
}

/// The switches of plpgsql_check that are off at a point of a function, like its
/// `plpgsql_check_pragma_vector` ([`plpgsql_check.h`]).
///
/// [`plpgsql_check.h`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/plpgsql_check.h#L218
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlpgsqlCheckSwitches {
    off: BitFlags<PlpgsqlCheckSwitch>,
}

impl PlpgsqlCheckSwitches {
    /// Whether the switches turn off the check of a rule whose plpgsql_check class is `class`,
    /// see [`RuleSource::plpgsql_check_switch`]: all rules once `check` is off, otherwise the
    /// rules of a class that is off.
    pub fn turn_off(&self, class: Option<PlpgsqlCheckSwitch>) -> bool {
        self.off.contains(PlpgsqlCheckSwitch::Check)
            || class.is_some_and(|class| self.off.contains(class))
    }

    /// Whether any switch is off.
    pub fn any_off(&self) -> bool {
        !self.off.is_empty()
    }

    /// Applies one pragma, the text of an argument of `plpgsql_check_pragma`, or what follows
    /// `pragma:` in the string of a `PERFORM`: `enable:<switch>` and `disable:<switch>`, in any
    /// case and with spaces before the switch, like [`pragma_apply`]. Other pragmas, like
    /// `type:`, `table:` or `echo:`, and unknown ones change nothing.
    ///
    /// [`pragma_apply`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/pragma.c#L70
    pub fn apply_pragma(&mut self, pragma: &str) {
        let pragma = pragma.trim_start_matches(Self::is_scanner_space);
        let Some((action, switch)) = pragma.split_once(':') else {
            return;
        };
        let Some(switch) =
            PlpgsqlCheckSwitch::named(switch.trim_start_matches(Self::is_scanner_space))
        else {
            return;
        };
        if action.eq_ignore_ascii_case("disable") {
            self.off.insert(switch);
        } else if action.eq_ignore_ascii_case("enable") {
            self.off.remove(switch);
        }
    }

    /// Applies the in-comment options of a function, `@plpgsql_check_options: name [=] value, …`
    /// up to the end of the line, in `comments`, the texts of the comments of its body, like
    /// [`plpgsql_check_search_comment_options`]: `other_warnings`, `extra_warnings`,
    /// `performance_warnings`, `security_warnings` and `compatibility_warnings` set to `false`,
    /// `no`, `f` or `off` turn their class off, `extra_security_warnings_level = 0` turns those
    /// checks off, and `without_warnings` all classes, unless `all_warnings` turns them all on.
    /// Options without a value are `true`. Other options and words that aren't options are
    /// skipped; plpgsql_check would stop with an error on these.
    ///
    /// Cost: one scan of each comment.
    ///
    /// [`plpgsql_check_search_comment_options`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1858
    pub fn apply_options<'c>(&mut self, comments: impl IntoIterator<Item = &'c str>) {
        const TAG: &str = "@plpgsql_check_options:";
        let mut all_warnings = false;
        let mut without_warnings = false;
        let lines = comments.into_iter().flat_map(|comment| {
            comment.match_indices(TAG).map(|(start, _)| {
                let line = comment.get(start + TAG.len()..).unwrap_or_default();
                line.split('\n').next().unwrap_or_default()
            })
        });
        for line in lines {
            let mut words = OptionWords { rest: line };
            while let Some(name) = words.next() {
                let value = match words.peek() {
                    Some("=") => {
                        words.next();
                        words.next()
                    }
                    Some(",") | None => None,
                    Some(_) => words.next(),
                };
                words.skip_value();
                let Some(on) = OptionWords::boolean(value) else {
                    if name.eq_ignore_ascii_case("extra_security_warnings_level") {
                        let level = value.and_then(|value| value.parse::<f64>().ok());
                        self.set(
                            PlpgsqlCheckSwitch::ExtraSecurityWarnings,
                            level.is_none_or(|level| level.round() != 0.0),
                        );
                    }
                    continue;
                };
                if name.eq_ignore_ascii_case("all_warnings") {
                    all_warnings = on;
                } else if name.eq_ignore_ascii_case("without_warnings") {
                    without_warnings = on;
                } else if let Some(switch) = PlpgsqlCheckSwitch::named(name)
                    .filter(|switch| switch.name().ends_with("_warnings"))
                    .filter(|switch| *switch != PlpgsqlCheckSwitch::ExtraSecurityWarnings)
                {
                    self.set(switch, on);
                }
            }
        }
        // Both together are an error of plpgsql_check, which then checks nothing.
        if all_warnings && !without_warnings {
            self.off = BitFlags::empty();
        } else if without_warnings && !all_warnings {
            self.off |= BitFlags::all() & !PlpgsqlCheckSwitch::Check;
        }
    }

    fn set(&mut self, switch: PlpgsqlCheckSwitch, on: bool) {
        if on {
            self.off.remove(switch);
        } else {
            self.off.insert(switch);
        }
    }

    /// Whether `c` is a space for Postgres' scanner ([`scanner_isspace`]).
    ///
    /// [`scanner_isspace`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scansup.c#L118
    fn is_scanner_space(c: char) -> bool {
        matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C')
    }
}

/// The words of a line of in-comment options: names, numbers, quoted names and strings, and
/// single other characters, like `=` and `,`.
struct OptionWords<'a> {
    rest: &'a str,
}

impl<'a> OptionWords<'a> {
    /// The value of a boolean option, `None` if it isn't one. An option without a value is
    /// `true` ([`get_boolean_comment_option`]).
    ///
    /// [`get_boolean_comment_option`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1344
    fn boolean(value: Option<&str>) -> Option<bool> {
        let Some(value) = value else {
            return Some(true);
        };
        if ["true", "yes", "t", "on"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
        {
            Some(true)
        } else if ["false", "no", "f", "off"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
        {
            Some(false)
        } else {
            None
        }
    }

    fn peek(&self) -> Option<&'a str> {
        Self { rest: self.rest }.next()
    }

    /// Skips the rest of an option's value and the `,` after it, like the type of
    /// `anyelementtype = numeric(10, 2)`: up to the first `,` outside parentheses.
    fn skip_value(&mut self) {
        let mut depth = 0usize;
        for word in self.by_ref() {
            match word {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                "," if depth == 0 => return,
                _ => {}
            }
        }
    }
}

impl<'a> Iterator for OptionWords<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_start();
        let mut chars = rest.char_indices();
        let (_, first) = chars.next()?;
        let len = match first {
            '"' | '\'' => chars
                .find(|(_, c)| *c == first)
                .map_or(rest.len(), |(i, c)| i + c.len_utf8()),
            c if c.is_alphanumeric() || c == '_' || c == '.' => chars
                .find(|(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.')))
                .map_or(rest.len(), |(i, _)| i),
            c => c.len_utf8(),
        };
        let (word, rest) = rest.split_at(len);
        self.rest = rest;
        Some(word)
    }
}

#[cfg(test)]
mod tests {
    use super::{PlpgsqlCheckSwitch, PlpgsqlCheckSwitches};

    fn after_pragmas(pragmas: &[&str]) -> PlpgsqlCheckSwitches {
        let mut switches = PlpgsqlCheckSwitches::default();
        for pragma in pragmas {
            switches.apply_pragma(pragma);
        }
        switches
    }

    fn after_options(comments: &[&str]) -> PlpgsqlCheckSwitches {
        let mut switches = PlpgsqlCheckSwitches::default();
        switches.apply_options(comments.iter().copied());
        switches
    }

    fn off(switches: &[PlpgsqlCheckSwitch]) -> PlpgsqlCheckSwitches {
        let mut off = PlpgsqlCheckSwitches::default();
        for switch in switches {
            off.off.insert(*switch);
        }
        off
    }

    #[test]
    fn pragmas_turn_switches_off_and_on() {
        use PlpgsqlCheckSwitch::*;
        assert_eq!(
            after_pragmas(&["disable:extra_warnings", "  DISABLE:  Check"]),
            off(&[ExtraWarnings, Check])
        );
        assert_eq!(
            after_pragmas(&["disable:check", "disable:other_warnings", "enable:check"]),
            off(&[OtherWarnings])
        );
        assert_eq!(
            after_pragmas(&["disable:extra_security_warnings"]),
            off(&[ExtraSecurityWarnings])
        );
    }

    #[test]
    fn other_and_unknown_pragmas_change_nothing() {
        // plpgsql_check compares the switch with `strcasecmp`, so spaces after it make it unknown.
        for pragma in [
            "type: r (a int)",
            "table: t (like pg_class)",
            "echo: @@name",
            "status:check",
            "disable:tracer",
            "disable:check ",
            "disable:unknown_switch",
            "disable",
            "",
            "enable:extra_security_warnings_level_and_more",
        ] {
            assert_eq!(after_pragmas(&[pragma]), off(&[]), "{pragma:?}");
        }
    }

    #[test]
    fn in_comment_options_turn_classes_off() {
        use PlpgsqlCheckSwitch::*;
        assert_eq!(
            after_options(&[" @plpgsql_check_options: extra_warnings = false, other_warnings off"]),
            off(&[ExtraWarnings, OtherWarnings])
        );
        // An option without a value is `true`; later options win.
        assert_eq!(
            after_options(&[
                "@plpgsql_check_options: performance_warnings = no",
                "@plpgsql_check_options: performance_warnings, security_warnings = f"
            ]),
            off(&[SecurityWarnings])
        );
        assert_eq!(
            after_options(&["@plpgsql_check_options: extra_security_warnings_level = 0"]),
            off(&[ExtraSecurityWarnings])
        );
        // Options that aren't switches are skipped, with their values.
        assert_eq!(
            after_options(&[
                "@plpgsql_check_options: anyelementtype = numeric(10, 2), relid = s.t, compatibility_warnings = false"
            ]),
            off(&[CompatibilityWarnings])
        );
        // Only up to the end of the line.
        assert_eq!(
            after_options(&[
                "@plpgsql_check_options: anyelementtype = text\n extra_warnings = false"
            ]),
            off(&[])
        );
        // `check` isn't an option.
        assert_eq!(
            after_options(&["@plpgsql_check_options: check = false"]),
            off(&[])
        );
    }

    #[test]
    fn without_warnings_turns_all_classes_off_unless_all_warnings() {
        use PlpgsqlCheckSwitch::*;
        assert_eq!(
            after_options(&["@plpgsql_check_options: without_warnings"]),
            off(&[
                OtherWarnings,
                ExtraWarnings,
                PerformanceWarnings,
                SecurityWarnings,
                ExtraSecurityWarnings,
                CompatibilityWarnings
            ])
        );
        assert_eq!(
            after_options(&["@plpgsql_check_options: extra_warnings = off, all_warnings = on"]),
            off(&[])
        );
        assert_eq!(
            after_options(&["@plpgsql_check_options: without_warnings, all_warnings"]),
            off(&[])
        );
    }

    #[test]
    fn switches_turn_off_the_rules_of_their_class() {
        use PlpgsqlCheckSwitch::*;
        let extra = off(&[ExtraWarnings]);
        assert!(extra.turn_off(PlpgsqlCheckSwitch::of_check("unreachable-code")));
        assert!(!extra.turn_off(PlpgsqlCheckSwitch::of_check("unused-variable")));
        // Errors only with `check`.
        assert!(!extra.turn_off(PlpgsqlCheckSwitch::of_check("missing-return")));
        assert!(off(&[Check]).turn_off(PlpgsqlCheckSwitch::of_check("missing-return")));
        assert!(off(&[Check]).turn_off(None));
    }
}
