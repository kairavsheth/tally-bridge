//! `input.place` (PROTOCOL.md section 3.3, Place): the family place a payment
//! was for, from Sources' shared list of named places ("Nani's house").
//!
//! Like `people`, the field arrives as raw JSON so a bad value never refuses a
//! page: [`clean_place`] normalises it, or drops it and says why. A reason
//! never holds a name, so it is safe for logs, error texts and statistics.
//! Only a name and an id travel: never an address, a route or a location.

use serde_json::Value;

use crate::sync::protocol::{Input, Place, PLACE_NAME_MAX_CHARS};

/// The longest place id accepted (Sources sends UUIDs).
pub const PLACE_ID_MAX_CHARS: usize = 64;

/// Why a `place` value was dropped. Fixed words, never a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceDropped {
    NotAnObject,
    MissingId,
    BadRevision,
    NameTooLong,
    BlankOrMultiLineName,
}

impl PlaceDropped {
    pub fn as_str(self) -> &'static str {
        match self {
            PlaceDropped::NotAnObject => "not a place object",
            PlaceDropped::MissingId => "a missing or unreadable id",
            PlaceDropped::BadRevision => "a missing revision or one below 1",
            PlaceDropped::NameTooLong => "a name over 60 characters",
            PlaceDropped::BlankOrMultiLineName => "a blank or multi-line name",
        }
    }
}

/// Check and normalise `input.place` in place (id and name trimmed). A value
/// that breaks the rules is removed and the reason returned; the rest of the
/// row is kept.
pub fn clean_place(input: &mut Input) -> Option<PlaceDropped> {
    let raw = match input.place.take() {
        None | Some(Value::Null) => return None,
        Some(v) => v,
    };
    match check(raw) {
        Ok(p) => {
            input.place = Some(serde_json::to_value(p).expect("place serialises"));
            None
        }
        Err(why) => Some(why),
    }
}

fn check(raw: Value) -> Result<Place, PlaceDropped> {
    if !raw.is_object() {
        return Err(PlaceDropped::NotAnObject);
    }
    let id = raw.get("id").and_then(Value::as_str).map(str::trim).unwrap_or("");
    if id.is_empty() || id.chars().count() > PLACE_ID_MAX_CHARS || id.chars().any(char::is_whitespace) {
        return Err(PlaceDropped::MissingId);
    }
    // A missing or non-integer revision is a bad revision, not a bad object.
    if raw.get("revision").and_then(Value::as_i64).map_or(true, |r| r < 1) {
        return Err(PlaceDropped::BadRevision);
    }
    let p: Place = serde_json::from_value(raw.clone()).map_err(|_| PlaceDropped::NotAnObject)?;
    let name = p.name.trim();
    if name.is_empty() || name.contains(['\n', '\r']) {
        return Err(PlaceDropped::BlankOrMultiLineName);
    }
    if name.chars().count() > PLACE_NAME_MAX_CHARS {
        return Err(PlaceDropped::NameTooLong);
    }
    Ok(Place { id: id.to_string(), revision: p.revision, name: name.to_string(), no_splits: p.no_splits })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::tests::input;
    use serde_json::json;

    fn with_place(v: Value) -> Input {
        Input { place: Some(v), ..input() }
    }

    #[test]
    fn a_good_value_is_normalised() {
        let mut i = with_place(json!({"id": " pl-1 ", "revision": 3, "name": "  Nani's house ", "noSplits": true}));
        assert_eq!(clean_place(&mut i), None);
        assert_eq!(
            i.place(),
            Some(Place { id: "pl-1".into(), revision: 3, name: "Nani's house".into(), no_splits: true })
        );
        // noSplits may be left out: it reads as off.
        let mut i = with_place(json!({"id": "pl-2", "revision": 1, "name": "Office"}));
        assert_eq!(clean_place(&mut i), None);
        assert!(!i.place().unwrap().no_splits);
    }

    #[test]
    fn absent_and_null_stay_absent() {
        let mut i = input();
        assert_eq!(clean_place(&mut i), None);
        assert!(i.place.is_none());
        let mut i = with_place(Value::Null);
        assert_eq!(clean_place(&mut i), None);
        assert!(i.place.is_none());
    }

    #[test]
    fn a_bad_value_is_dropped_and_the_reason_names_no_place() {
        let long = "Zebulon".repeat(10);
        let cases = [
            (json!("Zebulon Villa"), PlaceDropped::NotAnObject),
            (json!({"revision": 1, "name": "Zebulon Villa"}), PlaceDropped::MissingId),
            (json!({"id": " ", "revision": 1, "name": "Zebulon Villa"}), PlaceDropped::MissingId),
            (json!({"id": 7, "revision": 1, "name": "Zebulon Villa"}), PlaceDropped::MissingId),
            (json!({"id": "pl-1", "name": "Zebulon Villa"}), PlaceDropped::BadRevision),
            (json!({"id": "pl-1", "revision": "2", "name": "Zebulon Villa"}), PlaceDropped::BadRevision),
            (json!({"id": "pl-1", "revision": 0, "name": "Zebulon Villa"}), PlaceDropped::BadRevision),
            (json!({"id": "pl-1", "revision": 1, "name": long}), PlaceDropped::NameTooLong),
            (json!({"id": "pl-1", "revision": 1, "name": "Zebulon\nVilla"}), PlaceDropped::BlankOrMultiLineName),
            (json!({"id": "pl-1", "revision": 1, "name": "  "}), PlaceDropped::BlankOrMultiLineName),
        ];
        for (v, want) in cases {
            let mut i = with_place(v);
            let before = i.clone();
            assert_eq!(clean_place(&mut i), Some(want));
            assert!(i.place.is_none());
            // Everything else in the row is kept.
            assert_eq!(Input { place: None, ..before }, i);
            assert!(!want.as_str().to_lowercase().contains("zebulon"));
        }
    }
}
