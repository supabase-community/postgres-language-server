//! The options of the lint rules that have some. They are here and not next to their rules, so that
//! the configuration doesn't depend on the analyser.

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(rename_all = "camelCase", deny_unknown_fields, default)
)]
pub struct PreferBigIntOptions {
    pub check_int: bool,
    pub check_smallint: bool,
}

impl Default for PreferBigIntOptions {
    fn default() -> Self {
        Self {
            check_int: true,
            check_smallint: true,
        }
    }
}

/// Which functions `requireReturn` reports.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub enum RequireReturnReport {
    /// Functions in which no `RETURN` of the body can be reached, like plpgsql_check's error.
    Certain,
    /// Also functions in which some path reaches the end of the body, like plpgsql_check's
    /// warning.
    #[default]
    Possible,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(rename_all = "camelCase", deny_unknown_fields, default)
)]
pub struct RequireReturnOptions {
    /// Which functions to report: `"certain"`, those in which no `RETURN` of the body can be
    /// reached, or `"possible"`, also those in which some path reaches the end (the default).
    pub report: RequireReturnReport,
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::{PreferBigIntOptions, RequireReturnOptions};

    #[test]
    fn unknown_prefer_big_int_options_are_rejected() {
        let options = |json| serde_json::from_str::<PreferBigIntOptions>(json);
        assert!(!options(r#"{ "checkInt": false }"#).unwrap().check_int);
        assert!(options(r#"{ "checkInts": false }"#).is_err());
    }

    #[test]
    fn unknown_require_return_options_are_rejected() {
        let options = |json| serde_json::from_str::<RequireReturnOptions>(json);
        assert!(options(r#"{ "report": "certain" }"#).is_ok());
        assert!(options(r#"{ "nope": 1 }"#).is_err());
    }
}
