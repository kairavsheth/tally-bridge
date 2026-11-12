//! Mobile sync (LAN protocol with the txnTracker Android app).
//!
//! Phase 3a: only the pure wire types live here. The TLS daemon, mDNS and
//! spool arrive in phase 3b.

// Nothing consumes these types until the daemon lands.
#![allow(dead_code)]

pub mod protocol;
