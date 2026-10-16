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

/// XML tag names for the LINKEDCOMPANY/LINKEDLEDGER UDFs added via TDL.
/// **Not yet verified against the live TDL** — if Tally rejects these (or
/// silently ignores them on export/ALTER), check whether the TDL instead
/// exposes them under a `UDF:` namespace prefix and update these two
/// constants; every read/write of the fields goes through them.
const LINKED_COMPANY_TAG: &str = "LINKEDCOMPANY";
const LINKED_LEDGER_TAG: &str = "LINKEDLEDGER";

/// Escape text for inclusion in a Tally XML body.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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
        <SVCURRENTCOMPANY>{company}</SVCURRENTCOMPANY>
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
/// roles classify by; see [`group_roles`]).
/// **Not yet verified against a live Tally** (the ledgers/companies requests
/// are) — if Tally returns nothing, check the `<TYPE>` object name first.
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
/// fields. **Not yet verified against a live Tally** — same collection shape as
/// the verified holdings request, fetching the UDFs as methods the way the
/// ledger request fetches LINKEDCOMPANY.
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
                    if cur.name.is_empty() {
                        cur.name = attr_name.take().unwrap_or_default();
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

/// One UDF value in Tally's import shape (the shape it exports).
fn udf_xml(tag: &str, index: u32, value: &str) -> String {
    format!(
        "<UDF:{tag}.LIST DESC=\"`{tag}`\" ISLIST=\"YES\" TYPE=\"String\" INDEX=\"{index}\"><UDF:{tag} DESC=\"`{tag}`\">{}</UDF:{tag}></UDF:{tag}.LIST>",
        escape(value)
    )
}

/// ALTER a stock item's NSE/BSE ticker fields (blank clears one). **Not yet
/// verified against a live Tally** — the UDFs are written in the shape Tally
/// exports them.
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

/// Envelope requesting **every stock item's batch allocations, company-wide,
/// as of `as_of`** — Tally reports a batch's `OPENINGBALANCE` etc. as the
/// balance carried into the `SVFROMDATE`..`SVTODATE` period, so passing the
/// same date for both yields a point-in-time snapshot (the day's opening =
/// the closing of everything before it). **Verified against a live Tally**
/// (payload supplied by the app's user): a `StockItem` collection fetching
/// `Name` and the wildcarded `BatchAllocations.*` — unlike the per-item
/// `Batches` collection tried first, this one **does** carry `GODOWNNAME` per
/// batch, closing the godown gap.
pub fn stock_holdings_request(company: &str, as_of: chrono::NaiveDate) -> String {
    let date = as_of.format("%Y%m%d").to_string();
    format!(
        r#"<ENVELOPE>
    <HEADER>
        <VERSION>1</VERSION>
        <TALLYREQUEST>Export</TALLYREQUEST>
        <TYPE>Collection</TYPE>
        <ID>CustomBatchGodownStock</ID>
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

                    <COLLECTION NAME="CustomBatchGodownStock" ISMODIFY="No">
                        <TYPE>StockItem</TYPE>
                        <NATIVEMETHOD>Name</NATIVEMETHOD>
                        <NATIVEMETHOD>BatchAllocations.*</NATIVEMETHOD>
                    </COLLECTION>

                </TDLMESSAGE>
            </TDL>

        </DESC>
    </BODY>
</ENVELOPE>"#,
        company = escape(company),
    )
}

/// Parse the company-wide stock-item/batch response into typed rows. Each
/// `<STOCKITEM NAME="...">` carries zero or more `<BATCHALLOCATIONS.LIST>`
/// children (`BATCHNAME`, `GODOWNNAME`, `MFDON`, `OPENINGBALANCE` — the
/// balance as of the snapshot date; `OPENINGVALUE`/`OPENINGRATE` are ignored,
/// a batch's rate in the rendered voucher always comes from the trade line's
/// own rate, never the Tally balance). A zero-balance batch, or a `STOCKITEM`
/// with no batches at all (`<BATCHALLOCATIONS.LIST> </BATCHALLOCATIONS.LIST>`,
/// e.g. an item never yet purchased), contributes no row.
pub fn parse_stock_holdings(xml: &str) -> Result<Vec<crate::models::StockBatchBalance>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut rows = Vec::new();
    let mut stock_item: Option<String> = None;
    let mut in_batch = false;
    let mut batch_name: Option<String> = None;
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
                if t == "STOCKITEM" {
                    stock_item = attr(&e, "NAME");
                } else if t == "BATCHALLOCATIONS.LIST" {
                    in_batch = true;
                    (batch_name, godown, mfdon, qty, value) = (None, None, None, None, None);
                } else if in_batch {
                    field = Some(t);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = field.as_deref() {
                    let val = t.unescape().unwrap_or_default().trim().to_string();
                    if val.is_empty() {
                        buf.clear();
                        continue;
                    }
                    match f {
                        "BATCHNAME" => batch_name = Some(val),
                        "GODOWNNAME" => godown = Some(val),
                        "MFDON" => mfdon = Some(val),
                        "OPENINGBALANCE" if qty.is_none() => qty = parse_stock_qty(&val),
                        // Batch acquisition cost (Tally stores it negative for an
                        // asset); kept absolute in paise for the demerger split.
                        "OPENINGVALUE" if value.is_none() => value = parse_amount(&val).map(i64::abs),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let t = local_name(e.name().as_ref());
                if t == "BATCHALLOCATIONS.LIST" {
                    let q = qty.take().unwrap_or(0);
                    if q != 0 {
                        if let Some(item) = stock_item.clone() {
                            rows.push(crate::models::StockBatchBalance {
                                stock_item: item,
                                godown: godown.take(),
                                batch: batch_name.take().unwrap_or_default(),
                                acquired: mfdon.take().as_deref().and_then(parse_tally_date),
                                qty: q,
                                rate: 0,
                                value: value.take().unwrap_or(0),
                            });
                        }
                    }
                    in_batch = false;
                } else if t == "STOCKITEM" {
                    stock_item = None;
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
                    let name = cur_name.take().or_else(|| attr_name.take()).unwrap_or_default();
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

/// Parse a companies-collection response into typed companies.
pub fn parse_companies(xml: &str) -> Result<Vec<TallyCompany>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut companies = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_guid: Option<String> = None;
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
                            companies.push(TallyCompany { guid, name });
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
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "LEDGER" {
                    let name = name.take().or_else(|| ledger_name_attr.take());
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
fn parse_amount(s: &str) -> Option<i64> {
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
/// Two ledger lines (we never emit more): the debit ledger and the credit
/// ledger. Tally's sign convention is that a **debit** carries
/// `ISDEEMEDPOSITIVE Yes` with a **negative** amount, and a **credit**
/// `ISDEEMEDPOSITIVE No` with a positive amount. `remote_id` is a stable
/// per-entry key so a re-push ALTERs the same voucher rather than duplicating.
/// `voucher_type` is one of `Receipt` / `Payment` / `Contra` / `Journal`.
pub fn voucher_message(
    remote_id: &str,
    voucher_type: &str,
    date: chrono::NaiveDate,
    narration: &str,
    debit_ledger: &str,
    credit_ledger: &str,
    amount_paise: i64,
) -> String {
    let date = date.format("%Y%m%d").to_string();
    let amount = paise_to_decimal(amount_paise);
    format!(
        r#"<TALLYMESSAGE xmlns:UDF="TallyUDF">
  <VOUCHER REMOTEID="{remote_id}" VCHTYPE="{vtype}" ACTION="Create" OBJVIEW="Accounting Voucher View">
    <DATE>{date}</DATE>
    <EFFECTIVEDATE>{date}</EFFECTIVEDATE>
    <VOUCHERTYPENAME>{vtype}</VOUCHERTYPENAME>
    <NARRATION>{narration}</NARRATION>
    <ALLLEDGERENTRIES.LIST>
      <LEDGERNAME>{debit}</LEDGERNAME>
      <ISDEEMEDPOSITIVE>Yes</ISDEEMEDPOSITIVE>
      <AMOUNT>-{amount}</AMOUNT>
    </ALLLEDGERENTRIES.LIST>
    <ALLLEDGERENTRIES.LIST>
      <LEDGERNAME>{credit}</LEDGERNAME>
      <ISDEEMEDPOSITIVE>No</ISDEEMEDPOSITIVE>
      <AMOUNT>{amount}</AMOUNT>
    </ALLLEDGERENTRIES.LIST>
  </VOUCHER>
</TALLYMESSAGE>"#,
        remote_id = escape(remote_id),
        vtype = escape(voucher_type),
        narration = escape(narration),
        debit = escape(debit_ledger),
        credit = escape(credit_ledger),
    )
}

/// Parse a Tally voucher-import response — same shape as any `Import Data`
/// reply (an `<ERRORS>` count and per-message `<LINEERROR>`).
pub fn parse_voucher_response(xml: &str) -> Result<()> {
    parse_import_response(xml)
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
    }

    #[test]
    fn parses_live_stock_item_shape_with_company_scoped_guids() {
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
        // Real CustomBatchGodownStock response shape (verified against a live
        // Tally): company-wide stock items, each with 0+ batch allocations.
        let xml = r#"<ENVELOPE>
 <HEADER>
  <VERSION>1</VERSION>
  <STATUS>1</STATUS>
 </HEADER>
 <BODY>
  <DATA>
   <COLLECTION ISMSTDEPTYPE="Yes" MSTDEPTYPE="512">
    <STOCKITEM NAME="Gold Bar (999) 5 Gms" RESERVEDNAME="">
     <LANGUAGENAME.LIST>
      <NAME.LIST TYPE="String">
       <NAME>Gold Bar (999) 5 Gms</NAME>
      </NAME.LIST>
      <LANGUAGEID TYPE="Number"> 1033</LANGUAGEID>
     </LANGUAGENAME.LIST>
     <BATCHALLOCATIONS.LIST>     </BATCHALLOCATIONS.LIST>
    </STOCKITEM>
    <STOCKITEM NAME="Larsen &amp; Toubro Ltd" RESERVEDNAME="">
     <HASMFGDATE TYPE="Logical">Yes</HASMFGDATE>
     <LANGUAGENAME.LIST>
      <NAME.LIST TYPE="String">
       <NAME>Larsen &amp; Toubro Ltd</NAME>
      </NAME.LIST>
      <LANGUAGEID TYPE="Number"> 1033</LANGUAGEID>
     </LANGUAGENAME.LIST>
     <BATCHALLOCATIONS.LIST>
      <MFDON>20230515</MFDON>
      <GODOWNNAME>NJ India Invest Pvt Ltd</GODOWNNAME>
      <BATCHNAME>20230515 Pur</BATCHNAME>
      <OPENINGBALANCE> 6 Nos</OPENINGBALANCE>
      <OPENINGVALUE>-2581.59</OPENINGVALUE>
      <OPENINGRATE>430.27/Nos</OPENINGRATE>
      <EXPIRYPERIOD/>
     </BATCHALLOCATIONS.LIST>
     <BATCHALLOCATIONS.LIST>
      <MFDON>20230606</MFDON>
      <GODOWNNAME>NJ India Invest Pvt Ltd</GODOWNNAME>
      <BATCHNAME>20230606 Pur</BATCHNAME>
      <OPENINGBALANCE> 30 Nos</OPENINGBALANCE>
      <OPENINGVALUE>-13264.88</OPENINGVALUE>
      <OPENINGRATE>442.16/Nos</OPENINGRATE>
      <EXPIRYPERIOD/>
     </BATCHALLOCATIONS.LIST>
    </STOCKITEM>
    <STOCKITEM NAME="Zero Held Ltd" RESERVEDNAME="">
     <LANGUAGENAME.LIST>
      <NAME.LIST TYPE="String">
       <NAME>Zero Held Ltd</NAME>
      </NAME.LIST>
      <LANGUAGEID TYPE="Number"> 1033</LANGUAGEID>
     </LANGUAGENAME.LIST>
     <BATCHALLOCATIONS.LIST>
      <MFDON>20200101</MFDON>
      <GODOWNNAME>Zerodha</GODOWNNAME>
      <BATCHNAME>20200101 Pur</BATCHNAME>
      <OPENINGBALANCE>0 Nos</OPENINGBALANCE>
      <OPENINGVALUE>0.00</OPENINGVALUE>
      <OPENINGRATE>0.00/Nos</OPENINGRATE>
      <EXPIRYPERIOD/>
     </BATCHALLOCATIONS.LIST>
    </STOCKITEM>
   </COLLECTION>
  </DATA>
 </BODY>
</ENVELOPE>"#;
        let rows = parse_stock_holdings(xml).unwrap();
        // "Gold Bar" has no batches at all; "Zero Held" has one but at zero
        // balance — neither contributes a row. Two rows from ITC Ltd.
        assert_eq!(rows.len(), 2);
        // The `NAME` attribute is XML-escaped (`&amp;`) and must be decoded so
        // it matches our stored stock-item name "Larsen & Toubro Ltd".
        assert_eq!(rows[0].stock_item, "Larsen & Toubro Ltd");
        assert_eq!(rows[0].batch, "20230515 Pur");
        assert_eq!(rows[0].godown.as_deref(), Some("NJ India Invest Pvt Ltd"));
        assert_eq!(rows[0].acquired.map(|d| d.to_string()).as_deref(), Some("2023-05-15"));
        assert_eq!(rows[0].qty, 6);
        assert_eq!(rows[0].rate, 0); // ignored — batch rate always comes from the trade line
        assert_eq!(rows[0].value, 258159); // |OPENINGVALUE| in paise, the demerger cost basis
        assert_eq!(rows[1].batch, "20230606 Pur");
        assert_eq!(rows[1].qty, 30);
        assert_eq!(rows[1].value, 1326488);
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
    fn parses_ledgers_with_bankdetails_and_balances() {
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
    }

    #[test]
    fn amount_parsing_signed_paise() {
        assert_eq!(parse_amount("251.84"), Some(25184));
        assert_eq!(parse_amount("-1,462.16"), Some(-146216));
        assert_eq!(parse_amount("1000"), Some(100000));
        assert_eq!(parse_amount(""), None);
    }

    #[test]
    fn parses_linked_company_and_ledger_udfs() {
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
    fn voucher_type_matrix() {
        assert_eq!(voucher_type(true, true), "Contra");
        assert_eq!(voucher_type(true, false), "Receipt");
        assert_eq!(voucher_type(false, true), "Payment");
        assert_eq!(voucher_type(false, false), "Journal");
    }

    #[test]
    fn paise_to_decimal_formats() {
        assert_eq!(paise_to_decimal(50000), "500.00");
        assert_eq!(paise_to_decimal(12345), "123.45");
        assert_eq!(paise_to_decimal(5), "0.05");
        assert_eq!(paise_to_decimal(-12345), "123.45");
    }

    #[test]
    fn voucher_message_signs_and_format() {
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
    }

    #[test]
    fn voucher_message_escapes_ledger_names() {
        let date = chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        let xml = voucher_message("R-1", "Payment", date, "", "A & B Ltd", "Cash", 100);
        assert!(xml.contains("A &amp; B Ltd"));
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
