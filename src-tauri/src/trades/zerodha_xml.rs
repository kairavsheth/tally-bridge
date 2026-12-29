//! Parser for the contract-note XML export (`<contract_note>` root; Zerodha's
//! console emits this shape). One `<contract>` = one trade group: its trades
//! share the contract's grand-total charges. The per-trade `<charges>` blocks
//! in this export are empty placeholders (`None` values), so charges always
//! come from the contract's grand totals.

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::error::{Error, Result};
use crate::models::{TradeCharge, TradeLine};
use crate::trades::{charges, value, ParsedTradeFile, ParsedTradeGroup};

pub fn parse(text: &str) -> Result<ParsedTradeFile> {
    if !text.contains("<contract_note") {
        return Err(Error::InvalidInput(
            "not a contract-note XML export (missing <contract_note> root)".into(),
        ));
    }

    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);

    let mut out = ParsedTradeFile::default();

    // Element path from the root, e.g. contract_note/contracts/contract/id.
    let mut path: Vec<String> = Vec::new();
    let mut cur: Option<Contract> = None;
    let mut cur_trade: Option<Trade> = None;
    let mut ident: (String, String) = Default::default();
    let mut total: (String, String) = Default::default();

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::InvalidInput(format!("contract-note XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(el)) => {
                let name = String::from_utf8_lossy(el.name().as_ref()).into_owned();
                path.push(name.clone());
                match name.as_str() {
                    "contract" if at(&path, &["contracts", "contract"]) => {
                        cur = Some(Contract::default());
                    }
                    "trade" if at(&path, &["trades", "trade"]) => {
                        let mut t = Trade::default();
                        for a in el.attributes().flatten() {
                            let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
                            let val = String::from_utf8_lossy(&a.value).into_owned();
                            if key == "instrument_id" {
                                t.instrument = val;
                            } else if key == "segment_id" {
                                t.segment = val;
                            }
                        }
                        cur_trade = Some(t);
                    }
                    "identity" => ident = Default::default(),
                    "grandtotal" => total = Default::default(),
                    _ => {}
                }
            }
            Ok(Event::Empty(_)) => {}
            Ok(Event::Text(t)) => {
                let text = t.unescape().unwrap_or_default().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                if let Some(c) = cur.as_mut() {
                    if let Some(tr) = cur_trade.as_mut() {
                        // Only the trade's own fields: a trade can carry its
                        // own <charges><charge><id/type/value> children, which
                        // must not overwrite the trade's id, type or value.
                        if path.len() >= 2 && path[path.len() - 2] == "trade" {
                            tr.field(path.last().map(String::as_str).unwrap_or(""), &text);
                        }
                    } else if at(&path, &["contract", "id"]) {
                        c.id = text;
                    } else if at(&path, &["contract", "timestamp"]) {
                        c.date = text;
                    } else if at(&path, &["issuer", "name"]) && c.issuer.is_empty() {
                        c.issuer = text;
                    } else if at(&path, &["client", "name"]) {
                        c.client = text;
                    } else if at(&path, &["identity", "name"]) {
                        ident.0 = text;
                    } else if at(&path, &["identity", "value"]) {
                        ident.1 = text;
                    } else if at(&path, &["grandtotal", "name"]) {
                        total.0 = text;
                    } else if at(&path, &["grandtotal", "value"]) {
                        total.1 = text;
                    }
                }
            }
            Ok(Event::End(el)) => {
                let name = String::from_utf8_lossy(el.name().as_ref()).into_owned();
                match name.as_str() {
                    "trade" => {
                        if let (Some(c), Some(t)) = (cur.as_mut(), cur_trade.take()) {
                            c.trades.push(t);
                        }
                    }
                    "identity" => {
                        // The client's UCC is the demat/account identity. Only
                        // identities inside <client> matter (the issuer has
                        // its own SEBI/PAN identities).
                        if let Some(c) = cur.as_mut() {
                            if path.iter().any(|p| p == "client") && ident.0.eq_ignore_ascii_case("ucc") {
                                c.ucc = ident.1.clone();
                            }
                        }
                    }
                    "grandtotal" => {
                        if let Some(c) = cur.as_mut() {
                            c.totals.push(total.clone());
                        }
                    }
                    "contract" => {
                        if let Some(c) = cur.take() {
                            finish_contract(c, &mut out);
                        }
                    }
                    _ => {}
                }
                path.pop();
            }
            _ => {}
        }
        buf.clear();
    }

    if out.groups.is_empty() && out.warnings.is_empty() {
        out.warnings.push("no contracts with trades found in the XML".into());
    }
    Ok(out)
}

/// True when the current element path ends with `suffix`.
fn at(path: &[String], suffix: &[&str]) -> bool {
    path.len() >= suffix.len()
        && path[path.len() - suffix.len()..].iter().zip(suffix).all(|(a, b)| a == b)
}

#[derive(Default)]
struct Contract {
    id: String,
    date: String,
    issuer: String,
    client: String,
    ucc: String,
    trades: Vec<Trade>,
    totals: Vec<(String, String)>,
}

#[derive(Default)]
struct Trade {
    instrument: String,
    segment: String,
    id: String,
    order_id: String,
    exchange: String,
    typ: String,
    quantity: String,
    average_price: String,
    value: String,
}

impl Trade {
    fn field(&mut self, tag: &str, text: &str) {
        if text == "None" {
            return;
        }
        match tag {
            "id" => self.id = text.into(),
            "order_id" => self.order_id = text.into(),
            "exchange" => self.exchange = text.into(),
            "type" => self.typ = text.into(),
            "quantity" => self.quantity = text.into(),
            "average_price" => self.average_price = text.into(),
            "value" => self.value = text.into(),
            _ => {}
        }
    }
}

/// "NSE:JUBLPHARMA - EQ / INE700A01033" -> (symbol, isin).
fn split_instrument(instrument: &str) -> (String, Option<String>) {
    let after_exchange = instrument.split_once(':').map(|(_, r)| r).unwrap_or(instrument);
    let (sym_part, isin_part) = match after_exchange.rsplit_once('/') {
        Some((s, i)) => (s, Some(i.trim().to_string()).filter(|x| !x.is_empty())),
        None => (after_exchange, None),
    };
    let symbol = sym_part.split(" - ").next().unwrap_or(sym_part).trim().to_string();
    (symbol, isin_part)
}

fn finish_contract(c: Contract, out: &mut ParsedTradeFile) {
    if out.broker.is_empty() && !c.issuer.is_empty() {
        out.broker = crate::trades::broker_slug(&c.issuer);
    }
    let Some(date) = value::parse_date(&c.date) else {
        out.warnings.push(format!("contract {}: unreadable date '{}' — skipped", c.id, c.date));
        return;
    };

    let mut lines = Vec::new();
    for t in &c.trades {
        let (symbol, isin) = split_instrument(&t.instrument);
        let qty = value::parse_qty(&t.quantity);
        let (Some(qty), Some(rate)) = (qty, value::parse_rate(&t.average_price)) else {
            continue; // placeholder rows (the export pads with empties)
        };
        let action = match t.typ.trim() {
            "S" | "s" => "sell",
            "B" | "b" => "buy",
            _ if qty < 0 => "sell",
            _ => "buy",
        };
        let amount = value::parse_paise(&t.value)
            .map(i64::abs)
            .unwrap_or_else(|| (qty.abs() * rate + 50) / 100);
        lines.push(TradeLine {
            id: 0,
            isin,
            stock_item_guid: None,
            stock_item: symbol.clone(),
            symbol,
            security_name: None,
            action: action.into(),
            corporate_action: None,
            quantity: qty.abs(),
            rate,
            amount,
            exchange: Some(t.exchange.clone()).filter(|e| !e.is_empty()).or_else(|| {
                Some(t.segment.trim().to_string()).filter(|s| !s.is_empty())
            }),
            order_no: Some(t.order_id.clone()).filter(|o| !o.is_empty()),
            trade_ref: Some(t.id.clone()).filter(|i| !i.is_empty()),
            dedupe_key: String::new(),
        });
    }
    if lines.is_empty() {
        return; // a note with no priced trades (e.g. pure F&O settlement) — nothing to import
    }

    let mut group_charges = Vec::new();
    let mut net_obligation = None;
    let mut obligation = None;
    for (name, val) in &c.totals {
        let Some(paise) = value::parse_paise(val) else { continue };
        // Zerodha's XML prints the obligation and the net from the client's
        // side as "payable" (a buy note: both positive; a sell note: both
        // negative). Internally positive = receivable by the client, so both
        // are negated. Charges are printed as a positive cost and keep their
        // sign.
        if charges::is_net_label(name) {
            net_obligation = Some(-paise);
            continue;
        }
        if charges::is_obligation_label(name) {
            obligation = Some(-paise);
            continue;
        }
        if charges::is_total_label(name) || paise == 0 {
            continue;
        }
        let kind = charges::charge_kind(name).to_string();
        group_charges.push(TradeCharge {
            deductible: crate::trades::charge_deductible_default(&kind),
            split_method: crate::trades::charge_split_default(&kind).into(),
            split_custom: None,
            id: 0,
            kind,
            name: name.clone(),
            // Keep the printed sign: a charge is usually a positive cost, but
            // a rounding/rebate line can be a negative credit — not always a
            // debit.
            amount: paise,
            ledger_guid: None,
            ledger_name: None,
        });
    }

    out.groups.push(ParsedTradeGroup {
        investor: c.client,
        demat: Some(c.ucc).filter(|u| !u.is_empty()),
        trade_date: date,
        contract_no: Some(c.id).filter(|i| !i.is_empty()),
        trades: lines,
        charges: group_charges,
        net_obligation,
        obligation,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<contract_note version="0.1">
  <contracts>
    <contract>
      <id>CNT-23/24-130875557</id>
      <name>CONTRACT NOTE CUM BILL</name>
      <timestamp>2023-10-10</timestamp>
      <issuer>
        <name>Zerodha Broking Limited</name>
        <locations><location><name>Zerodha Broking Limited</name></location></locations>
        <identities><identity><name>PAN of Trading Member</name><value>XXX</value></identity></identities>
      </issuer>
      <client>
        <name>TEST CLIENT</name>
        <identities>
          <identity><name>PAN</name><value>ABCDE1234F</value></identity>
          <identity segment_id="Equity / Derivatives"><name>UCC</name><value>GX6889</value></identity>
        </identities>
      </client>
      <trades>
        <trade segment_id="NSE-EQ " instrument_id="NSE:JUBLPHARMA - EQ / INE700A01033">
          <id>42756639</id>
          <order_id>1200000017707319</order_id>
          <timestamp>11:58:32</timestamp>
          <exchange>NSE</exchange>
          <type>S</type>
          <quantity>-10</quantity>
          <average_price>424.85</average_price>
          <value>-4248.5</value>
          <charges><charge><name>None</name><value>None</value></charge></charges>
        </trade>
        <trade segment_id="NSE-EQ " instrument_id="NSE:SUMICHEM - EQ / INE258G01013">
          <id>62710652</id>
          <order_id>1300000014657607</order_id>
          <timestamp>11:57:33</timestamp>
          <exchange>NSE</exchange>
          <type>S</type>
          <quantity>-40</quantity>
          <average_price>426.45</average_price>
          <value>-17058.0</value>
        </trade>
      </trades>
      <grandtotals>
        <grandtotal><name>PAY IN / PAY OUT OBLIGATION</name><type>Tax</type><value>-34064.25</value></grandtotal>
        <grandtotal><name>Brokerage</name><type>Charge</type><value>0.01</value></grandtotal>
        <grandtotal><name>Exchange Transaction Charges</name><type>Charge</type><value>1.11</value></grandtotal>
        <grandtotal><name>Clearing Charges</name><type>Charge</type><value>0.0</value></grandtotal>
        <grandtotal><name>Integrated GST</name><type>Tax</type><value>0.21</value></grandtotal>
        <grandtotal><name>Central GST</name><type>Tax</type><value>0.00</value></grandtotal>
        <grandtotal><name>Stamp Duty</name><type>Tax</type><value>0.00</value></grandtotal>
        <grandtotal><name>Net amount Receivable by Client / (Payable by Client)</name><type>Net</type><value>-34028.86</value></grandtotal>
        <grandtotal><name>Securities Transaction Tax</name><type>Tax</type><value>34.00</value></grandtotal>
      </grandtotals>
    </contract>
  </contracts>
</contract_note>"#;

    #[test]
    fn parses_contract_into_one_group() {
        let f = parse(SAMPLE).unwrap();
        assert_eq!(f.broker, "zerodha");
        assert_eq!(f.groups.len(), 1);
        let g = &f.groups[0];
        assert_eq!(g.investor, "TEST CLIENT");
        assert_eq!(g.demat.as_deref(), Some("GX6889"));
        assert_eq!(g.contract_no.as_deref(), Some("CNT-23/24-130875557"));
        assert_eq!(g.trade_date.to_string(), "2023-10-10");

        assert_eq!(g.trades.len(), 2);
        let t = &g.trades[0];
        assert_eq!(t.symbol, "JUBLPHARMA");
        assert_eq!(t.isin.as_deref(), Some("INE700A01033"));
        assert_eq!(t.action, "sell");
        assert_eq!(t.quantity, 10);
        assert_eq!(t.rate, 4_248_500);
        assert_eq!(t.amount, 424_850);

        // Zero-value and total lines are excluded; the rest keep their kinds.
        let kinds: Vec<&str> = g.charges.iter().map(|c| c.kind.as_str()).collect();
        assert_eq!(kinds, vec!["brokerage", "exchangeTxn", "gstIgst", "stt"]);
        assert_eq!(g.charges[3].amount, 3_400);
        // Printed as payable (negative here: money comes to the client);
        // stored as receivable-positive.
        assert_eq!(g.net_obligation, Some(3_402_886));
        assert_eq!(g.obligation, Some(3_406_425));
    }

    /// A buy-only note in the newer export: each trade carries its own
    /// `<charges>` block (with `<id>`, `<type>`, `<value>` children that must
    /// not overwrite the trade's), trade values are positive, and the
    /// obligation and net are printed positive (payable by the client).
    const BUY_NOTE: &str = r#"<contract_note version="0.1">
  <contracts>
    <contract>
      <id>CNT-26/27-000000001</id>
      <timestamp>2026-10-08</timestamp>
      <issuer><name>Zerodha Broking Limited</name></issuer>
      <client>
        <name>KISHAN DESAI</name>
        <identities><identity segment_id="Equity / Derivatives"><name>UCC</name><value>AB1234</value></identity></identities>
      </client>
      <trades>
        <trade segment_id="NSE-EQ" instrument_id="NSE:DUMMY - EQ / INE000A01019">
          <id>1001</id>
          <order_id>2001</order_id>
          <description>DUMMY</description>
          <exchange>NSE</exchange>
          <type>buy</type>
          <quantity>10</quantity>
          <average_price>1250.00</average_price>
          <value>12500.00</value>
          <charges><charge><id>brokerage</id><name>Brokerage</name><description>None</description><type>Charge</type><value>0.0000</value></charge></charges>
        </trade>
        <trade segment_id="NSE-EQ" instrument_id="NSE:DUMMY - EQ / INE000A01019">
          <id>1002</id>
          <order_id>2002</order_id>
          <exchange>NSE</exchange>
          <type>buy</type>
          <quantity>8</quantity>
          <average_price>1245.00</average_price>
          <value>9960.00</value>
          <charges><charge><id>brokerage</id><name>Brokerage</name><type>Charge</type><value>0.0000</value></charge></charges>
        </trade>
      </trades>
      <grandtotals>
        <grandtotal><name>PAY IN / PAY OUT OBLIGATION</name><type>Tax</type><value>22460.00</value></grandtotal>
        <grandtotal><name>Brokerage</name><type>Charge</type><value>0.01</value></grandtotal>
        <grandtotal><name>Exchange Transaction Charges</name><type>Tax</type><value>0.69</value></grandtotal>
        <grandtotal><name>Integrated GST</name><type>Tax</type><value>0.13</value></grandtotal>
        <grandtotal><name>Securities Transaction Tax</name><type>Tax</type><value>22.00</value></grandtotal>
        <grandtotal><name>SEBI Turnover Fees</name><type>Tax</type><value>0.02</value></grandtotal>
        <grandtotal><name>Stamp Duty</name><type>Tax</type><value>3.37</value></grandtotal>
        <grandtotal><name>Net amount receivable/(payable by client)</name><type>Net</type><value>22486.23</value></grandtotal>
      </grandtotals>
    </contract>
  </contracts>
</contract_note>"#;

    #[test]
    fn buy_note_with_per_trade_charges_reconciles() {
        let f = parse(BUY_NOTE).unwrap();
        let g = &f.groups[0];
        assert_eq!(g.trades.len(), 2);
        let t = &g.trades[0];
        assert_eq!(t.action, "buy");
        assert_eq!(t.quantity, 10);
        assert_eq!(t.amount, 1_250_000);
        assert_eq!(t.trade_ref.as_deref(), Some("1001"));
        assert_eq!(g.trades[1].amount, 996_000);
        // Payable: negative internally; charges (26.22) on top of the
        // purchase, the net one paisa off from rounding.
        assert_eq!(g.obligation, Some(-2_246_000));
        assert_eq!(g.net_obligation, Some(-2_248_623));
        let issues = crate::trades::reconcile::check(&f);
        assert!(issues.is_empty(), "{issues:?}");

        // A wrong net is still caught.
        let f = parse(&BUY_NOTE.replace("22486.23", "22436.23")).unwrap();
        assert!(!crate::trades::reconcile::check(&f).is_empty());
    }

    #[test]
    fn instrument_splitting() {
        assert_eq!(
            split_instrument("NSE:JUBLPHARMA - EQ / INE700A01033"),
            ("JUBLPHARMA".into(), Some("INE700A01033".into()))
        );
        assert_eq!(split_instrument("BSE:XYZ"), ("XYZ".into(), None));
    }

    #[test]
    fn rejects_other_xml() {
        assert!(parse("<ENVELOPE></ENVELOPE>").is_err());
    }
}
