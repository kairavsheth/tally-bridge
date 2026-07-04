//! Tally integration over its local XML-over-HTTP API.
//!
//! Tally (Prime / ERP 9) listens on http://localhost:9000 by default and
//! accepts `<ENVELOPE>` XML bodies for both exporting masters (companies,
//! ledgers, voucher types) and importing vouchers. Everything stays on the
//! local machine / LAN; there is no internet dependency.

mod client;
pub mod xml;

pub use client::TallyClient;
