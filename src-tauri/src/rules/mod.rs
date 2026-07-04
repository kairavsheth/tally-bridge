//! Rule engine: matches transaction narrations against user-defined rules.
//!
//! Pure logic, no I/O — commands load rules from the DB and feed them in.
//! Rules are evaluated in order; the first match wins. A rule with
//! `auto_apply` set classifies the transaction outright; otherwise the match
//! only produces a suggestion that the user must review.

use regex::Regex;

use crate::error::{Error, Result};
use crate::models::{ClassificationRule, MatchKind};

/// A rule compiled for repeated matching (regexes pre-built, pattern
/// lowercased for case-insensitive contains/exact matching).
pub struct CompiledRule {
    pub rule: ClassificationRule,
    pattern_lower: String,
    regex: Option<Regex>,
}

impl CompiledRule {
    pub fn compile(rule: ClassificationRule) -> Result<Self> {
        let regex = match rule.match_kind {
            MatchKind::Regex => Some(
                Regex::new(&rule.pattern)
                    .map_err(|e| Error::InvalidInput(format!("bad rule regex: {e}")))?,
            ),
            _ => None,
        };
        Ok(Self {
            pattern_lower: rule.pattern.to_lowercase(),
            regex,
            rule,
        })
    }

    pub fn matches(&self, narration: &str) -> bool {
        if !self.rule.enabled {
            return false;
        }
        match self.rule.match_kind {
            MatchKind::Contains => narration.to_lowercase().contains(&self.pattern_lower),
            MatchKind::Exact => narration.to_lowercase() == self.pattern_lower,
            MatchKind::Regex => self
                .regex
                .as_ref()
                .is_some_and(|re| re.is_match(narration)),
        }
    }
}

/// First matching rule wins.
pub fn first_match<'a>(rules: &'a [CompiledRule], narration: &str) -> Option<&'a CompiledRule> {
    rules.iter().find(|r| r.matches(narration))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str, kind: MatchKind) -> CompiledRule {
        CompiledRule::compile(ClassificationRule {
            id: 1,
            pattern: pattern.into(),
            match_kind: kind,
            ledger_guid: None,
            ledger_name: "Test Ledger".into(),
            voucher_type: None,
            enabled: true,
            auto_apply: false,
        })
        .unwrap()
    }

    #[test]
    fn contains_is_case_insensitive() {
        let r = rule("amazon", MatchKind::Contains);
        assert!(r.matches("UPI/AMAZON PAY/1234"));
        assert!(!r.matches("UPI/FLIPKART/1234"));
    }

    #[test]
    fn regex_matches() {
        let r = rule(r"NEFT.*ACME", MatchKind::Regex);
        assert!(r.matches("NEFT-000123-ACME SUPPLIES"));
    }
}
