//! Tally integration over its local XML-over-HTTP API.
//!
//! Tally (Prime / ERP 9) listens on http://localhost:9000 by default and
//! accepts `<ENVELOPE>` XML bodies for both exporting masters (companies,
//! ledgers, voucher types) and importing vouchers. Everything stays on the
//! local machine / LAN; there is no internet dependency.
//!
//! **Identity:** every `TallyClient` method takes a *company GUID* and resolves
//! the company's current name (the XML API addresses companies by name). A
//! write takes every name it needs from a fresh [`LiveMasters`] snapshot keyed
//! by GUID, so renaming anything in Tally never breaks a write.

mod client;
pub mod xml;

pub use client::{LiveMasters, MasterSet, Probe, Startup, TallyClient};
#[cfg(test)]
pub use client::LiveCompany;
