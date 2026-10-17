//! Bank / card entry classification (pure): the Day Book domain of the
//! assignment learner. `narration` reads bank narrations (channel,
//! counterparty, handles) and learns narration templates; `classify` is the
//! learner adapter (slots, features, feasibility, review status). DB context
//! in `db::daybook`, commands in `commands::bank_classify`. Design:
//! `docs/daybook-classifier.md`.

pub mod classify;
pub mod narration;
pub mod seed;
