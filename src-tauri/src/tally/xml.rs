//! Builders for Tally request envelopes and parsers for its responses.
//!
//! Tally's XML dialect is quirky (uppercase tags, `&#4; &#5;` field markers,
//! non-standard entities, amounts as signed decimal strings where a negative
//! is a debit balance). Keep all of that knowledge inside this module so the
//! rest of the app deals only in typed structs.

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::error::{Error, Result};
use crate::group_roles;
use crate::models::{TallyCompany, TallyLedger};

/// XML tag names for the LINKEDCOMPANY/LINKEDLEDGER UDFs added via TDL
/// (verified on a live Tally; every read/write of the fields goes through
/// these constants).
const LINKED_COMPANY_TAG: &str = "LINKEDCOMPANY";
const LINKED_LEDGER_TAG: &str = "LINKEDLEDGER";
/// The add-on card ledger's parent card (`tdl/LedgerMappingUDFs.tdl`).
const PARENT_CARD_LEDGER_TAG: &str = "PARENTCARDLEDGER";

/// Escape text for inclusion in a Tally XML body.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A master name as a **TDL string literal**, XML-escaped, for elements Tally
/// evaluates as a formula (`CHILDOF` is the only one we send). Unquoted, a
/// name is parsed as a formula — "Yes Bank Ltd." starts with the logical
/// constant `Yes`, "63 Moons Ltd." with a number, others may hold `-`, `:`,
/// `$`, `(` … — and Tally pops a modal "Bad formula!" and stops answering.
/// Quoted, any name is a plain string. A `"` inside the name can't be written
/// in a TDL literal; it is refused (dropping it would silently match nothing).
pub fn tdl_string(name: &str) -> Result<String> {
    if name.contains('"') {
        return Err(Error::InvalidInput(format!(
            "Tally master \"{name}\" has a double quote (\") in its name, which can't be sent \
             in a Tally formula — rename it in Tally (e.g. use ' instead)"
        )));
    }
    Ok(format!("\"{}\"", escape(name)))
}

/// Envelope requesting the list of companies currently open in Tally.
pub fn companies_request() -> String {
    r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>TB List of Companies</ID>
  </HEADER>
  <BODY>
    <DESC>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="TB List of Companies" ISMODIFY="No">
            <TYPE>Company</TYPE>
            <NATIVEMETHOD>NAME</NATIVEMETHOD>
            <NATIVEMETHOD>GUID</NATIVEMETHOD>
            <NATIVEMETHOD>BOOKSFROM</NATIVEMETHOD>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#
        .to_string()
}

/// Envelope requesting the ledgers of a company, with the fields we need to
/// identify a bank account (GUID, parent group, `<BANKDETAILS>` account
/// number, opening/closing balances) plus the LINKEDCOMPANY/LINKEDLEDGER
/// UDFs used for intercompany account linking.
pub fn ledgers_request(company: &str) -> String {
    ledgers_request_for(company, None)
}

/// [`ledgers_request`] for the one-day period `as_of`: a **balance-sheet**
/// ledger's (bank / OD / cash) `CLOSINGBALANCE` is then its balance at the
/// close of that day — every voucher dated on/before it, carried across
/// financial years (the statement-import opening check anchors on the day
/// before a statement's first transaction). **Verified against a live Tally
/// (ERP 9, Dummy company) on 2026-10-17**: a Bank-OD ledger matched opening +
/// voucher lines to the paisa on all 89 days probed (before, during and after
/// its activity, into the next FY; a date before the books begin gives
/// `0.00`). An **income/expense** ledger's `CLOSINGBALANCE` over this period is
/// only that day's movement — never use this for P&L ledgers. Not checked: a
/// ledger with a non-zero opening balance asked about a date before the books
/// begin.
pub fn ledgers_request_as_of(company: &str, as_of: chrono::NaiveDate) -> String {
    ledgers_request_for(company, Some(as_of))
}

fn ledgers_request_for(company: &str, as_of: Option<chrono::NaiveDate>) -> String {
    let period = as_of
        .map(|d| {
            let d = d.format("%Y%m%d");
            format!(
                "\n        <SVFROMDATE TYPE=\"Date\">{d}</SVFROMDATE>\n        <SVTODATE TYPE=\"Date\">{d}</SVTODATE>"
            )
        })
        .unwrap_or_default();
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>TB List of Ledgers</ID>
  </HEADER>
  <BODY>
    <DESC>
      <STATICVARIABLES>
        <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>{period}
      </STATICVARIABLES>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="TB List of Ledgers" ISMODIFY="No">
            <TYPE>Ledger</TYPE>
            <NATIVEMETHOD>NAME</NATIVEMETHOD>
            <NATIVEMETHOD>GUID</NATIVEMETHOD>
            <NATIVEMETHOD>PARENT</NATIVEMETHOD>
            <NATIVEMETHOD>BANKDETAILS</NATIVEMETHOD>
            <NATIVEMETHOD>OPENINGBALANCE</NATIVEMETHOD>
            <NATIVEMETHOD>CLOSINGBALANCE</NATIVEMETHOD>
            <NATIVEMETHOD>{LINKED_COMPANY_TAG}</NATIVEMETHOD>
            <NATIVEMETHOD>{LINKED_LEDGER_TAG}</NATIVEMETHOD>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#,
        company = escape(company)
    )
}

/// Envelope requesting a name-only master collection of a company (stock
/// items, godowns, groups). Same shape as the ledgers request: NAME + GUID +
/// PARENT (the group a stock item / group sits under — what the user's group
/// roles classify by; see [`group_roles`]). Verified on a live Tally.
fn masters_request(company: &str, id: &str, object_type: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>{id}</ID>
  </HEADER>
  <BODY>
    <DESC>
      <STATICVARIABLES>
        <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
      </STATICVARIABLES>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="{id}" ISMODIFY="No">
            <TYPE>{object_type}</TYPE>
            <NATIVEMETHOD>NAME</NATIVEMETHOD>
            <NATIVEMETHOD>GUID</NATIVEMETHOD>
            <NATIVEMETHOD>PARENT</NATIVEMETHOD>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#,
        company = escape(company)
    )
}

pub fn stock_items_request(company: &str) -> String {
    masters_request(company, "TB List of StockItems", "Stock Item")
}

pub fn godowns_request(company: &str) -> String {
    masters_request(company, "TB List of Godowns", "Godown")
}

/// Stock groups of a company (the new-stock-item group picker). **Verified
/// against a live Tally** (`StockGroup` collection → `<STOCKGROUP NAME=…>`).
pub fn stock_groups_request(company: &str) -> String {
    masters_request(company, "TB List of StockGroups", "StockGroup")
}

/// Account groups of a company with their parent group — the tree a ledger
/// role picked at a group extends down through (subgroups). Parsed with
/// `parse_masters(xml, "GROUP")`.
pub fn account_groups_request(company: &str) -> String {
    masters_request(company, "TB List of Groups", "Group")
}

/// Account groups with their parent and Tally's own **IsRevenue** (does the
/// group hold income / expense heads — true for a user-made primary group of
/// Income / Expense nature, and whatever a reserved group was renamed to).
/// Parsed by [`parse_group_natures`]. Not yet verified against a live Tally.
pub fn group_natures_request(company: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>TB Report Groups</ID>
  </HEADER>
  <BODY>
    <DESC>
      <STATICVARIABLES>
        <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
      </STATICVARIABLES>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="TB Report Groups" ISMODIFY="No">
            <TYPE>Group</TYPE>
            <NATIVEMETHOD>NAME</NATIVEMETHOD>
            <NATIVEMETHOD>PARENT</NATIVEMETHOD>
            <NATIVEMETHOD>ISREVENUE</NATIVEMETHOD>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#,
        company = escape(company)
    )
}

/// One account group as [`group_natures_request`] reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GroupNature {
    pub name: String,
    /// Empty for a primary group.
    pub parent: String,
    /// Tally's IsRevenue; `None` when Tally didn't send it.
    pub revenue: Option<bool>,
}

/// Parse [`group_natures_request`]'s reply (`<GROUP NAME=…>` with `PARENT` /
/// `ISREVENUE` children).
pub fn parse_group_natures(xml: &str) -> Result<Vec<GroupNature>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut out = Vec::new();
    let mut buf = Vec::new();
    let mut cur: Option<GroupNature> = None;
    let mut g_depth = 0usize;
    let mut depth = 0usize;
    let mut field: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed group XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                depth += 1;
                let tag = local_name(e.name().as_ref());
                if tag == "GROUP" && cur.is_none() {
                    g_depth = depth;
                    cur = Some(GroupNature { name: attr(&e, "NAME").unwrap_or_default(), ..Default::default() });
                } else if cur.is_some() && depth == g_depth + 1 {
                    field = Some(tag);
                }
            }
            Ok(Event::Text(t)) => {
                let (Some(g), Some(f)) = (cur.as_mut(), field.as_deref()) else { continue };
                let val = t.unescape().unwrap_or_default().trim().to_string();
                match f {
                    "NAME" if g.name.is_empty() => g.name = val,
                    "PARENT" => {
                        let p = val.trim_matches(|c: char| c.is_control() || c.is_whitespace());
                        if !p.eq_ignore_ascii_case("primary") {
                            g.parent = p.to_string();
                        }
                    }
                    "ISREVENUE" => g.revenue = tally_bool(&val),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "GROUP" && depth == g_depth {
                    if let Some(g) = cur.take().filter(|g| !g.name.is_empty()) {
                        out.push(g);
                    }
                }
                field = None;
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// CREATE a stock item shaped like the user's existing investment stock items
/// — **taken from a live Tally export** of every company's Shares / ETF items,
/// which are all identical apart from the group: `Nos`, batch-wise with a
/// manufacturing date (the batch name + `MFDON` the FIFO relies on), Avg. Cost
/// / Avg. Price, GST "Applicable" (`&#4;` is Tally's own marker for the
/// built-in value, exported that way), goods. Plus the NSE / BSE ticker UDFs
/// of the Tally Bridge TDL.
pub fn create_stock_item_envelope(company: &str, name: &str, group: &str, nse: &str, bse: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <TALLYREQUEST>Import Data</TALLYREQUEST>
  </HEADER>
  <BODY>
    <IMPORTDATA>
      <REQUESTDESC>
        <REPORTNAME>All Masters</REPORTNAME>
        <STATICVARIABLES>
          <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
        </STATICVARIABLES>
      </REQUESTDESC>
      <REQUESTDATA>
        <TALLYMESSAGE xmlns:UDF="TallyUDF">
          <STOCKITEM NAME="{name}" ACTION="Create">
            <NAME.LIST TYPE="String">
              <NAME>{name}</NAME>
            </NAME.LIST>
            <PARENT>{group}</PARENT>
            <GSTAPPLICABLE>&#4; Applicable</GSTAPPLICABLE>
            <GSTTYPEOFSUPPLY>Goods</GSTTYPEOFSUPPLY>
            <COSTINGMETHOD>Avg. Cost</COSTINGMETHOD>
            <VALUATIONMETHOD>Avg. Price</VALUATIONMETHOD>
            <BASEUNITS>Nos</BASEUNITS>
            <ISCOSTCENTRESON>No</ISCOSTCENTRESON>
            <ISBATCHWISEON>Yes</ISBATCHWISEON>
            <ISPERISHABLEON>No</ISPERISHABLEON>
            <HASMFGDATE>Yes</HASMFGDATE>
            <IGNORENEGATIVESTOCK>No</IGNORENEGATIVESTOCK>
            <IGNOREBATCHES>No</IGNOREBATCHES>
            <IGNOREGODOWNS>No</IGNOREGODOWNS>
            <DENOMINATOR> 1</DENOMINATOR>
            {nse}
            {bse}
          </STOCKITEM>
        </TALLYMESSAGE>
      </REQUESTDATA>
    </IMPORTDATA>
  </BODY>
</ENVELOPE>"#,
        company = escape(company),
        name = escape(name),
        group = escape(group),
        nse = udf_xml(NSE_UDF, NSE_UDF_INDEX, nse),
        bse = udf_xml(BSE_UDF, BSE_UDF_INDEX, bse),
    )
}

/// The user-defined fields holding a stock item's NSE and BSE tickers, added
/// by the Tally Bridge TDL (`tdl/TallyBridgeTickers.txt`). Tally exports a UDF
/// as `<UDF:TBNSE.LIST …><UDF:TBNSE …>RELIANCE</UDF:TBNSE></UDF:TBNSE.LIST>`;
/// `local_name` drops the `UDF:` prefix, so the parser keys on the bare names.
pub const NSE_UDF: &str = "TBNSE";
pub const BSE_UDF: &str = "TBBSE";
/// Their UDF indexes (must match the TDL) — needed to write them back.
const NSE_UDF_INDEX: u32 = 28461;
const BSE_UDF_INDEX: u32 = 28462;

/// A stock item's ticker fields (blank → `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockTickers {
    pub name: String,
    pub nse: Option<String>,
    pub bse: Option<String>,
}

/// Envelope requesting every stock item of a company with its NSE/BSE ticker
/// fields (the UDFs fetched as methods, the way the ledger request fetches
/// LINKEDCOMPANY). Verified on a live Tally.
pub fn stock_tickers_request(company: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>TB StockItem Tickers</ID>
  </HEADER>
  <BODY>
    <DESC>
      <STATICVARIABLES>
        <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
      </STATICVARIABLES>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="TB StockItem Tickers" ISMODIFY="No">
            <TYPE>StockItem</TYPE>
            <NATIVEMETHOD>Name</NATIVEMETHOD>
            <NATIVEMETHOD>{NSE_UDF}</NATIVEMETHOD>
            <NATIVEMETHOD>{BSE_UDF}</NATIVEMETHOD>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#,
        company = escape(company)
    )
}

/// Parse the stock-item tickers response: every stock item, tickers trimmed
/// and upper-cased.
pub fn parse_stock_tickers(xml: &str) -> Result<Vec<StockTickers>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut out = Vec::new();
    let mut in_item = false;
    let mut attr_name: Option<String> = None;
    let mut cur = StockTickers { name: String::new(), nse: None, bse: None };
    let mut field: Option<String> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed stock-item tickers XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "STOCKITEM" {
                    in_item = true;
                    attr_name = attr(&e, "NAME");
                    cur = StockTickers { name: String::new(), nse: None, bse: None };
                } else if in_item {
                    field = Some(t);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    if !val.is_empty() {
                        match f {
                            "NAME" if cur.name.is_empty() => cur.name = val,
                            f if f == NSE_UDF => cur.nse = Some(val.to_ascii_uppercase()),
                            f if f == BSE_UDF => cur.bse = Some(val.to_ascii_uppercase()),
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "STOCKITEM" {
                    // The NAME attribute first (see parse_ledgers).
                    if let Some(n) = attr_name.take().filter(|n| !n.is_empty()) {
                        cur.name = n;
                    }
                    if !cur.name.is_empty() {
                        out.push(std::mem::replace(&mut cur, StockTickers { name: String::new(), nse: None, bse: None }));
                    }
                    in_item = false;
                }
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// A stock item's batch settings, as Tally holds them (`None` = Tally didn't
/// send the field). The trade push writes every inventory line with a
/// `BATCHALLOCATIONS.LIST` (batch name + manufacturing date): an item that
/// isn't batch-wise drops them, so the FIFO lots never land in Tally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockBatchSettings {
    pub guid: String,
    pub name: String,
    /// "Maintain in batches" (`ISBATCHWISEON`).
    pub batch_wise: Option<bool>,
    /// "Track date of manufacturing" (`HASMFGDATE`).
    pub mfg_date: Option<bool>,
}

/// Envelope requesting every stock item of a company with its batch settings.
/// **Not yet verified against a live Tally** — same collection shape as the
/// stock items request; the field names are the ones the verified stock-item
/// CREATE envelope writes.
pub fn stock_batch_settings_request(company: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>TB StockItem Batch Settings</ID>
  </HEADER>
  <BODY>
    <DESC>
      <STATICVARIABLES>
        <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
      </STATICVARIABLES>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="TB StockItem Batch Settings" ISMODIFY="No">
            <TYPE>Stock Item</TYPE>
            <NATIVEMETHOD>NAME</NATIVEMETHOD>
            <NATIVEMETHOD>GUID</NATIVEMETHOD>
            <NATIVEMETHOD>ISBATCHWISEON</NATIVEMETHOD>
            <NATIVEMETHOD>HASMFGDATE</NATIVEMETHOD>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#,
        company = escape(company)
    )
}

fn tally_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parse the batch-settings response (stock items without a GUID are skipped).
pub fn parse_stock_batch_settings(xml: &str) -> Result<Vec<StockBatchSettings>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut out = Vec::new();
    let mut cur: Option<StockBatchSettings> = None;
    let mut field: Option<String> = None;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed stock item XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "STOCKITEM" {
                    cur = Some(StockBatchSettings {
                        guid: String::new(),
                        name: attr(&e, "NAME").unwrap_or_default(),
                        batch_wise: None,
                        mfg_date: None,
                    });
                } else if cur.is_some() {
                    field = Some(t);
                }
            }
            Ok(Event::Text(t)) => {
                if let (Some(item), Some(f)) = (cur.as_mut(), field.as_deref()) {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    match f {
                        "NAME" if item.name.is_empty() => item.name = val,
                        "GUID" => item.guid = val,
                        "ISBATCHWISEON" => item.batch_wise = tally_bool(&val),
                        "HASMFGDATE" => item.mfg_date = tally_bool(&val),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                if local_name(e.name().as_ref()) == "STOCKITEM" {
                    if let Some(item) = cur.take() {
                        if !item.guid.is_empty() {
                            out.push(item);
                        }
                    }
                }
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// One UDF value in Tally's import shape (the shape it exports).
fn udf_xml(tag: &str, index: u32, value: &str) -> String {
    format!(
        "<UDF:{tag}.LIST DESC=\"`{tag}`\" ISLIST=\"YES\" TYPE=\"String\" INDEX=\"{index}\"><UDF:{tag} DESC=\"`{tag}`\">{}</UDF:{tag}></UDF:{tag}.LIST>",
        escape(value)
    )
}

/// ALTER a stock item's NSE/BSE ticker fields (blank clears one). The UDFs
/// are written in the shape Tally exports them (verified on a live Tally).
pub fn alter_stock_tickers_envelope(company: &str, stock_item: &str, nse: &str, bse: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <TALLYREQUEST>Import Data</TALLYREQUEST>
  </HEADER>
  <BODY>
    <IMPORTDATA>
      <REQUESTDESC>
        <REPORTNAME>All Masters</REPORTNAME>
        <STATICVARIABLES>
          <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
        </STATICVARIABLES>
      </REQUESTDESC>
      <REQUESTDATA>
        <TALLYMESSAGE xmlns:UDF="TallyUDF">
          <STOCKITEM NAME="{item}" ACTION="Alter">
            {nse}
            {bse}
          </STOCKITEM>
        </TALLYMESSAGE>
      </REQUESTDATA>
    </IMPORTDATA>
  </BODY>
</ENVELOPE>"#,
        company = escape(company),
        item = escape(stock_item),
        nse = udf_xml(NSE_UDF, NSE_UDF_INDEX, nse),
        bse = udf_xml(BSE_UDF, BSE_UDF_INDEX, bse),
    )
}

/// Envelope requesting the **batch-wise holding of the given stock items as
/// of `as_of`**, per godown. **Verified against a live Tally (2026-10-17,
/// Dummy company)**: one `Batch` collection per stock item (`CHILDOF` the
/// item — a `Batch` collection without `CHILDOF` returns nothing), merged into
/// a single request by a union collection (`<COLLECTION>` children). With
/// `SVFROMDATE` = `SVTODATE` = `as_of`, a batch's `OPENINGBALANCE` /
/// `OPENINGVALUE` are its quantity / cost carried into that day — the closing
/// of everything **before** `as_of` (vouchers dated `as_of` are excluded) —
/// and a batch name held in two godowns comes back as two rows, each with its
/// `GODOWNNAME`. This replaces a `StockItem` + `BatchAllocations.*` request,
/// which only ever returned the batches typed into the stock item *master* as
/// opening balances, never batches created by vouchers.
pub fn stock_holdings_request(company: &str, items: &[String], as_of: chrono::NaiveDate) -> Result<String> {
    let date = as_of.format("%Y%m%d").to_string();
    let methods = "<NATIVEMETHOD>Name</NATIVEMETHOD><NATIVEMETHOD>Parent</NATIVEMETHOD>\
                   <NATIVEMETHOD>MfdOn</NATIVEMETHOD><NATIVEMETHOD>GodownName</NATIVEMETHOD>\
                   <NATIVEMETHOD>OpeningBalance</NATIVEMETHOD><NATIVEMETHOD>OpeningValue</NATIVEMETHOD>";
    let mut union = String::new();
    let mut parts = String::new();
    for (i, item) in items.iter().enumerate() {
        union.push_str(&format!("<COLLECTION>TBBatch{i}</COLLECTION>"));
        parts.push_str(&format!(
            "<COLLECTION NAME=\"TBBatch{i}\"><TYPE>Batch</TYPE><CHILDOF>{}</CHILDOF>{methods}</COLLECTION>\n",
            tdl_string(item)?
        ));
    }
    Ok(format!(
        r#"<ENVELOPE>
    <HEADER>
        <VERSION>1</VERSION>
        <TALLYREQUEST>Export</TALLYREQUEST>
        <TYPE>Collection</TYPE>
        <ID>TBBatchHoldings</ID>
    </HEADER>
    <BODY>
        <DESC>
            <STATICVARIABLES>
                <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
                <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
                <SVFROMDATE TYPE="Date">{date}</SVFROMDATE>
                <SVTODATE TYPE="Date">{date}</SVTODATE>
            </STATICVARIABLES>
            <TDL>
                <TDLMESSAGE>
                    <COLLECTION NAME="TBBatchHoldings">{union}</COLLECTION>
{parts}                </TDLMESSAGE>
            </TDL>
        </DESC>
    </BODY>
</ENVELOPE>"#,
        company = escape(company),
    ))
}

/// Parse the batch-holdings response into typed rows: each `<BATCH>` carries
/// `NAME`, `PARENT` (the stock item), `GODOWNNAME`, `MFDON`, `OPENINGBALANCE`
/// (quantity as of the snapshot date) and `OPENINGVALUE` (its cost, negative
/// for an asset — kept absolute in paise). A zero-balance batch contributes no
/// row.
pub fn parse_stock_holdings(xml: &str) -> Result<Vec<crate::models::StockBatchBalance>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut rows = Vec::new();
    let mut in_batch = false;
    let mut attr_name: Option<String> = None;
    let mut name: Option<String> = None;
    let mut item: Option<String> = None;
    let mut godown: Option<String> = None;
    let mut mfdon: Option<String> = None;
    let mut qty: Option<i64> = None;
    let mut value: Option<i64> = None;
    let mut field: Option<String> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed stock-holdings XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "BATCH" {
                    in_batch = true;
                    attr_name = attr(&e, "NAME");
                    (name, item, godown, mfdon, qty, value) = (None, None, None, None, None, None);
                } else if in_batch {
                    field = Some(t);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    if !val.is_empty() {
                        match f {
                            "NAME" => name = Some(val),
                            "PARENT" => item = Some(val),
                            "GODOWNNAME" => godown = Some(val),
                            "MFDON" => mfdon = Some(val),
                            "OPENINGBALANCE" => qty = parse_stock_qty(&val),
                            "OPENINGVALUE" => value = parse_amount(&val).map(i64::abs),
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "BATCH" {
                    let q = qty.take().unwrap_or(0);
                    if q != 0 {
                        if let Some(stock_item) = item.take() {
                            rows.push(crate::models::StockBatchBalance {
                                stock_item,
                                godown: godown.take(),
                                batch: name.take().or(attr_name.take()).unwrap_or_default(),
                                acquired: mfdon.take().as_deref().and_then(parse_tally_date),
                                qty: q,
                                rate: 0,
                                value: value.take().unwrap_or(0),
                            });
                        }
                    }
                    in_batch = false;
                }
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(rows)
}

/// Parse a Tally stock quantity ("50 Nos", " -12.00 Nos", "1,200 Nos") to
/// whole signed units (fractional rounds).
fn parse_stock_qty(s: &str) -> Option<i64> {
    let num: String = s
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | ','))
        .filter(|c| *c != ',')
        .collect();
    if num.is_empty() || num == "-" || num == "+" {
        return None;
    }
    num.parse::<f64>().ok().map(|v| v.round() as i64)
}

/// Parse the date formats Tally prints for `MFDON` etc: `YYYYMMDD`,
/// `dd-mm-yyyy`, `dd-Mon-yyyy`, ISO.
fn parse_tally_date(s: &str) -> Option<chrono::NaiveDate> {
    let t = s.trim();
    for fmt in ["%Y%m%d", "%d-%m-%Y", "%d-%b-%Y", "%d-%B-%Y", "%Y-%m-%d", "%d/%m/%Y"] {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(t, fmt) {
            return Some(d);
        }
    }
    None
}

/// Envelope requesting every voucher of a company with its ledger lines, for
/// the read-only reports. The period is sent as `SVFROMDATE` / `SVTODATE`, but
/// no formula filter is used (a bad formula pops a modal in Tally): if Tally
/// returns vouchers outside the period anyway, the caller drops them by date.
/// Cancelled and optional vouchers are dropped by [`parse_vouchers`].
/// **Not yet verified against a live Tally.**
pub fn vouchers_request(company: &str, from: chrono::NaiveDate, to: chrono::NaiveDate) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <VERSION>1</VERSION>
    <TALLYREQUEST>Export</TALLYREQUEST>
    <TYPE>Collection</TYPE>
    <ID>TB Report Vouchers</ID>
  </HEADER>
  <BODY>
    <DESC>
      <STATICVARIABLES>
        <SVEXPORTFORMAT>$$SysName:XML</SVEXPORTFORMAT>
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
        <SVFROMDATE TYPE="Date">{from}</SVFROMDATE>
        <SVTODATE TYPE="Date">{to}</SVTODATE>
      </STATICVARIABLES>
      <TDL>
        <TDLMESSAGE>
          <COLLECTION NAME="TB Report Vouchers" ISMODIFY="No">
            <TYPE>Voucher</TYPE>
            <FETCH>Date, Guid, VoucherTypeName, VoucherNumber, Narration, IsCancelled, IsOptional</FETCH>
            <FETCH>AllLedgerEntries.LedgerName, AllLedgerEntries.Amount</FETCH>
            <FETCH>LedgerEntries.LedgerName, LedgerEntries.Amount</FETCH>
            <FETCH>AllInventoryEntries.AccountingAllocations.LedgerName, AllInventoryEntries.AccountingAllocations.Amount</FETCH>
            <FETCH>InventoryEntries.AccountingAllocations.LedgerName, InventoryEntries.AccountingAllocations.Amount</FETCH>
          </COLLECTION>
        </TDLMESSAGE>
      </TDL>
    </DESC>
  </BODY>
</ENVELOPE>"#,
        company = escape(company),
        from = from.format("%Y%m%d"),
        to = to.format("%Y%m%d"),
    )
}

/// Parse the vouchers response: each `<VOUCHER>` with its date, type, number,
/// narration and ledger lines — `ALLLEDGERENTRIES.LIST` (else
/// `LEDGERENTRIES.LIST`) plus, for a voucher in invoice mode, the ledgers of
/// `ALLINVENTORYENTRIES.LIST` (else `INVENTORYENTRIES.LIST`) ›
/// `ACCOUNTINGALLOCATIONS.LIST`, where Tally keeps the sales / purchase
/// ledger. Amounts keep Tally's sign (negative = debit). A line whose amount
/// can't be read is counted in `unread_lines`, not dropped silently.
/// Cancelled and optional vouchers are skipped, as is a voucher with no date.
pub fn parse_vouchers(xml: &str) -> Result<Vec<crate::models::TallyVoucher>> {
    use crate::models::{TallyVoucher, TallyVoucherLine};
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut out = Vec::new();
    let mut buf = Vec::new();
    // Current voucher fields.
    let mut in_voucher = false;
    let mut v = TallyVoucher::default();
    let mut date: Option<chrono::NaiveDate> = None;
    let mut skip = false;
    let mut is_invoice: Option<bool> = None;
    // Lines per source: 0 = ALLLEDGERENTRIES, 1 = LEDGERENTRIES,
    // 2 = ALLINVENTORYENTRIES › allocations, 3 = INVENTORYENTRIES › allocations.
    let mut lines: [Vec<TallyVoucherLine>; 4] = Default::default();
    let mut unread: [u32; 4] = [0; 4];
    // The inventory list we're in (2 / 3) and its depth.
    let mut inv: Option<usize> = None;
    let mut inv_depth = 0usize;
    // The ledger line list we're in and its depth, and its current line.
    let mut list: Option<usize> = None;
    let mut list_depth = 0usize;
    let mut line_name: Option<String> = None;
    let mut line_amount: Option<i64> = None;
    let mut line_bad = false;
    let mut depth = 0usize;
    let mut v_depth = 0usize;
    let mut field: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed voucher XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                depth += 1;
                let tag = local_name(e.name().as_ref());
                if tag == "VOUCHER" && !in_voucher {
                    in_voucher = true;
                    v_depth = depth;
                    v = TallyVoucher::default();
                    date = None;
                    skip = false;
                    is_invoice = None;
                    lines.iter_mut().for_each(Vec::clear);
                    unread = [0; 4];
                    inv = None;
                    if let Some(vt) = attr(&e, "VCHTYPE") {
                        v.voucher_type = vt;
                    }
                } else if in_voucher && list.is_none() && inv.is_none() && depth == v_depth + 1
                    && (tag == "ALLINVENTORYENTRIES.LIST" || tag == "INVENTORYENTRIES.LIST")
                {
                    inv = Some(if tag == "ALLINVENTORYENTRIES.LIST" { 2 } else { 3 });
                    inv_depth = depth;
                } else if in_voucher && list.is_none() && inv.is_some() && depth == inv_depth + 1
                    && tag == "ACCOUNTINGALLOCATIONS.LIST"
                {
                    list = inv;
                    list_depth = depth;
                    line_name = None;
                    line_amount = None;
                    line_bad = false;
                } else if in_voucher && list.is_none() && inv.is_none() && depth == v_depth + 1
                    && (tag == "ALLLEDGERENTRIES.LIST" || tag == "LEDGERENTRIES.LIST")
                {
                    list = Some(if tag == "ALLLEDGERENTRIES.LIST" { 0 } else { 1 });
                    list_depth = depth;
                    line_name = None;
                    line_amount = None;
                    line_bad = false;
                } else if in_voucher {
                    field = Some(tag);
                }
            }
            Ok(Event::Text(t)) => {
                if !in_voucher {
                    continue;
                }
                let Some(f) = field.as_deref() else { continue };
                let val = t.unescape().unwrap_or_default().trim().to_string();
                if val.is_empty() {
                    continue;
                }
                if list.is_some() {
                    // Only the ledger line's own fields, not nested allocations.
                    if depth == list_depth + 1 {
                        match f {
                            "LEDGERNAME" => line_name = Some(val),
                            "AMOUNT" => {
                                line_amount = parse_amount(&val);
                                line_bad = line_amount.is_none();
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                // The voucher's own fields, not those of nested lists.
                if depth != v_depth + 1 {
                    continue;
                }
                match f {
                    "DATE" => date = parse_tally_date(&val),
                    "GUID" => v.guid = val,
                    "VOUCHERTYPENAME" => v.voucher_type = val,
                    "VOUCHERNUMBER" => v.number = val,
                    "NARRATION" => v.narration = val,
                    "ISINVOICE" => is_invoice = tally_bool(&val),
                    "ISCANCELLED" | "ISOPTIONAL" if tally_bool(&val) == Some(true) => skip = true,
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let tag = local_name(e.name().as_ref());
                if let (Some(k), true) = (list, depth == list_depth) {
                    match (line_name.take(), line_amount.take()) {
                        (Some(ledger), Some(amount)) => lines[k].push(TallyVoucherLine { ledger, amount }),
                        (Some(_), None) if line_bad => unread[k] += 1,
                        _ => {}
                    }
                    list = None;
                } else if inv.is_some() && list.is_none() && depth == inv_depth {
                    inv = None;
                } else if tag == "VOUCHER" && in_voucher && list.is_none() && depth == v_depth {
                    in_voucher = false;
                    if let (Some(d), false) = (date, skip) {
                        v.date = d;
                        let pick = |a: usize, b: usize| if lines[a].is_empty() && unread[a] == 0 { b } else { a };
                        let (l, i) = (pick(0, 1), pick(2, 3));
                        // An inventory entry's accounting allocations are
                        // ledger lines of their own only in invoice mode. An
                        // accounting-view voucher (ISINVOICE No) with stock on
                        // a ledger line repeats that line under a top-level
                        // ALLINVENTORYENTRIES (seen live, Tally ERP 9): count
                        // it once. Without the flag, the allocations count
                        // only when the ledger lines alone don't balance.
                        let ledger_net: i64 = lines[l].iter().map(|x| x.amount).sum();
                        let use_inv = match is_invoice {
                            Some(b) => b,
                            None => ledger_net != 0 || unread[l] > 0,
                        };
                        v.unread_lines = unread[l] + if use_inv { unread[i] } else { 0 };
                        let mut all = std::mem::take(&mut lines[l]);
                        if use_inv {
                            all.append(&mut lines[i]);
                        }
                        v.lines = all;
                        out.push(std::mem::take(&mut v));
                    }
                }
                field = None;
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Empty(_)) => {}
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// Parse a name-only master collection response (`tag` = the object element,
/// e.g. "STOCKITEM" / "GODOWN"). The name comes from the child `<NAME>`
/// field, falling back to the element's NAME attribute.
pub fn parse_masters(xml: &str, tag: &str) -> Result<Vec<crate::models::TallyMasterRef>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut items = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut attr_name: Option<String> = None;
    let mut cur_guid: Option<String> = None;
    let mut cur_parent: Option<String> = None;
    let mut field: Option<String> = None;
    let mut in_object = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed {tag} XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let t = local_name(e.name().as_ref());
                if t == tag {
                    in_object = true;
                    cur_name = None;
                    cur_guid = None;
                    cur_parent = None;
                    attr_name = attr(&e, "NAME");
                } else if in_object {
                    field = Some(t);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    match f {
                        "NAME" if cur_name.is_none() => cur_name = Some(val),
                        "GUID" => cur_guid = Some(val),
                        // Tally marks a top-level group's parent "&#4; Primary";
                        // keep only a real group name.
                        "PARENT" => {
                            let p = val.trim_matches(|c: char| c.is_control() || c.is_whitespace());
                            if !p.is_empty() && !p.eq_ignore_ascii_case("primary") {
                                cur_parent = Some(p.to_string());
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let t = local_name(e.name().as_ref());
                if t == tag {
                    // The NAME attribute first (see parse_ledgers).
                    let name = attr_name.take().filter(|n| !n.is_empty()).or_else(|| cur_name.take()).unwrap_or_default();
                    if !name.is_empty() {
                        items.push(crate::models::TallyMasterRef {
                            name,
                            guid: cur_guid.take().unwrap_or_default(),
                            parent: cur_parent.take(),
                            roles: Vec::new(),
                        });
                    }
                    in_object = false;
                }
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(items)
}

/// Why a master-collection reply that parsed to **no** items is not a real
/// (empty) list: Tally's own error text (`<LINEERROR>`, or a bare
/// `<RESPONSE>` such as "Unknown Request, cannot be processed"), or a reply
/// that isn't a Tally `<ENVELOPE>` at all. `None` = a well-formed reply that
/// simply lists nothing — which can still be wrong, so callers warn.
pub fn masters_reply_error(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut saw_envelope = false;
    let mut field: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Err(_) => return Some("Tally's reply could not be read".into()),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "ENVELOPE" {
                    saw_envelope = true;
                }
                field = Some(t);
            }
            Ok(Event::Empty(e)) => {
                if local_name(e.name().as_ref()) == "ENVELOPE" {
                    saw_envelope = true;
                }
            }
            Ok(Event::Text(t)) => {
                if matches!(field.as_deref(), Some("LINEERROR" | "RESPONSE")) {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    if !val.is_empty() {
                        return Some(format!("Tally replied: {val}"));
                    }
                }
            }
            Ok(Event::End(_)) => field = None,
            _ => {}
        }
        buf.clear();
    }
    if saw_envelope {
        None
    } else {
        Some("the reply was not a Tally response".into())
    }
}

/// Parse a companies-collection response into typed companies.
pub fn parse_companies(xml: &str) -> Result<Vec<TallyCompany>> {
    Ok(parse_companies_with_books(xml)?.into_iter().map(|(c, _)| c).collect())
}

/// [`parse_companies`] plus each company's **books-beginning date**
/// (`BOOKSFROM`, the first date Tally accepts a voucher on; `None` when Tally
/// didn't send it). **Not yet verified against a live Tally** — `BOOKSFROM` is
/// the Company object's own field name (as in a company master export).
pub fn parse_companies_with_books(xml: &str) -> Result<Vec<(TallyCompany, Option<chrono::NaiveDate>)>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut companies = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_guid: Option<String> = None;
    let mut cur_books: Option<chrono::NaiveDate> = None;
    let mut field: Option<String> = None;
    let mut in_company = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed company XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "COMPANY" {
                    in_company = true;
                    cur_name = None;
                    cur_guid = None;
                    cur_books = None;
                } else if in_company {
                    field = Some(tag);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    match f {
                        "NAME" => cur_name = Some(val),
                        "GUID" => cur_guid = Some(val),
                        "BOOKSFROM" => cur_books = parse_tally_date(&val),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "COMPANY" {
                    // A company is identified by its GUID; one without is unusable.
                    if let (Some(name), Some(guid)) = (cur_name.take(), cur_guid.take()) {
                        if !name.is_empty() && !guid.is_empty() {
                            companies.push((TallyCompany { guid, name }, cur_books.take()));
                        }
                    }
                    in_company = false;
                }
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(companies)
}

/// Parse a ledgers-collection response. Bank-account number is pulled from
/// the nested `<BANKDETAILS>`; the bank/cash/link flags are provisional (see
/// [`group_roles`]).
pub fn parse_ledgers(xml: &str) -> Result<Vec<TallyLedger>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut ledgers = Vec::new();
    let mut name: Option<String> = None;
    let mut guid: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut bank_account: Option<String> = None;
    let mut opening: Option<i64> = None;
    let mut closing: Option<i64> = None;
    let mut linked_company: Option<String> = None;
    let mut linked_ledger: Option<String> = None;
    let mut parent_card: Option<String> = None;
    let mut ledger_name_attr: Option<String> = None;
    let mut field: Option<String> = None;
    let mut depth_in_ledger = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed ledger XML: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "LEDGER" {
                    depth_in_ledger = true;
                    name = None;
                    guid = None;
                    parent = None;
                    bank_account = None;
                    opening = None;
                    closing = None;
                    linked_company = None;
                    linked_ledger = None;
                    // Tally puts the ledger name in a NAME attribute too.
                    ledger_name_attr = attr(&e, "NAME");
                } else if depth_in_ledger {
                    field = Some(tag);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    if val.is_empty() {
                        continue;
                    }
                    match f {
                        "NAME" if name.is_none() => name = Some(val),
                        "GUID" => guid = Some(val),
                        "PARENT" => parent = Some(val),
                        // <BANKDETAILS> holds the A/C number; some builds use
                        // <ACCOUNTNUMBER> inside it. Take whichever appears.
                        "BANKDETAILS" | "ACCOUNTNUMBER" | "ACCNO" => {
                            if bank_account.is_none() {
                                bank_account = Some(val);
                            }
                        }
                        "OPENINGBALANCE" => opening = parse_amount(&val),
                        "CLOSINGBALANCE" => closing = parse_amount(&val),
                        f if f == LINKED_COMPANY_TAG => linked_company = Some(val),
                        f if f == LINKED_LEDGER_TAG => linked_ledger = Some(val),
                        f if f == PARENT_CARD_LEDGER_TAG => parent_card = Some(val).filter(|v| !v.trim().is_empty()),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "LEDGER" {
                    // The NAME attribute is the master's name as vouchers spell
                    // it; the first <NAME> of LANGUAGENAME.LIST can differ
                    // (seen live: "SHARES" for the ledger "Shares").
                    let name = ledger_name_attr.take().filter(|n| !n.is_empty()).or_else(|| name.take());
                    if let (Some(name), Some(guid)) = (name, guid.take()) {
                        let parent = parent.take();
                        // Provisional (built-in guesses only): the cache
                        // re-derives these from the user's group roles and the
                        // company's group tree (`db::cache::reclassify`).
                        let roles = group_roles::roles_of(
                            &group_roles::GroupRoles::default(),
                            &group_roles::GroupTree::default(),
                            group_roles::RoleKind::Ledger,
                            parent.as_deref(),
                        );
                        let flags = group_roles::ledger_flags(&roles);
                        ledgers.push(TallyLedger {
                            guid,
                            name,
                            parent,
                            is_bank: flags.is_bank,
                            is_od: flags.is_od,
                            is_cash: flags.is_cash,
                            roles: roles.iter().map(|r| r.to_string()).collect(),
                            bank_account_no: bank_account.take(),
                            opening_balance: opening.take(),
                            closing_balance: closing.take(),
                            link_group: flags.link_group,
                            linked_company_guid: linked_company.take(),
                            linked_ledger_guid: linked_ledger.take(),
                            parent_card_ledger_guid: parent_card.take(),
                        });
                    }
                    depth_in_ledger = false;
                }
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(ledgers)
}

/// ALTER a ledger's LINKEDCOMPANY/LINKEDLEDGER UDFs (set them, or clear with
/// empty strings to unlink). `company` is the Tally company the ledger
/// lives in — the request runs with that company as current.
pub fn alter_ledger_link_envelope(
    company: &str,
    ledger_name: &str,
    ledger_guid: &str,
    linked_company: &str,
    linked_ledger: &str,
) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <TALLYREQUEST>Import Data</TALLYREQUEST>
  </HEADER>
  <BODY>
    <IMPORTDATA>
      <REQUESTDESC>
        <REPORTNAME>All Masters</REPORTNAME>
        <STATICVARIABLES>
          <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
        </STATICVARIABLES>
      </REQUESTDESC>
      <REQUESTDATA>
        <TALLYMESSAGE xmlns:UDF="TallyUDF">
          <LEDGER NAME="{ledger_name}" GUID="{ledger_guid}" ISMODIFY="Yes">
            <{LINKED_COMPANY_TAG}>{linked_company}</{LINKED_COMPANY_TAG}>
            <{LINKED_LEDGER_TAG}>{linked_ledger}</{LINKED_LEDGER_TAG}>
          </LEDGER>
        </TALLYMESSAGE>
      </REQUESTDATA>
    </IMPORTDATA>
  </BODY>
</ENVELOPE>"#,
        company = escape(company),
        ledger_name = escape(ledger_name),
        ledger_guid = escape(ledger_guid),
        linked_company = escape(linked_company),
        linked_ledger = escape(linked_ledger),
    )
}

/// ALTER an add-on card ledger's PARENTCARDLEDGER UDF (the parent card
/// ledger's GUID, or empty to clear). `company` is the ledger's company.
pub fn alter_ledger_parent_card_envelope(company: &str, ledger_name: &str, ledger_guid: &str, parent_card: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <TALLYREQUEST>Import Data</TALLYREQUEST>
  </HEADER>
  <BODY>
    <IMPORTDATA>
      <REQUESTDESC>
        <REPORTNAME>All Masters</REPORTNAME>
        <STATICVARIABLES>
          <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
        </STATICVARIABLES>
      </REQUESTDESC>
      <REQUESTDATA>
        <TALLYMESSAGE xmlns:UDF="TallyUDF">
          <LEDGER NAME="{ledger_name}" GUID="{ledger_guid}" ISMODIFY="Yes">
            <{PARENT_CARD_LEDGER_TAG}>{parent_card}</{PARENT_CARD_LEDGER_TAG}>
          </LEDGER>
        </TALLYMESSAGE>
      </REQUESTDATA>
    </IMPORTDATA>
  </BODY>
</ENVELOPE>"#,
        company = escape(company),
        ledger_name = escape(ledger_name),
        ledger_guid = escape(ledger_guid),
        parent_card = escape(parent_card),
    )
}

/// Parse a Tally `Import Data` response. Tally reports `<ERRORS>` (a count)
/// and, per failed message, a `<LINEERROR>`; treat either as failure.
pub fn parse_import_response(xml: &str) -> Result<()> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut field: Option<String> = None;
    let mut errors: i64 = 0;
    let mut line_error: Option<String> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed import response: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => field = Some(local_name(e.name().as_ref())),
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    match f {
                        "ERRORS" => errors = val.parse().unwrap_or(0),
                        "LINEERROR" if line_error.is_none() => line_error = Some(val),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(_)) => field = None,
            _ => {}
        }
        buf.clear();
    }

    if errors > 0 || line_error.is_some() {
        return Err(Error::Tally(
            line_error.unwrap_or_else(|| format!("{errors} error(s) reported")),
        ));
    }
    Ok(())
}

/// Tally amounts are decimal strings; a leading `-` is a debit balance.
/// Returns signed integer paise.
pub(crate) fn parse_amount(s: &str) -> Option<i64> {
    let t: String = s.chars().filter(|c| !c.is_whitespace() && *c != ',').collect();
    if t.is_empty() {
        return None;
    }
    let (neg, t) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.trim_start_matches('+')),
    };
    let (int_part, frac_part) = t.split_once('.').unwrap_or((t, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    let int_part = if int_part.is_empty() { "0" } else { int_part };
    let mut frac = frac_part.chars().take(2).collect::<String>();
    while frac.len() < 2 {
        frac.push('0');
    }
    let rupees: i64 = int_part.parse().ok()?;
    let paise: i64 = frac.parse().ok()?;
    let total = rupees.checked_mul(100)?.checked_add(paise)?;
    Some(if neg { -total } else { total })
}

fn local_name(raw: &[u8]) -> String {
    let name = String::from_utf8_lossy(raw);
    name.rsplit(':').next().unwrap_or(&name).to_uppercase()
}

fn attr(e: &quick_xml::events::BytesStart, want: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        if local_name(a.key.as_ref()) == want {
            // Attribute values are XML-escaped — Tally emits `&amp;` for "&" in a
            // stock-item/ledger `NAME` (e.g. "Larsen &amp; Toubro Ltd"). Decode
            // the entities so the name matches our stored copy (unescaped);
            // fall back to the raw bytes if decoding somehow fails.
            let v = a
                .unescape_value()
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| String::from_utf8_lossy(&a.value).into_owned());
            Some(v.trim().to_string())
        } else {
            None
        }
    })
}

/// The Tally voucher type for a double entry, from whether each side is a
/// *money* ledger (the debit = "To" side, the credit = "From" side):
///
/// | debit  | credit | voucher |
/// |--------|--------|---------|
/// | money  | money  | Contra  |
/// | money  | other  | Receipt |
/// | other  | money  | Payment |
/// | other  | other  | Journal |
///
/// where *money* = Cash or Bank (not OD) — see [`group_roles::is_money`]. OD,
/// Family-Loan, Add-on and external heads are all "other".
pub fn voucher_type(debit_money: bool, credit_money: bool) -> &'static str {
    match (debit_money, credit_money) {
        (true, true) => "Contra",
        (true, false) => "Receipt",
        (false, true) => "Payment",
        (false, false) => "Journal",
    }
}

/// Format positive integer paise as a Tally decimal amount string, e.g.
/// `50000` → `"500.00"`, `12345` → `"123.45"`.
pub fn paise_to_decimal(paise: i64) -> String {
    let p = paise.abs();
    format!("{}.{:02}", p / 100, p % 100)
}

/// Build a single voucher `<TALLYMESSAGE>` for import.
///
/// Two ledger lines: the debit ledger and the credit ledger (a split entry
/// uses [`voucher_message_lines`]). Tally's sign convention is that a
/// **debit** carries `ISDEEMEDPOSITIVE Yes` with a **negative** amount, and a
/// **credit** `ISDEEMEDPOSITIVE No` with a positive amount. `remote_id` is a
/// stable per-entry key so a re-push ALTERs the same voucher rather than
/// duplicating. `voucher_type` is one of `Receipt` / `Payment` / `Contra` /
/// `Journal`.
pub fn voucher_message(
    remote_id: &str,
    voucher_type: &str,
    date: chrono::NaiveDate,
    narration: &str,
    debit_ledger: &str,
    credit_ledger: &str,
    amount_paise: i64,
) -> String {
    voucher_message_lines(
        remote_id,
        voucher_type,
        date,
        narration,
        &[
            VoucherLine { ledger: debit_ledger, debit: true, amount_paise },
            VoucherLine { ledger: credit_ledger, debit: false, amount_paise },
        ],
    )
}

/// One ledger line of a voucher: positive paise, its side.
#[derive(Debug, Clone, Copy)]
pub struct VoucherLine<'a> {
    pub ledger: &'a str,
    pub debit: bool,
    pub amount_paise: i64,
}

/// A voucher with any number of ledger lines (debits first, in the order
/// given, then credits) — the caller balances them.
pub fn voucher_message_lines(
    remote_id: &str,
    voucher_type: &str,
    date: chrono::NaiveDate,
    narration: &str,
    lines: &[VoucherLine],
) -> String {
    let date = date.format("%Y%m%d").to_string();
    let mut body = String::new();
    for l in lines.iter().filter(|l| l.debit).chain(lines.iter().filter(|l| !l.debit)) {
        let amount = paise_to_decimal(l.amount_paise);
        let (deemed, sign) = if l.debit { ("Yes", "-") } else { ("No", "") };
        body.push_str(&format!(
            r#"
    <ALLLEDGERENTRIES.LIST>
      <LEDGERNAME>{ledger}</LEDGERNAME>
      <ISDEEMEDPOSITIVE>{deemed}</ISDEEMEDPOSITIVE>
      <AMOUNT>{sign}{amount}</AMOUNT>
    </ALLLEDGERENTRIES.LIST>"#,
            ledger = escape(l.ledger),
        ));
    }
    format!(
        r#"<TALLYMESSAGE xmlns:UDF="TallyUDF">
  <VOUCHER REMOTEID="{remote_id}" VCHTYPE="{vtype}" ACTION="Create" OBJVIEW="Accounting Voucher View">
    <DATE>{date}</DATE>
    <EFFECTIVEDATE>{date}</EFFECTIVEDATE>
    <VOUCHERTYPENAME>{vtype}</VOUCHERTYPENAME>
    <NARRATION>{narration}</NARRATION>{body}
  </VOUCHER>
</TALLYMESSAGE>"#,
        remote_id = escape(remote_id),
        vtype = escape(voucher_type),
        narration = escape(narration),
    )
}

/// The counters of an `Import Data` reply (`<IMPORTRESULT>`).
#[derive(Debug, Default, PartialEq, Eq)]
struct ImportCounts {
    created: i64,
    altered: i64,
    ignored: i64,
    exceptions: i64,
    /// Whether any counter tag was present at all.
    recognised: bool,
}

fn import_counts(xml: &str) -> Result<ImportCounts> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut field: Option<String> = None;
    let mut c = ImportCounts::default();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Err(e) => return Err(Error::Tally(format!("malformed import response: {e}"))),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => field = Some(local_name(e.name().as_ref())),
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let n = t.unescape().unwrap_or_default().trim().parse::<i64>().unwrap_or(0);
                    let known = match f {
                        "CREATED" => Some(&mut c.created),
                        "ALTERED" => Some(&mut c.altered),
                        "IGNORED" => Some(&mut c.ignored),
                        "EXCEPTIONS" => Some(&mut c.exceptions),
                        "ERRORS" | "DELETED" | "COMBINED" | "CANCELLED" => None,
                        _ => {
                            buf.clear();
                            continue;
                        }
                    };
                    if let Some(slot) = known {
                        *slot = n;
                    }
                    c.recognised = true;
                }
            }
            Ok(Event::End(_)) => field = None,
            _ => {}
        }
        buf.clear();
    }
    Ok(c)
}

/// Parse a Tally voucher-import response (one voucher per envelope). Stricter
/// than [`parse_import_response`]: besides `<ERRORS>` / `<LINEERROR>`, the
/// voucher must actually have been **created or altered** with no exception —
/// Tally can answer `CREATED 0 / ALTERED 0` with `IGNORED 1` or `EXCEPTIONS 1`
/// and no error, and a reply without any import counters (another service on
/// the port, an HTML error page) is not a success either. A false success would
/// stamp the entry pushed while Tally has nothing.
pub fn parse_voucher_response(xml: &str) -> Result<()> {
    parse_import_response(xml)?;
    let c = import_counts(xml)?;
    if !c.recognised {
        return Err(Error::Tally("unrecognised response from Tally (no import result)".into()));
    }
    if c.exceptions > 0 {
        return Err(Error::Tally(format!(
            "Tally reported {} exception(s) importing the voucher",
            c.exceptions
        )));
    }
    if c.created + c.altered < 1 {
        return Err(Error::Tally(format!(
            "Tally did not create the voucher (created {}, altered {}, ignored {})",
            c.created, c.altered, c.ignored
        )));
    }
    Ok(())
}

/// Wrap voucher `<TALLYMESSAGE>` blocks in an import envelope.
pub fn import_vouchers_envelope(company: &str, tally_messages: &str) -> String {
    format!(
        r#"<ENVELOPE>
  <HEADER>
    <TALLYREQUEST>Import Data</TALLYREQUEST>
  </HEADER>
  <BODY>
    <IMPORTDATA>
      <REQUESTDESC>
        <REPORTNAME>Vouchers</REPORTNAME>
        <STATICVARIABLES>
          <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
        </STATICVARIABLES>
      </REQUESTDESC>
      <REQUESTDATA>
{tally_messages}
      </REQUESTDATA>
    </IMPORTDATA>
  </BODY>
</ENVELOPE>"#,
        company = escape(company)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vouchers_request_asks_for_the_period_without_a_filter_formula() {
        let r = vouchers_request("Demo & Co", d(2026, 4, 1), d(2026, 12, 31));
        assert!(r.contains("<SVFROMDATE TYPE=\"Date\">20260401</SVFROMDATE>"));
        assert!(r.contains("<SVTODATE TYPE=\"Date\">20261231</SVTODATE>"));
        assert!(r.contains("Demo &amp; Co"));
        assert!(r.contains("<TYPE>Voucher</TYPE>"));
        assert!(!r.contains("<FILTER"));
    }

    fn d(y: i32, m: u32, day: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn parse_vouchers_reads_lines_and_skips_cancelled_and_optional() {
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
          <VOUCHER REMOTEID="x" VCHTYPE="Payment" OBJVIEW="Accounting Voucher View">
            <DATE TYPE="Date">20261202</DATE><GUID>v-1</GUID>
            <VOUCHERTYPENAME>Payment</VOUCHERTYPENAME><VOUCHERNUMBER>12</VOUCHERNUMBER>
            <NARRATION>Groceries &amp; milk</NARRATION><ISCANCELLED>No</ISCANCELLED><ISOPTIONAL>No</ISOPTIONAL>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Food</LEDGERNAME><AMOUNT>-250.50</AMOUNT>
              <BILLALLOCATIONS.LIST><NAME>bill</NAME><AMOUNT>-1.00</AMOUNT></BILLALLOCATIONS.LIST>
            </ALLLEDGERENTRIES.LIST>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>HDFC Bank</LEDGERNAME><AMOUNT>250.50</AMOUNT></ALLLEDGERENTRIES.LIST>
          </VOUCHER>
          <VOUCHER VCHTYPE="Journal"><DATE TYPE="Date">20261203</DATE><GUID>v-2</GUID><ISCANCELLED>Yes</ISCANCELLED>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Food</LEDGERNAME><AMOUNT>-5</AMOUNT></ALLLEDGERENTRIES.LIST></VOUCHER>
          <VOUCHER VCHTYPE="Journal"><DATE TYPE="Date">20261203</DATE><GUID>v-3</GUID><ISOPTIONAL>Yes</ISOPTIONAL>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Food</LEDGERNAME><AMOUNT>-5</AMOUNT></ALLLEDGERENTRIES.LIST></VOUCHER>
          <VOUCHER VCHTYPE="Sales"><DATE TYPE="Date">20261204</DATE><GUID>v-4</GUID>
            <LEDGERENTRIES.LIST><LEDGERNAME>Cash</LEDGERNAME><AMOUNT>-100</AMOUNT></LEDGERENTRIES.LIST>
            <LEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>100</AMOUNT></LEDGERENTRIES.LIST></VOUCHER>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let v = parse_vouchers(xml).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].guid, "v-1");
        assert_eq!(v[0].date, d(2026, 12, 2));
        assert_eq!(v[0].voucher_type, "Payment");
        assert_eq!(v[0].number, "12");
        assert_eq!(v[0].narration, "Groceries & milk");
        assert_eq!(v[0].lines.len(), 2);
        assert_eq!((v[0].lines[0].ledger.as_str(), v[0].lines[0].amount), ("Food", -25050));
        assert_eq!((v[0].lines[1].ledger.as_str(), v[0].lines[1].amount), ("HDFC Bank", 25050));
        assert_eq!(v[1].guid, "v-4");
        assert_eq!(v[1].lines.len(), 2);
        assert!(parse_vouchers("<ENVELOPE></ENVELOPE>").unwrap().is_empty());
    }

    #[test]
    fn parse_vouchers_reads_invoice_mode_allocations_and_counts_unread_amounts() {
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
          <VOUCHER VCHTYPE="Sales"><DATE TYPE="Date">20261205</DATE><GUID>v-5</GUID>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Navin Desai</LEDGERNAME><AMOUNT>-118.00</AMOUNT></ALLLEDGERENTRIES.LIST>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Output GST</LEDGERNAME><AMOUNT>18.00</AMOUNT></ALLLEDGERENTRIES.LIST>
            <ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>Widget</STOCKITEMNAME><AMOUNT>100.00</AMOUNT>
              <BATCHALLOCATIONS.LIST><AMOUNT>100.00</AMOUNT></BATCHALLOCATIONS.LIST>
              <ACCOUNTINGALLOCATIONS.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>100.00</AMOUNT></ACCOUNTINGALLOCATIONS.LIST>
            </ALLINVENTORYENTRIES.LIST>
          </VOUCHER>
          <VOUCHER VCHTYPE="Payment"><DATE TYPE="Date">20261206</DATE><GUID>v-6</GUID>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Travel</LEDGERNAME><AMOUNT>-$100.00 @ ₹ 83.00/$ = -₹ 8300.00</AMOUNT></ALLLEDGERENTRIES.LIST>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>HDFC Bank</LEDGERNAME><AMOUNT>8300.00</AMOUNT></ALLLEDGERENTRIES.LIST>
          </VOUCHER>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let v = parse_vouchers(xml).unwrap();
        assert_eq!(v.len(), 2);
        let names: Vec<(&str, i64)> = v[0].lines.iter().map(|l| (l.ledger.as_str(), l.amount)).collect();
        assert_eq!(names, vec![("Navin Desai", -11800), ("Output GST", 1800), ("Sales", 10000)]);
        assert_eq!(v[0].unread_lines, 0);
        assert_eq!(v[1].lines.len(), 1);
        assert_eq!(v[1].unread_lines, 1);
        assert!(vouchers_request("Acme", d(2026, 4, 1), d(2026, 12, 31)).contains("AllInventoryEntries.AccountingAllocations.LedgerName"));
    }

    #[test]
    fn parse_vouchers_counts_an_accounting_view_stock_line_once() {
        // Shape seen live (Tally ERP 9): a journal in accounting-voucher view
        // with the stock on the Shares line repeats that line under a
        // top-level ALLINVENTORYENTRIES with its own accounting allocation.
        let mirrored = |flag: &str| {
            format!(
                r#"<ENVELOPE><VOUCHER VCHTYPE="Journal"><DATE TYPE="Date">20260331</DATE><GUID>v-7</GUID>{flag}
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Shares</LEDGERNAME><AMOUNT>-124.00</AMOUNT>
              <INVENTORYALLOCATIONS.LIST><STOCKITEMNAME>S1</STOCKITEMNAME><AMOUNT>-124.00</AMOUNT></INVENTORYALLOCATIONS.LIST>
            </ALLLEDGERENTRIES.LIST>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Broker</LEDGERNAME><AMOUNT>124.00</AMOUNT></ALLLEDGERENTRIES.LIST>
            <ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>S1</STOCKITEMNAME><AMOUNT>-124.00</AMOUNT>
              <ACCOUNTINGALLOCATIONS.LIST><LEDGERNAME>Shares</LEDGERNAME><AMOUNT>-124.00</AMOUNT></ACCOUNTINGALLOCATIONS.LIST>
            </ALLINVENTORYENTRIES.LIST>
          </VOUCHER></ENVELOPE>"#
            )
        };
        for flag in ["<ISINVOICE>No</ISINVOICE>", ""] {
            let v = parse_vouchers(&mirrored(flag)).unwrap();
            let names: Vec<(&str, i64)> = v[0].lines.iter().map(|l| (l.ledger.as_str(), l.amount)).collect();
            assert_eq!(names, vec![("Shares", -12400), ("Broker", 12400)], "flag {flag:?}");
        }
        // Invoice mode: the allocations are the stock ledger's lines.
        let inv = r#"<ENVELOPE><VOUCHER VCHTYPE="Sales"><DATE TYPE="Date">20261205</DATE><GUID>v-8</GUID><ISINVOICE>Yes</ISINVOICE>
            <ALLLEDGERENTRIES.LIST><LEDGERNAME>Navin Desai</LEDGERNAME><AMOUNT>-100.00</AMOUNT></ALLLEDGERENTRIES.LIST>
            <ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>Widget</STOCKITEMNAME><AMOUNT>100.00</AMOUNT>
              <ACCOUNTINGALLOCATIONS.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>100.00</AMOUNT></ACCOUNTINGALLOCATIONS.LIST>
            </ALLINVENTORYENTRIES.LIST></VOUCHER></ENVELOPE>"#;
        assert_eq!(parse_vouchers(inv).unwrap()[0].lines.len(), 2);
    }

    #[test]
    fn masters_take_the_name_attribute_over_the_language_name() {
        // Seen live: LANGUAGENAME.LIST's first <NAME> was "SHARES" for the
        // ledger "Shares" — vouchers spell it as the attribute does.
        let xml = r#"<ENVELOPE><LEDGER NAME="Shares"><GUID>g-1</GUID><PARENT>Shares</PARENT>
            <LANGUAGENAME.LIST><NAME.LIST><NAME>SHARES</NAME></NAME.LIST></LANGUAGENAME.LIST></LEDGER>
            <LEDGER><GUID>g-2</GUID><LANGUAGENAME.LIST><NAME.LIST><NAME>Cash</NAME></NAME.LIST></LANGUAGENAME.LIST></LEDGER></ENVELOPE>"#;
        let l = parse_ledgers(xml).unwrap();
        assert_eq!(l[0].name, "Shares");
        assert_eq!(l[1].name, "Cash");
        let m = parse_masters(&xml.replace("LEDGER", "STOCKITEM"), "STOCKITEM").unwrap();
        assert_eq!(m[0].name, "Shares");
    }

    #[test]
    fn group_natures_read_is_revenue_and_parent() {
        assert!(group_natures_request("Acme").contains("<NATIVEMETHOD>ISREVENUE</NATIVEMETHOD>"));
        let xml = r#"<ENVELOPE><COLLECTION>
            <GROUP NAME="Pocket Money"><PARENT>&#4; Primary</PARENT><ISREVENUE>Yes</ISREVENUE></GROUP>
            <GROUP NAME="Bank Accounts"><PARENT>Current Assets</PARENT><ISREVENUE>No</ISREVENUE></GROUP>
            <GROUP NAME="Old"><PARENT>Primary</PARENT></GROUP>
        </COLLECTION></ENVELOPE>"#;
        let g = parse_group_natures(xml).unwrap();
        assert_eq!(g.len(), 3);
        assert_eq!(g[0], GroupNature { name: "Pocket Money".into(), parent: String::new(), revenue: Some(true) });
        assert_eq!(g[1].parent, "Current Assets");
        assert_eq!(g[1].revenue, Some(false));
        assert_eq!(g[2].revenue, None);
    }

    #[test]
    fn companies_carry_their_books_beginning_date() {
        assert!(companies_request().contains("<NATIVEMETHOD>BOOKSFROM</NATIVEMETHOD>"));
        let xml = r#"<ENVELOPE><COLLECTION>
            <COMPANY NAME="Demo Kishan Desai"><NAME>Demo Kishan Desai</NAME><GUID>g-1</GUID>
              <BOOKSFROM TYPE="Date">20240401</BOOKSFROM></COMPANY>
            <COMPANY NAME="Demo Rita Desai"><NAME>Demo Rita Desai</NAME><GUID>g-2</GUID></COMPANY>
        </COLLECTION></ENVELOPE>"#;
        let c = parse_companies_with_books(xml).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].1, chrono::NaiveDate::from_ymd_opt(2024, 4, 1));
        assert_eq!(c[1].1, None);
        assert_eq!(parse_companies(xml).unwrap()[1].name, "Demo Rita Desai");
    }

    #[test]
    fn stock_items_batch_settings_parse() {
        let req = stock_batch_settings_request("Demo Kishan Desai");
        assert!(req.contains("<NATIVEMETHOD>ISBATCHWISEON</NATIVEMETHOD>") && req.contains("<NATIVEMETHOD>HASMFGDATE</NATIVEMETHOD>"));
        let xml = r#"<ENVELOPE><COLLECTION>
            <STOCKITEM NAME="Demo Steel Ltd."><GUID>s-1</GUID><ISBATCHWISEON TYPE="Logical">Yes</ISBATCHWISEON><HASMFGDATE TYPE="Logical">No</HASMFGDATE></STOCKITEM>
            <STOCKITEM NAME="Demo ETF"><GUID>s-2</GUID></STOCKITEM>
            <STOCKITEM NAME="No guid"><ISBATCHWISEON>No</ISBATCHWISEON></STOCKITEM>
        </COLLECTION></ENVELOPE>"#;
        let s = parse_stock_batch_settings(xml).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].name.as_str(), s[0].batch_wise, s[0].mfg_date), ("Demo Steel Ltd.", Some(true), Some(false)));
        assert_eq!((s[1].batch_wise, s[1].mfg_date), (None, None));
    }

    #[test]
    fn masters_reply_error_tells_a_refusal_from_an_empty_list() {
        // A well-formed empty collection: no error (the caller still warns).
        let empty = "<ENVELOPE><BODY><DATA><COLLECTION></COLLECTION></DATA></BODY></ENVELOPE>";
        assert_eq!(parse_masters(empty, "GODOWN").unwrap().len(), 0);
        assert_eq!(masters_reply_error(empty), None);
        assert_eq!(masters_reply_error("<ENVELOPE/>"), None);
        // Tally's own refusals.
        let unknown = "<RESPONSE>Unknown Request, cannot be processed</RESPONSE>";
        assert!(masters_reply_error(unknown).unwrap().contains("Unknown Request"));
        let line = "<ENVELOPE><BODY><DATA><LINEERROR>Could not find Company 'Desai Demo'</LINEERROR></DATA></BODY></ENVELOPE>";
        assert!(masters_reply_error(line).unwrap().contains("Could not find Company"));
        // Something else answering on the port.
        assert!(masters_reply_error("<html><body>hello</body></html>").is_some());
        assert!(masters_reply_error("").is_some());
    }
    use crate::models::LinkGroupKind;

    #[test]
    fn parses_master_collections() {
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
            <STOCKITEM NAME="SBIN"><NAME>SBIN</NAME><GUID>g-1</GUID></STOCKITEM>
            <STOCKITEM NAME="GOLDETF"><GUID>g-2</GUID></STOCKITEM>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let items = parse_masters(xml, "STOCKITEM").unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "SBIN");
        assert_eq!(items[0].guid, "g-1");
        // Name falls back to the element attribute when no child <NAME>.
        assert_eq!(items[1].name, "GOLDETF");

        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
            <GODOWN><NAME>NJ India Invest Pvt Ltd</NAME><GUID>g-3</GUID></GODOWN>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let g = parse_masters(xml, "GODOWN").unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].name, "NJ India Invest Pvt Ltd");

        // Verified against a live Tally: the name sits under
        // LANGUAGENAME.LIST/NAME.LIST/NAME (and the NAME attribute), and every
        // master GUID is "{company GUID}-{master id}" — so GUIDs never match
        // across companies (the assignment learner relies on this).
        let xml = r#"<ENVELOPE><BODY><DATA>
   <COLLECTION ISMSTDEPTYPE="Yes" MSTDEPTYPE="512">
    <STOCKITEM NAME="ITC Hotels Ltd." RESERVEDNAME="">
     <GUID TYPE="String">1f13d647-7005-41f6-ab20-dfd12638ff00-00000111</GUID>
     <LANGUAGENAME.LIST>
      <NAME.LIST TYPE="String">
       <NAME>ITC Hotels Ltd.</NAME>
      </NAME.LIST>
      <LANGUAGEID TYPE="Number"> 1033</LANGUAGEID>
     </LANGUAGENAME.LIST>
    </STOCKITEM>
   </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let items = parse_masters(xml, "STOCKITEM").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "ITC Hotels Ltd.");
        assert_eq!(items[0].guid, "1f13d647-7005-41f6-ab20-dfd12638ff00-00000111");
    }

    #[test]
    fn creates_stock_items_in_the_existing_shape() {
        let x = create_stock_item_envelope("Navin Hasmukhlal Desai", "Larsen & Toubro Ltd.", "Shares", "LT", "LT");
        assert!(x.contains(r#"<STOCKITEM NAME="Larsen &amp; Toubro Ltd." ACTION="Create">"#));
        assert!(x.contains("<PARENT>Shares</PARENT>"));
        assert!(x.contains("<BASEUNITS>Nos</BASEUNITS>"));
        assert!(x.contains("<ISBATCHWISEON>Yes</ISBATCHWISEON>") && x.contains("<HASMFGDATE>Yes</HASMFGDATE>"));
        assert!(x.contains(r#"<UDF:TBNSE DESC="`TBNSE`">LT</UDF:TBNSE>"#));
        assert!(stock_groups_request("C").contains("<TYPE>StockGroup</TYPE>"));
    }

    #[test]
    fn parses_and_writes_stock_item_tickers() {
        // A UDF comes back namespaced and wrapped in a .LIST; a blank field is
        // simply absent.
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
 <STOCKITEM NAME="Larsen &amp; Toubro Ltd" RESERVEDNAME="">
  <NAME>Larsen &amp; Toubro Ltd</NAME>
  <UDF:TBNSE.LIST DESC="`TBNSE`" ISLIST="YES" TYPE="String" INDEX="28461">
   <UDF:TBNSE DESC="`TBNSE`"> lt </UDF:TBNSE>
  </UDF:TBNSE.LIST>
  <UDF:TBBSE.LIST DESC="`TBBSE`" ISLIST="YES" TYPE="String" INDEX="28462">
   <UDF:TBBSE DESC="`TBBSE`">LT</UDF:TBBSE>
  </UDF:TBBSE.LIST>
 </STOCKITEM>
 <STOCKITEM NAME="ITC Ltd"><NAME>ITC Ltd</NAME></STOCKITEM>
</COLLECTION></DATA></BODY></ENVELOPE>"#;
        let items = parse_stock_tickers(xml).unwrap();
        assert_eq!(
            items,
            vec![
                StockTickers { name: "Larsen & Toubro Ltd".into(), nse: Some("LT".into()), bse: Some("LT".into()) },
                StockTickers { name: "ITC Ltd".into(), nse: None, bse: None },
            ]
        );
        let req = stock_tickers_request("A & B");
        assert!(req.contains("<NATIVEMETHOD>TBNSE</NATIVEMETHOD>") && req.contains("A &amp; B"));
        let alter = alter_stock_tickers_envelope("Co", "M&M Ltd", "M&M", "");
        assert!(alter.contains(r#"<STOCKITEM NAME="M&amp;M Ltd" ACTION="Alter">"#));
        assert!(alter.contains(r#"<UDF:TBNSE DESC="`TBNSE`">M&amp;M</UDF:TBNSE>"#));
        assert!(alter.contains(r#"INDEX="28462"><UDF:TBBSE DESC="`TBBSE`"></UDF:TBBSE>"#));
    }

    #[test]
    fn parses_stock_holdings() {
        // Real response shape (live Tally, Dummy company, 2026-10-17): a union
        // of per-item Batch collections; a batch name held in two godowns is
        // two rows.
        let xml = r#"<ENVELOPE><HEADER><VERSION>1</VERSION><STATUS>1</STATUS></HEADER><BODY><DATA><COLLECTION>
    <BATCH NAME="20260410a Pur" RESERVEDNAME="">
     <MFDON TYPE="Date">20260410</MFDON>
     <NAME TYPE="String">20260410a Pur</NAME>
     <PARENT TYPE="String">Larsen &amp; Toubro Ltd</PARENT>
     <GODOWNNAME TYPE="String">NJ</GODOWNNAME>
     <OPENINGBALANCE TYPE="Quantity"> 9.00 Nos</OPENINGBALANCE>
     <OPENINGVALUE TYPE="Amount">-918.00</OPENINGVALUE>
    </BATCH>
    <BATCH NAME="20260410b Pur" RESERVEDNAME="">
     <MFDON TYPE="Date">20260410</MFDON>
     <NAME TYPE="String">20260410b Pur</NAME>
     <PARENT TYPE="String">Larsen &amp; Toubro Ltd</PARENT>
     <GODOWNNAME TYPE="String">Main Location</GODOWNNAME>
     <OPENINGBALANCE TYPE="Quantity"> 2.00 Nos</OPENINGBALANCE>
     <OPENINGVALUE TYPE="Amount">-230.00</OPENINGVALUE>
    </BATCH>
    <BATCH NAME="20260301 Pur" RESERVEDNAME="">
     <MFDON TYPE="Date">20260301</MFDON>
     <NAME TYPE="String">20260301 Pur</NAME>
     <PARENT TYPE="String">Larsen &amp; Toubro Ltd</PARENT>
     <GODOWNNAME TYPE="String">NJ</GODOWNNAME>
     <OPENINGBALANCE TYPE="Quantity">0.00 Nos</OPENINGBALANCE>
     <OPENINGVALUE TYPE="Amount">0.00</OPENINGVALUE>
    </BATCH>
   </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let rows = parse_stock_holdings(xml).unwrap();
        assert_eq!(rows.len(), 2, "zero-balance batches are dropped");
        assert_eq!(rows[0].stock_item, "Larsen & Toubro Ltd");
        assert_eq!(rows[0].batch, "20260410a Pur");
        assert_eq!(rows[0].godown.as_deref(), Some("NJ"));
        assert_eq!(rows[0].acquired.map(|d| d.to_string()).as_deref(), Some("2026-04-10"));
        assert_eq!((rows[0].qty, rows[0].value), (9, 91_800));
        assert_eq!(rows[1].godown.as_deref(), Some("Main Location"));
        assert_eq!((rows[1].qty, rows[1].value), (2, 23_000));
    }

    #[test]
    fn stock_holdings_request_unions_one_batch_collection_per_item() {
        let xml = stock_holdings_request(
            "Acme & Co",
            &["SBIN".to_string(), "L&T".to_string(), "Yes Bank Ltd.".to_string()],
            chrono::NaiveDate::from_ymd_opt(2026, 6, 11).unwrap(),
        )
        .unwrap();
        assert!(xml.contains("<SVCURRENTCOMPANY>Acme &amp; Co</SVCURRENTCOMPANY>"));
        assert!(xml.contains("<SVFROMDATE TYPE=\"Date\">20260611</SVFROMDATE>"));
        assert!(xml.contains("<COLLECTION>TBBatch0</COLLECTION><COLLECTION>TBBatch1</COLLECTION>"));
        // CHILDOF is a formula: names go in as quoted TDL string literals.
        assert!(xml.contains("<TYPE>Batch</TYPE><CHILDOF>\"L&amp;T\"</CHILDOF>"));
        assert!(xml.contains("<CHILDOF>\"Yes Bank Ltd.\"</CHILDOF>"));
    }

    #[test]
    fn tdl_string_quotes_names_tally_would_parse_as_formulas() {
        // Logical constants, numbers, operators, `$$`, `@`, brackets: all a
        // plain string once quoted.
        for (name, want) in [
            ("Yes Bank Ltd.", "\"Yes Bank Ltd.\""),
            ("No Name", "\"No Name\""),
            ("On Mobile", "\"On Mobile\""),
            ("63 Moons Ltd.", "\"63 Moons Ltd.\""),
            ("3M India", "\"3M India\""),
            ("Bajaj-Auto", "\"Bajaj-Auto\""),
            ("A + B : C", "\"A + B : C\""),
            ("$$Name @x (1)", "\"$$Name @x (1)\""),
            ("M&M <x>", "\"M&amp;M &lt;x&gt;\""),
        ] {
            assert_eq!(tdl_string(name).unwrap(), want, "{name}");
        }
        // A double quote can't live inside a TDL literal: refuse, don't mangle.
        assert!(tdl_string("Say \"Hi\" Ltd").is_err());
        assert!(stock_holdings_request(
            "Acme",
            &["Say \"Hi\" Ltd".to_string()],
            chrono::NaiveDate::from_ymd_opt(2026, 6, 11).unwrap()
        )
        .is_err());
    }

    #[test]
    fn parses_companies() {
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
            <COMPANY><NAME>Acme Pvt Ltd</NAME><GUID>abc-1</GUID></COMPANY>
            <COMPANY><NAME>Beta LLP</NAME><GUID>abc-2</GUID></COMPANY>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let c = parse_companies(xml).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].name, "Acme Pvt Ltd");
        assert_eq!(c[0].guid, "abc-1");
    }

    #[test]
    fn parses_ledgers_with_bankdetails_balances_and_link_udfs() {
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
            <LEDGER NAME="HDFC Bank A/c">
                <GUID>led-1</GUID>
                <PARENT>Bank Accounts</PARENT>
                <BANKDETAILS TYPE="String">50100123456789</BANKDETAILS>
                <OPENINGBALANCE>-1462.16</OPENINGBALANCE>
                <CLOSINGBALANCE>251.84</CLOSINGBALANCE>
            </LEDGER>
            <LEDGER NAME="Sales">
                <GUID>led-2</GUID>
                <PARENT>Sales Accounts</PARENT>
            </LEDGER>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let l = parse_ledgers(xml).unwrap();
        assert_eq!(l.len(), 2);
        let bank = &l[0];
        assert_eq!(bank.guid, "led-1");
        assert_eq!(bank.name, "HDFC Bank A/c");
        assert!(bank.is_bank);
        assert_eq!(bank.bank_account_no.as_deref(), Some("50100123456789"));
        assert_eq!(bank.opening_balance, Some(-146216));
        assert_eq!(bank.closing_balance, Some(25184));
        assert!(!l[1].is_bank);

        // The intercompany UDFs, and the provisional link group by parent.
        let xml = r#"<ENVELOPE><BODY><DATA><COLLECTION>
            <LEDGER NAME="Loan from B">
                <GUID>led-1</GUID>
                <PARENT>Family Loans</PARENT>
                <LINKEDCOMPANY>Company B</LINKEDCOMPANY>
                <LINKEDLEDGER>Loan from A</LINKEDLEDGER>
            </LEDGER>
            <LEDGER NAME="Unlinked Card">
                <GUID>led-2</GUID>
                <PARENT>Add-on Cards</PARENT>
            </LEDGER>
        </COLLECTION></DATA></BODY></ENVELOPE>"#;
        let l = parse_ledgers(xml).unwrap();
        assert_eq!(l[0].link_group, Some(LinkGroupKind::FamilyLoan));
        assert_eq!(l[0].linked_company_guid.as_deref(), Some("Company B"));
        assert_eq!(l[0].linked_ledger_guid.as_deref(), Some("Loan from A"));
        assert_eq!(l[1].link_group, Some(LinkGroupKind::AddonCard));
        assert_eq!(l[1].linked_company_guid, None);
    }

    #[test]
    fn amount_parsing_signed_paise() {
        assert_eq!(parse_amount("251.84"), Some(25184));
        assert_eq!(parse_amount("-1,462.16"), Some(-146216));
        assert_eq!(parse_amount("1000"), Some(100000));
        assert_eq!(parse_amount(""), None);
    }

    #[test]
    fn alter_ledger_link_envelope_contains_udf_tags() {
        let xml = alter_ledger_link_envelope(
            "Company A",
            "Loan from B",
            "guid-a",
            "Company B",
            "Loan from A",
        );
        assert!(xml.contains("<LINKEDCOMPANY>Company B</LINKEDCOMPANY>"));
        assert!(xml.contains("<LINKEDLEDGER>Loan from A</LINKEDLEDGER>"));
        assert!(xml.contains(r#"NAME="Loan from B""#));
        assert!(xml.contains(r#"GUID="guid-a""#));
    }

    #[test]
    fn paise_to_decimal_formats() {
        assert_eq!(paise_to_decimal(50000), "500.00");
        assert_eq!(paise_to_decimal(12345), "123.45");
        assert_eq!(paise_to_decimal(5), "0.05");
        assert_eq!(paise_to_decimal(-12345), "123.45");
    }

    #[test]
    fn voucher_message_signs_escapes_and_format() {
        let date = chrono::NaiveDate::from_ymd_opt(2025, 5, 2).unwrap();
        let xml = voucher_message(
            "TALLYBRIDGE-7",
            "Receipt",
            date,
            "Salary credit",
            "HDFC Bank A/c",
            "Suspense",
            50000,
        );
        assert!(xml.contains(r#"VCHTYPE="Receipt""#));
        assert!(xml.contains("<VOUCHERTYPENAME>Receipt</VOUCHERTYPENAME>"));
        assert!(xml.contains(r#"REMOTEID="TALLYBRIDGE-7""#));
        assert!(xml.contains("<DATE>20250502</DATE>"));
        assert!(xml.contains("<NARRATION>Salary credit</NARRATION>"));
        // Debit ledger first, negative amount; credit ledger second, positive.
        let debit_at = xml.find("HDFC Bank A/c").unwrap();
        let credit_at = xml.find("Suspense").unwrap();
        assert!(debit_at < credit_at);
        assert!(xml.contains("<AMOUNT>-500.00</AMOUNT>"));
        assert!(xml.contains("<AMOUNT>500.00</AMOUNT>"));
        let xml = voucher_message("R-1", "Payment", date, "", "A & B Ltd", "Cash", 100);
        assert!(xml.contains("A &amp; B Ltd"));
    }

    #[test]
    fn ledgers_request_as_of_sets_the_period() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 4, 30).unwrap();
        let xml = ledgers_request_as_of("Acme", d);
        assert!(xml.contains("<SVFROMDATE TYPE=\"Date\">20260430</SVFROMDATE>"));
        assert!(xml.contains("<SVTODATE TYPE=\"Date\">20260430</SVTODATE>"));
        assert!(xml.contains("<NATIVEMETHOD>CLOSINGBALANCE</NATIVEMETHOD>"));
        assert!(!ledgers_request("Acme").contains("SVTODATE"));
    }

    #[test]
    fn voucher_response_requires_a_created_or_altered_voucher() {
        let created = r#"<ENVELOPE><BODY><DATA><IMPORTRESULT>
            <CREATED>1</CREATED><ALTERED>0</ALTERED><DELETED>0</DELETED><LASTVCHID>42</LASTVCHID>
            <LASTMID>0</LASTMID><COMBINED>0</COMBINED><IGNORED>0</IGNORED><ERRORS>0</ERRORS>
            <CANCELLED>0</CANCELLED><EXCEPTIONS>0</EXCEPTIONS>
        </IMPORTRESULT></DATA></BODY></ENVELOPE>"#;
        assert!(parse_voucher_response(created).is_ok());
        let altered = created.replace("<CREATED>1</CREATED><ALTERED>0</ALTERED>", "<CREATED>0</CREATED><ALTERED>1</ALTERED>");
        assert!(parse_voucher_response(&altered).is_ok());

        let ignored = created.replace("<CREATED>1</CREATED>", "<CREATED>0</CREATED>").replace("<IGNORED>0</IGNORED>", "<IGNORED>1</IGNORED>");
        assert!(parse_voucher_response(&ignored).unwrap_err().to_string().contains("ignored 1"));
        let exception = created.replace("<EXCEPTIONS>0</EXCEPTIONS>", "<EXCEPTIONS>1</EXCEPTIONS>");
        assert!(parse_voucher_response(&exception).is_err());
        assert!(parse_voucher_response("<html><body>OK</body></html>").is_err());
        assert!(parse_voucher_response("").is_err());
    }

    #[test]
    fn parse_import_response_ok_and_error() {
        let ok = r#"<ENVELOPE><BODY><DATA><IMPORTRESULT>
            <CREATED>0</CREATED><ALTERED>1</ALTERED><ERRORS>0</ERRORS>
        </IMPORTRESULT></DATA></BODY></ENVELOPE>"#;
        assert!(parse_import_response(ok).is_ok());

        let failed = r#"<ENVELOPE><BODY><DATA><IMPORTRESULT>
            <CREATED>0</CREATED><ALTERED>0</ALTERED><ERRORS>1</ERRORS>
        </IMPORTRESULT></DATA><LINEERROR>Could not alter ledger</LINEERROR></BODY></ENVELOPE>"#;
        let err = parse_import_response(failed).unwrap_err();
        assert!(err.to_string().contains("Could not alter ledger"));
    }
}
