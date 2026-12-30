//! Import reconciliation logic: confirming the statement's account against
//! the chosen ledger, computing idempotency keys, verifying balances, and
//! spotting contra (same-company) and fund-transfer (cross-company)
//! inter-account transfer candidates.
//!
//! Everything here is pure given its inputs; the command layer supplies DB
//! and Tally context (existing entries, the ledger's bank account number).

pub mod account;
pub mod balance;
pub mod card_fees;
pub mod card_refunds;
pub mod cash;
pub mod contra;
pub mod dedupe;
pub mod entity;
pub mod fund_transfer;
pub mod passbook;
pub mod splitwise;
