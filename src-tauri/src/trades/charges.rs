//! Charge-label normalization: brokers print the same levies under many
//! names; the normalized `kind` drives expense-ledger matching and keeps the
//! breakdown comparable across brokers. The raw label is always preserved.

/// Normalize a printed charge label to a stable kind.
///
/// Order matters for two reasons:
/// - A **GST** label enumerates what GST is charged *on* ("IGST (18% on
///   Brokerage, … SEBI turnover fees and IPFT charges)"), so it contains
///   "brokerage"/"sebi"/"ipft" as substrings — but it always contains "gst"
///   (or is "UTT"), and no non-GST charge does, so GST is tested first.
/// - NJ wraps every levy as "Taxable Value Of Supply (X)", and its "Sebitoc"
///   / "Ipftoc" qualifiers both contain "toc", so the more specific
///   `sebi`/`ipft` are tested before the exchange/`toc` catch-all.
pub fn charge_kind(name: &str) -> &'static str {
    let l = name.to_lowercase();
    if l.contains("igst") || l.contains("integrated gst") {
        "gstIgst"
    } else if l.contains("cgst") || l.contains("central gst") {
        "gstCgst"
    } else if l.contains("sgst") || l.contains("state gst") {
        "gstSgst"
    } else if l.contains("utgst") || l.contains("utt") || l.contains("union territory") {
        "gstUtgst"
    } else if l.contains("gst") {
        "gstIgst"
    } else if l.contains("stt") || l.contains("securities transaction") {
        "stt"
    } else if l.contains("stamp") {
        "stampDuty"
    } else if l.contains("demat") || l.contains("dp charge") || l.contains("dp chgs") {
        "demat"
    } else if l.contains("sebi") {
        "sebi"
    } else if l.contains("ipft") || l.contains("ipf ") || l.contains("(ipf") {
        "ipft"
    } else if l.contains("clearing") {
        "clearing"
    } else if l.contains("exchange transaction")
        || l.contains("transaction charge")
        || l.contains("turnover charge")
        || l.contains("toc")
    {
        "exchangeTxn"
    } else if l.contains("brokerage") {
        "brokerage"
    } else {
        "other"
    }
}

/// Labels that are totals, not levies — they must not become charge rows.
/// The pay-in/pay-out obligation is the net trade value; the net amount is
/// stored as the group's `net_obligation`.
pub fn is_total_label(name: &str) -> bool {
    let l = name.to_lowercase();
    l.contains("pay in") && l.contains("obligation")
        || l.contains("pay in/pay out")
        || l.contains("net amount receivable")
        || l.contains("net amount payable")
        // NJ prints per-line "Taxable Value Of Supply (X)" charges and then a
        // "Total Taxable Value Of Supply (3)" that sums them — exclude the sum.
        || l.contains("total taxable value of supply")
}

/// The pay-in/pay-out obligation line (the net trade value before levies),
/// kept for the reconciliation check but not emitted as a charge.
pub fn is_obligation_label(name: &str) -> bool {
    let l = name.to_lowercase();
    l.contains("pay in") && l.contains("obligation") || l.contains("pay in/pay out")
}

/// The label carrying the net receivable/(payable) figure.
pub fn is_net_label(name: &str) -> bool {
    let l = name.to_lowercase();
    l.contains("net amount receivable") || l.contains("net amount payable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_across_brokers() {
        assert_eq!(charge_kind("Brokerage"), "brokerage");
        assert_eq!(charge_kind("Taxable value of Supply (Brokerage) (₹)"), "brokerage");
        assert_eq!(charge_kind("Securities Transaction Tax"), "stt");
        assert_eq!(charge_kind("STT"), "stt");
        assert_eq!(charge_kind("Stamp Duty"), "stampDuty");
        assert_eq!(charge_kind("Integrated GST"), "gstIgst");
        assert_eq!(charge_kind("IGST"), "gstIgst");
        assert_eq!(charge_kind("Central GST"), "gstCgst");
        assert_eq!(charge_kind("State GST"), "gstSgst");
        assert_eq!(charge_kind("UTGST"), "gstUtgst");
        assert_eq!(charge_kind("Exchange Transaction Charges"), "exchangeTxn");
        assert_eq!(charge_kind("SEBI Turnover Fees"), "sebi");
        assert_eq!(charge_kind("Clearing Charges"), "clearing");
        assert_eq!(charge_kind("Other Charges"), "other");
    }

    #[test]
    fn nj_supply_wrapped_labels_key_off_the_qualifier() {
        // NJ wraps each levy as "Taxable Value Of Supply (X)"; the qualifier
        // decides the kind, and Sebitoc/Ipftoc must not be read as "toc".
        assert_eq!(charge_kind("Taxable Value Of Supply (Demat Chgs)"), "demat");
        assert_eq!(charge_kind("Taxable Value Of Supply (Toc Nse Exchange)"), "exchangeTxn");
        assert_eq!(charge_kind("Taxable Value Of Supply (Brokerage)"), "brokerage");
        assert_eq!(charge_kind("Taxable Value Of Supply (Ipftoc)"), "ipft");
        assert_eq!(charge_kind("Taxable Value Of Supply (Sebitoc)"), "sebi");
        assert_eq!(charge_kind("Taxable Value Of Supply (Rounding1)"), "other");
        assert_eq!(charge_kind("IGST* RATE:18% AMOUNT (RS.)"), "gstIgst");
        assert_eq!(charge_kind("Securities Transactions Tax (Rs.)"), "stt");
        // Groww's IPFT + UTT.
        assert_eq!(charge_kind("IPFT Charges"), "ipft");
        assert_eq!(charge_kind("UTT"), "gstUtgst");
    }

    #[test]
    fn totals_are_not_charges() {
        assert!(is_total_label("PAY IN / PAY OUT OBLIGATION"));
        assert!(is_total_label("Net amount Receivable by Client / (Payable by Client)"));
        assert!(is_total_label("Total Taxable Value Of Supply (3)"));
        assert!(is_obligation_label("Pay In/Pay Out Obligation"));
        assert!(!is_obligation_label("Net Amount Receivable/Payable By Client"));
        assert!(is_net_label("Net amount receivable/(payable) by client (₹)"));
        assert!(!is_total_label("Brokerage"));
    }
}
