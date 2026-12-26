//! `input.people` (PROTOCOL.md section 3.3, People): who a payment was with or for.
//!
//! The field arrives as raw JSON so a bad value never refuses a page:
//! [`clean_people`] normalises it, or drops it and says why. A reason never
//! holds a name, so it is safe for logs, error texts and usage statistics.

use std::collections::HashSet;

use serde_json::Value;

use crate::sync::protocol::{Input, People, Person, PEOPLE_MAX, PERSON_NAME_MAX_CHARS};

/// The `for` words the desktop reads; anything else counts as `other`.
pub const PEOPLE_REASONS: &[&str] = &["ride", "split", "other"];

/// Why a `people` value was dropped. Fixed words, never a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeopleDropped {
    NotAnObject,
    TooManyNames,
    NameTooLong,
    BlankOrMultiLineName,
}

impl PeopleDropped {
    pub fn as_str(self) -> &'static str {
        match self {
            PeopleDropped::NotAnObject => "not a people object",
            PeopleDropped::TooManyNames => "more than 10 names",
            PeopleDropped::NameTooLong => "a name over 60 characters",
            PeopleDropped::BlankOrMultiLineName => "a blank or multi-line name",
        }
    }
}

/// Check and normalise `input.people` in place: names trimmed, repeats (case
/// ignored) removed, `for` read as one of [`PEOPLE_REASONS`], a blank company
/// as none. A value that breaks the rules is removed and the reason returned;
/// the rest of the row is kept.
pub fn clean_people(input: &mut Input) -> Option<PeopleDropped> {
    let raw = match input.people.take() {
        None | Some(Value::Null) => return None,
        Some(v) => v,
    };
    match check(raw) {
        Ok(p) => {
            input.people = Some(serde_json::to_value(p).expect("people serialises"));
            None
        }
        Err(why) => Some(why),
    }
}

fn check(raw: Value) -> Result<People, PeopleDropped> {
    let p: People = serde_json::from_value(raw).map_err(|_| PeopleDropped::NotAnObject)?;
    if p.with.len() > PEOPLE_MAX {
        return Err(PeopleDropped::TooManyNames);
    }
    let mut seen = HashSet::new();
    let mut with = Vec::with_capacity(p.with.len());
    for person in p.with {
        let name = person.name.trim();
        if name.is_empty() || name.contains(['\n', '\r']) {
            return Err(PeopleDropped::BlankOrMultiLineName);
        }
        if name.chars().count() > PERSON_NAME_MAX_CHARS {
            return Err(PeopleDropped::NameTooLong);
        }
        if !seen.insert(name_key(name)) {
            continue;
        }
        let company = person.company.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        with.push(Person { name: name.to_string(), company });
    }
    let reason = p.reason.map(|r| {
        let r = r.trim().to_lowercase();
        if PEOPLE_REASONS.contains(&r.as_str()) { r } else { "other".to_string() }
    });
    Ok(People { with, reason })
}

/// A name compared with case and spacing ignored.
pub fn name_key(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// How the desktop identifies a person: the family company when it is one of
/// this PC's companies, else the name with case and spacing ignored.
pub fn person_key(p: &Person) -> String {
    match &p.company {
        Some(c) => format!("co:{c}"),
        None => format!("n:{}", name_key(&p.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::tests::input;
    use serde_json::json;

    fn with_people(v: Value) -> Input {
        Input { people: Some(v), ..input() }
    }

    #[test]
    fn a_good_value_is_normalised() {
        let mut i = with_people(json!({
            "with": [
                {"name": "  Asha ", "company": null},
                {"name": "asha"},
                {"name": "Ravi", "company": " co-1 "},
                {"name": "Meera", "company": ""}
            ],
            "for": "Ride"
        }));
        assert_eq!(clean_people(&mut i), None);
        let p = i.people().unwrap();
        assert_eq!(p.reason.as_deref(), Some("ride"));
        let names: Vec<_> = p.with.iter().map(|x| (x.name.as_str(), x.company.as_deref())).collect();
        assert_eq!(names, vec![("Asha", None), ("Ravi", Some("co-1")), ("Meera", None)]);
    }

    #[test]
    fn unknown_for_reads_as_other_and_alone_is_kept() {
        let mut i = with_people(json!({"with": [], "for": "picnic"}));
        assert_eq!(clean_people(&mut i), None);
        let p = i.people().unwrap();
        assert!(p.with.is_empty());
        assert_eq!(p.reason.as_deref(), Some("other"));
    }

    #[test]
    fn absent_and_null_stay_absent() {
        let mut i = input();
        assert_eq!(clean_people(&mut i), None);
        assert!(i.people.is_none());
        let mut i = with_people(Value::Null);
        assert_eq!(clean_people(&mut i), None);
        assert!(i.people.is_none());
    }

    #[test]
    fn a_bad_value_is_dropped_and_the_reason_names_no_one() {
        let long = "Zebulon".repeat(10);
        let many: Vec<Value> = (0..11).map(|n| json!({"name": format!("Zebulon {n}")})).collect();
        let cases = [
            (json!("Zebulon"), PeopleDropped::NotAnObject),
            (json!({"with": [{"name": 7}]}), PeopleDropped::NotAnObject),
            // No `with` is not "Just me": it says nothing, so it is dropped.
            (json!({"for": "ride"}), PeopleDropped::NotAnObject),
            (json!({}), PeopleDropped::NotAnObject),
            (json!({"with": many}), PeopleDropped::TooManyNames),
            (json!({"with": [{"name": long}]}), PeopleDropped::NameTooLong),
            (json!({"with": [{"name": "Zebulon\nQuill"}]}), PeopleDropped::BlankOrMultiLineName),
            (json!({"with": [{"name": "  "}]}), PeopleDropped::BlankOrMultiLineName),
        ];
        for (v, want) in cases {
            let mut i = with_people(v);
            let before = i.clone();
            assert_eq!(clean_people(&mut i), Some(want));
            assert!(i.people.is_none());
            // Everything else in the row is kept.
            assert_eq!(Input { people: None, ..before }, i);
            assert!(!want.as_str().to_lowercase().contains("zebulon"));
        }
    }

    #[test]
    fn a_person_is_keyed_by_company_then_name() {
        let a = Person { name: "Ravi  Kumar".into(), company: None };
        let b = Person { name: "ravi kumar".into(), company: None };
        let c = Person { name: "Ravi".into(), company: Some("co-1".into()) };
        assert_eq!(person_key(&a), person_key(&b));
        assert_eq!(person_key(&c), "co:co-1");
    }
}
