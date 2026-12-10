//! `linter.rules.safety`, where the rules were configured before they moved to `linter.rules`,
//! under their names before 1.0.

use pgls_analyser::REMOVED_RULES;
use pgls_text_edit::RangeEdit;
use pgls_text_size::{TextRange, TextSize};

use super::jsonc::{Jsonc, Member, Node, NodeKind};

/// The rules that `preferBigInt` replaces, with the option of it that each one turned on.
const PREFER_BIG_INT: [(&str, &str); 2] = [
    ("preferBigintOverInt", "checkInt"),
    ("preferBigintOverSmallint", "checkSmallint"),
];

/// The member `safety` of `linter.rules`.
pub(super) struct LegacySafetyRules<'j, 'a> {
    jsonc: &'j Jsonc<'a>,
    member: &'j Member,
}

impl<'j, 'a> LegacySafetyRules<'j, 'a> {
    pub(super) fn new(jsonc: &'j Jsonc<'a>, member: &'j Member) -> Self {
        Self { jsonc, member }
    }

    /// The edits that replace `safety` with its settings, in `linter.rules` and under the current
    /// rule names. A setting that `linter.rules` has already is dropped, since it took precedence
    /// before 1.0 too. `preferBigintOverInt` and `preferBigintOverSmallint` become `preferBigInt`
    /// with the options `checkInt` and `checkSmallint`.
    pub(super) fn edits(&self) -> Vec<RangeEdit> {
        let jsonc = self.jsonc;
        let safety = self.member.value;
        // Anything else fails to load, which `migrate` reports.
        let Some(rules) = jsonc.owner(self.member.object).map(|owner| owner.value) else {
            return Vec::new();
        };
        if safety.kind != NodeKind::Object {
            return Vec::new();
        }
        let in_rules = |name: &str| jsonc.member(rules, name).is_some();
        let mut edits = Vec::new();
        let mut prefer_big_int =
            in_rules("preferBigInt") || jsonc.member(safety, "preferBigInt").is_some();
        for member in jsonc.members_of(safety) {
            let key = member.key.as_str();
            if PREFER_BIG_INT.iter().any(|(rule, _)| *rule == key) {
                // The first of the two becomes `preferBigInt`.
                match self.prefer_big_int(safety).filter(|_| !prefer_big_int) {
                    Some(text) => edits.push(RangeEdit::new(Jsonc::member_range(member), text)),
                    None => edits.extend(jsonc.delete(member)),
                }
                prefer_big_int = true;
                continue;
            }
            let name = REMOVED_RULES
                .iter()
                .find(|(removed, _)| *removed == key)
                .map_or(key, |(_, replacement)| *replacement);
            if in_rules(name) || (name != key && jsonc.member(safety, name).is_some()) {
                edits.extend(jsonc.delete(member));
            } else if name != key {
                edits.push(Jsonc::rename(member, name));
            }
        }

        let interior = TextRange::new(
            safety.range.start() + TextSize::from(1),
            safety.range.end() - TextSize::from(1),
        );
        let Some(rewritten) = jsonc
            .text()
            .get(std::ops::Range::<usize>::from(interior))
            .and_then(|text| Jsonc::apply_edits(text, interior.start(), edits))
        else {
            return Vec::new();
        };
        // From the first comment or member to the end of the last member.
        let wrapped = format!("{{{rewritten}}}");
        let Ok(parsed) = Jsonc::parse(&wrapped) else {
            return Vec::new();
        };
        let last = parsed
            .object_at(&[])
            .and_then(|object| parsed.members_of(object).last());
        let Some(last) = last else {
            return jsonc.delete(self.member);
        };
        let members_end = usize::from(last.value.range.end());
        let members = wrapped.get(1..members_end).unwrap_or_default().trim_start();
        // The comments after the last member, without its trailing comma.
        let after = wrapped
            .get(members_end..wrapped.len().saturating_sub(1))
            .unwrap_or_default();
        let comments = after
            .trim_start()
            .strip_prefix(',')
            .unwrap_or(after)
            .trim_end();
        let mut range = Jsonc::member_range(self.member);
        let mut body = members.to_string();
        if !comments.trim().is_empty() {
            // The comma after `safety` goes before them, so that a line comment can't swallow it.
            if let Some(comma) = self.member.comma {
                range = TextRange::new(range.start(), comma + TextSize::from(1));
                body.push(',');
            }
            body.push_str(comments);
        }
        let first = jsonc
            .members_of(safety)
            .next()
            .and_then(|first| jsonc.indent(first.key_range.start()));
        let indent = jsonc.indent(self.member.key_range.start());
        let mut body = match (first, indent) {
            (Some(first), Some(indent)) => Jsonc::reindent(&body, first, indent),
            _ => body,
        };
        // What follows on the line of `safety`'s end starts a line, so that a comment can't
        // swallow it.
        let rest = jsonc.rest_of_line(range.end());
        if !comments.trim().is_empty() && !rest.trim().is_empty() {
            let spaces = rest.len() - rest.trim_start().len();
            range = TextRange::new(
                range.start(),
                range.end() + TextSize::from(u32::try_from(spaces).unwrap_or_default()),
            );
            body.push('\n');
            body.push_str(indent.unwrap_or_default());
        }
        vec![RangeEdit::new(range, body)]
    }

    /// `preferBigInt` with the level of the first of the rules it replaces that is on, or else
    /// of the first one set, and the options of the ones that are on.
    fn prefer_big_int(&self, safety: Node) -> Option<String> {
        let jsonc = self.jsonc;
        let levels = PREFER_BIG_INT.map(|(rule, _)| {
            jsonc
                .member(safety, rule)
                .and_then(|member| self.level(member.value))
        });
        let level = levels
            .iter()
            .flatten()
            .find(|level| *level != "off")
            .or_else(|| levels.iter().flatten().next())?;
        let options: Vec<String> = PREFER_BIG_INT
            .iter()
            .zip(&levels)
            .map(|((_, option), level)| {
                let on = level.as_ref().is_some_and(|level| level != "off");
                format!("{}: {on}", Jsonc::quote(option))
            })
            .collect();
        Some(format!(
            "\"preferBigInt\": {{ \"level\": {}, \"options\": {{ {} }} }}",
            Jsonc::quote(level),
            options.join(", ")
        ))
    }

    /// The level of the setting of a rule: `"warn"`, or `{ "level": "warn", ... }`.
    fn level(&self, value: Node) -> Option<String> {
        let jsonc = self.jsonc;
        match value.kind {
            NodeKind::String => jsonc.string(value),
            NodeKind::Object => jsonc
                .member(value, "level")
                .and_then(|member| jsonc.string(member.value)),
            NodeKind::Array | NodeKind::Literal => None,
        }
    }
}
