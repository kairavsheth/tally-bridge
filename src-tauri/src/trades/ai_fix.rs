//! Claude Code fallback for contract notes that fail reconciliation.
//!
//! When a deterministic parse fails or doesn't reconcile (`reconcile::check`),
//! the file is handed to the **Claude Code CLI** in print mode
//! (`claude -p --output-format json`), run in a fresh, **isolated temp folder**
//! that holds only:
//!
//! - `contract-note.<ext>` — the original document (Claude Code reads PDFs),
//! - the intermediate artifacts the parser saw (`docling.md`, `pdf-text.txt`,
//!   `sheets.tsv` for workbooks Claude can't open itself),
//! - `extracted.json` — what the parser extracted, in the answer's own schema,
//! - `issues.txt` — the reconciliation errors (or the parse error).
//!
//! The prompt (sent on stdin, so no argument quoting/length limits — and safe
//! for a `.cmd` shim on Windows) asks for the corrected extraction as JSON in
//! the schema below. Only read-only tools are allowed (`Read`, `Glob`,
//! `Grep`); editing, shell and web tools are disallowed. The answer is mapped
//! back to a `ParsedTradeFile` and **re-reconciled by the caller** — the AI's
//! output is never trusted on its own. The folder is removed afterwards.
//!
//! The command is configurable (setting `trades.aiFixCommand`, default
//! `claude`); an empty value disables the fallback.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{charges, value, ParsedTradeFile, ParsedTradeGroup};
use crate::error::{Error, Result};
use crate::models::{TradeCharge, TradeLine};

/// Settings key holding the Claude Code command ("" disables the fallback).
pub const AI_COMMAND_KEY: &str = "trades.aiFixCommand";
/// Used when the setting was never written. Mirrored by the Settings UI.
pub const DEFAULT_AI_COMMAND: &str = "claude";
/// Hard limit on one correction run.
const TIMEOUT: Duration = Duration::from_secs(8 * 60);

/// Everything the fallback gets to see for one file.
pub struct FixRequest {
    pub file_name: String,
    /// Lower-case extension of the original file.
    pub ext: String,
    pub bytes: Vec<u8>,
    /// Extra artifacts as (file name, content), e.g. ("docling.md", …).
    pub extras: Vec<(String, String)>,
    /// The deterministic parse, when it produced anything.
    pub parsed: Option<ParsedTradeFile>,
    /// Why the deterministic parse failed, or the reconciliation issues.
    pub issues: Vec<String>,
    /// Unique-ish tag for the folder name (the file hash).
    pub tag: String,
}

/// What the fallback concluded.
#[derive(Debug)]
pub enum FixOutcome {
    /// A corrected extraction (still to be re-reconciled by the caller), plus
    /// the model's note on what it changed.
    Corrected(ParsedTradeFile, Option<String>),
    /// The document is not a broker contract note (e.g. a transaction report).
    NotContractNote(String),
}

// --- answer schema -----------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiFile {
    #[serde(default = "yes")]
    is_contract_note: bool,
    #[serde(default)]
    not_contract_note_reason: Option<String>,
    #[serde(default)]
    broker: String,
    #[serde(default)]
    contract_notes: Vec<AiNote>,
    #[serde(default)]
    notes: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiNote {
    #[serde(default)]
    contract_no: Option<String>,
    #[serde(default)]
    trade_date: String,
    #[serde(default)]
    investor: String,
    #[serde(default)]
    demat: Option<String>,
    #[serde(default)]
    pay_in_pay_out_obligation: Value,
    #[serde(default)]
    net_amount: Value,
    #[serde(default)]
    trades: Vec<AiTrade>,
    #[serde(default)]
    charges: Vec<AiCharge>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiTrade {
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    isin: Option<String>,
    #[serde(default)]
    security_name: Option<String>,
    #[serde(default)]
    side: String,
    #[serde(default)]
    quantity: Value,
    #[serde(default)]
    rate: Value,
    #[serde(default)]
    amount: Value,
    #[serde(default)]
    exchange: Option<String>,
    #[serde(default)]
    order_no: Option<String>,
    #[serde(default)]
    trade_no: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiCharge {
    #[serde(default)]
    name: String,
    #[serde(default)]
    amount: Value,
}

const SCHEMA: &str = r#"{
  "isContractNote": true,
  "notContractNoteReason": null,
  "broker": "Zerodha Broking Limited",
  "contractNotes": [
    {
      "contractNo": "CNT-24/25-166320619",
      "tradeDate": "2024-10-16",
      "investor": "NAME OF THE CLIENT",
      "demat": "UCC / client code / demat BO id, or null",
      "payInPayOutObligation": -803.00,
      "netAmount": -838.32,
      "trades": [
        {
          "symbol": "ASIANPAINT",
          "isin": "INE021A01026",
          "securityName": "ASIAN PAINTS LIMITED",
          "side": "sell",
          "quantity": 5,
          "rate": 3076.90,
          "amount": 15384.50,
          "exchange": "NSE",
          "orderNo": null,
          "tradeNo": null
        }
      ],
      "charges": [
        { "name": "Securities transaction tax", "amount": 32.00 }
      ]
    }
  ],
  "notes": "one or two sentences on what you corrected"
}"#;

fn prompt(file_name: &str, ext: &str, extras: &[(String, String)]) -> String {
    let extra_list: String = extras
        .iter()
        .map(|(n, _)| format!("- `{n}`\n"))
        .collect();
    format!(
        "You are correcting the extraction of an Indian stock-broker CONTRACT NOTE for an \
accounting import. Work only with the files in the current folder:\n\
- `contract-note.{ext}` — the original document (originally named \"{file_name}\")\n\
{extra_list}\
- `extracted.json` — what an automatic parser extracted (may be wrong or incomplete; null if it failed)\n\
- `issues.txt` — why that extraction was rejected (reconciliation errors or a parse error)\n\
\n\
Read the original document carefully and produce the COMPLETE, CORRECT extraction. \
Every figure must be copied from the document, never invented. Rules:\n\
1. One entry in `contractNotes` per contract note in the document (a workbook may hold one per sheet).\n\
2. `trades`: every equity/ETF buy or sell. Aggregate per security and side only if the document itself \
prints a per-security summary (weighted average price); otherwise list each trade row. \
`side` is \"buy\" or \"sell\". `quantity` is a positive whole number. `rate` is the gross price per unit \
BEFORE brokerage (the weighted average / trade price, up to 4 decimals). `amount` = quantity × rate, \
in rupees, positive, before any levies.\n\
3. Do NOT include corporate actions (bonus, split, demerger, rights), IPO allotments, off-market \
transfers or dividends. Do NOT include derivatives/F&O lines.\n\
4. `charges`: every levy charged on the note (brokerage, exchange transaction charges, clearing, \
SEBI fees, IPFT, GST components, STT, stamp duty, rounding, …), each once, from the TOTAL / NET TOTAL \
column. `amount` in rupees: POSITIVE for a cost charged to the client, NEGATIVE for a credit given back. \
Skip zero lines and skip totals/subtotals (e.g. \"Total taxable value of supply\").\n\
5. `payInPayOutObligation` = the printed pay-in/pay-out obligation (sells − buys before levies): \
positive when receivable by the client, negative when payable. `netAmount` = the printed net amount \
receivable by / (payable by) the client, same sign convention. Use null only if truly not printed.\n\
6. Check your answer: Σ sell amounts − Σ buy amounts must equal payInPayOutObligation (±₹1), and \
payInPayOutObligation − Σ charge amounts must equal netAmount (±₹0.05). Each trade's \
quantity × rate must equal its amount.\n\
7. `investor` = the client's name exactly as printed; `contractNo` = the contract note number; \
`tradeDate` as YYYY-MM-DD; `broker` = the broker's (trading member's) name.\n\
8. If the document is NOT a broker contract note (e.g. a transaction/holding report, ledger, \
P&L statement), answer {{\"isContractNote\": false, \"notContractNoteReason\": \"…\"}}.\n\
\n\
Reply with ONLY the JSON object (no prose, no code fences), in exactly this shape:\n{SCHEMA}\n"
    )
}

// --- running the CLI -----------------------------------------------------------

/// Run the fallback for one file. Blocking work happens on a blocking thread.
pub async fn fix(command: &str, req: FixRequest) -> Result<FixOutcome> {
    let command = command.trim().to_string();
    if command.is_empty() {
        return Err(Error::InvalidInput(
            "the Claude Code fallback is disabled (no command set in Settings)".into(),
        ));
    }
    tokio::task::spawn_blocking(move || run_blocking(&command, req))
        .await
        .map_err(|e| Error::InvalidInput(format!("Claude Code task failed: {e}")))?
}

fn run_blocking(command: &str, req: FixRequest) -> Result<FixOutcome> {
    let dir = make_dir(&req.tag)?;
    let result = (|| {
        stage(&dir, &req)?;
        let stdout = run_cli(command, &dir, &prompt(&req.file_name, &req.ext, &req.extras))?;
        interpret(&stdout)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn make_dir(tag: &str) -> Result<PathBuf> {
    let safe: String = tag.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir()
        .join("tally-bridge-ai")
        .join(format!("{safe}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|e| Error::InvalidInput(format!("could not create the Claude Code work folder: {e}")))?;
    Ok(dir)
}

fn stage(dir: &Path, req: &FixRequest) -> Result<()> {
    let w = |name: &str, bytes: &[u8]| {
        std::fs::write(dir.join(name), bytes)
            .map_err(|e| Error::InvalidInput(format!("could not stage {name} for Claude Code: {e}")))
    };
    w(&format!("contract-note.{}", req.ext), &req.bytes)?;
    for (name, content) in &req.extras {
        w(name, content.as_bytes())?;
    }
    let extracted = match &req.parsed {
        Some(p) => serde_json::to_string_pretty(&to_ai(p)).unwrap_or_else(|_| "null".into()),
        None => "null".into(),
    };
    w("extracted.json", extracted.as_bytes())?;
    let issues: String = req.issues.iter().map(|i| format!("- {i}\n")).collect();
    w("issues.txt", issues.as_bytes())
}

/// Spawn `command -p --output-format json …` in `dir`, feed the prompt on
/// stdin, and wait (bounded by `TIMEOUT`). Returns stdout.
/// The fixed arguments the CLI is run with (the prompt goes on stdin).
pub const CLI_ARGS: [&str; 7] = [
    "-p",
    "--output-format",
    "json",
    "--allowedTools",
    "Read,Glob,Grep",
    "--disallowedTools",
    "Bash,Edit,Write,NotebookEdit,WebFetch,WebSearch,Agent",
];

fn run_cli(command: &str, dir: &Path, prompt: &str) -> Result<String> {
    let args = CLI_ARGS;
    let spawn = |cmd: &str| {
        Command::new(cmd)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    let mut child = match spawn(command) {
        Ok(c) => c,
        // An npm-installed CLI is a `.cmd` shim on Windows, which a bare name
        // doesn't resolve to.
        Err(e)
            if cfg!(windows)
                && e.kind() == std::io::ErrorKind::NotFound
                && Path::new(command).extension().is_none() =>
        {
            spawn(&format!("{command}.cmd")).map_err(|e| not_runnable(command, e))?
        }
        Err(e) => return Err(not_runnable(command, e)),
    };

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .map_err(|e| Error::InvalidInput(format!("could not send the prompt to Claude Code: {e}")))?;
    } // dropped: EOF

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_end(&mut s);
        }
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_end(&mut s);
        }
        s
    });

    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::InvalidInput(format!(
                    "Claude Code did not finish within {} minutes",
                    TIMEOUT.as_secs() / 60
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => return Err(Error::InvalidInput(format!("waiting for Claude Code failed: {e}"))),
        }
    };
    let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
    if !status.success() && stdout.trim().is_empty() {
        return Err(Error::InvalidInput(format!(
            "Claude Code exited with {status}: {}",
            first_line(&stderr)
        )));
    }
    Ok(stdout)
}

fn not_runnable(command: &str, e: std::io::Error) -> Error {
    Error::InvalidInput(format!(
        "could not run Claude Code ('{command}'): {e}. Install the Claude Code CLI and sign in, or set \
         the full path to it in Settings → Trade import (a GUI app often doesn't see your shell's PATH)."
    ))
}

fn first_line(s: &str) -> String {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or("no output").chars().take(300).collect()
}

/// Read the `--output-format json` envelope and the answer inside it.
fn interpret(stdout: &str) -> Result<FixOutcome> {
    let envelope: Value = serde_json::from_str(stdout.trim()).map_err(|e| {
        Error::InvalidInput(format!("Claude Code returned unreadable output ({e}): {}", first_line(stdout)))
    })?;
    let text = envelope.get("result").and_then(Value::as_str).unwrap_or_default();
    if envelope.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
        return Err(Error::InvalidInput(format!("Claude Code reported an error: {}", first_line(text))));
    }
    let answer = extract_json(text).ok_or_else(|| {
        Error::InvalidInput(format!("Claude Code's answer held no JSON: {}", first_line(text)))
    })?;
    let ai: AiFile = serde_json::from_str(answer)
        .map_err(|e| Error::InvalidInput(format!("Claude Code's answer didn't match the schema: {e}")))?;
    if !ai.is_contract_note {
        return Ok(FixOutcome::NotContractNote(
            ai.not_contract_note_reason.unwrap_or_else(|| "not a broker contract note".into()),
        ));
    }
    let notes = ai.notes.clone().filter(|n| !n.trim().is_empty());
    Ok(FixOutcome::Corrected(from_ai(ai)?, notes))
}

/// The outermost `{ … }` in the answer (tolerates fences / stray prose).
fn extract_json(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

// --- mapping -----------------------------------------------------------------

fn num_text(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn paise(v: &Value) -> Option<i64> {
    num_text(v).and_then(|s| value::parse_paise(&s))
}

fn opt(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty() && *s != "null").map(str::to_string)
}

fn from_ai(ai: AiFile) -> Result<ParsedTradeFile> {
    let mut out = ParsedTradeFile {
        broker: super::broker_slug(&ai.broker),
        ..Default::default()
    };
    for (i, n) in ai.contract_notes.into_iter().enumerate() {
        let Some(trade_date) = value::parse_date(&n.trade_date) else {
            out.warnings.push(format!("contract #{}: unreadable trade date '{}'", i + 1, n.trade_date));
            continue;
        };
        let trades = n
            .trades
            .iter()
            .map(|t| {
                let side = t.side.trim().to_lowercase();
                let symbol = t.symbol.trim().to_string();
                TradeLine {
                    id: 0,
                    isin: opt(&t.isin).map(|s| s.to_uppercase().replace(' ', "")),
                    stock_item_guid: None,
                    stock_item: symbol.clone(),
                    symbol,
                    security_name: opt(&t.security_name),
                    action: if side == "buy" || side == "sell" { side.clone() } else { "corporateAction".into() },
                    corporate_action: (side != "buy" && side != "sell").then(|| t.side.clone()),
                    quantity: num_text(&t.quantity).and_then(|s| value::parse_qty(&s)).unwrap_or(0).abs(),
                    rate: num_text(&t.rate).and_then(|s| value::parse_rate(&s)).unwrap_or(0).abs(),
                    amount: paise(&t.amount).unwrap_or(0).abs(),
                    exchange: opt(&t.exchange),
                    order_no: opt(&t.order_no),
                    trade_ref: opt(&t.trade_no),
                    dedupe_key: String::new(),
                }
            })
            .collect();
        let group_charges = n
            .charges
            .iter()
            .filter_map(|c| {
                let amount = paise(&c.amount)?;
                if amount == 0 {
                    return None;
                }
                let kind = charges::charge_kind(&c.name).to_string();
                Some(TradeCharge {
                    id: 0,
                    deductible: super::charge_deductible_default(&kind),
                    split_method: super::charge_split_default(&kind).into(),
                    split_custom: None,
                    kind,
                    name: c.name.trim().to_string(),
                    amount,
                    ledger_guid: None,
                    ledger_name: None,
                })
            })
            .collect();
        out.groups.push(ParsedTradeGroup {
            investor: n.investor.trim().to_string(),
            demat: opt(&n.demat),
            trade_date,
            contract_no: opt(&n.contract_no),
            trades,
            charges: group_charges,
            net_obligation: paise(&n.net_amount),
            obligation: paise(&n.pay_in_pay_out_obligation),
        });
    }
    Ok(out)
}

fn rupees_value(paise: i64) -> Value {
    serde_json::from_str(&format!("{:.2}", paise as f64 / 100.0)).unwrap_or(Value::Null)
}

/// The deterministic parse in the answer schema (for `extracted.json`).
fn to_ai(p: &ParsedTradeFile) -> AiFile {
    AiFile {
        is_contract_note: true,
        not_contract_note_reason: None,
        broker: p.broker.clone(),
        contract_notes: p
            .groups
            .iter()
            .map(|g| AiNote {
                contract_no: g.contract_no.clone(),
                trade_date: g.trade_date.to_string(),
                investor: g.investor.clone(),
                demat: g.demat.clone(),
                pay_in_pay_out_obligation: g.obligation.map(rupees_value).unwrap_or(Value::Null),
                net_amount: g.net_obligation.map(rupees_value).unwrap_or(Value::Null),
                trades: g
                    .trades
                    .iter()
                    .map(|t| AiTrade {
                        symbol: t.symbol.clone(),
                        isin: t.isin.clone(),
                        security_name: t.security_name.clone(),
                        side: t.corporate_action.clone().unwrap_or_else(|| t.action.clone()),
                        quantity: Value::from(t.quantity),
                        rate: serde_json::from_str(&format!("{:.4}", t.rate as f64 / 10_000.0))
                            .unwrap_or(Value::Null),
                        amount: rupees_value(t.amount),
                        exchange: t.exchange.clone(),
                        order_no: t.order_no.clone(),
                        trade_no: t.trade_ref.clone(),
                    })
                    .collect(),
                charges: g
                    .charges
                    .iter()
                    .map(|c| AiCharge { name: c.name.clone(), amount: rupees_value(c.amount) })
                    .collect(),
            })
            .collect(),
        notes: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(result: &str) -> String {
        serde_json::json!({ "type": "result", "subtype": "success", "is_error": false, "result": result })
            .to_string()
    }

    const ANSWER: &str = r#"{
      "isContractNote": true,
      "broker": "Zerodha Broking Limited",
      "contractNotes": [{
        "contractNo": "CNT-24/25-166320619",
        "tradeDate": "2024-10-16",
        "investor": "TEST CLIENT",
        "demat": "GX6889",
        "payInPayOutObligation": -803.00,
        "netAmount": "-838.32",
        "trades": [
          {"symbol": "ASIANPAINT", "isin": "INE021A01026", "side": "sell", "quantity": 5, "rate": 3076.9, "amount": 15384.5, "exchange": "NSE"},
          {"symbol": "JSWINFRA", "isin": "INE880J01026", "side": "buy", "quantity": "50", "rate": "323.75", "amount": 16187.50, "exchange": "BSE"}
        ],
        "charges": [
          {"name": "Taxable value of Supply (Brokerage)", "amount": 0.01},
          {"name": "Exchange transaction charges", "amount": 1.08},
          {"name": "IGST", "amount": 0.20},
          {"name": "Securities transaction tax", "amount": 32},
          {"name": "SEBI turnover fees", "amount": 0.03},
          {"name": "Stamp duty", "amount": 2},
          {"name": "Clearing charges", "amount": 0}
        ]
      }],
      "notes": "fixed the STT sign"
    }"#;

    #[test]
    fn a_fenced_answer_maps_and_reconciles() {
        let out = interpret(&envelope(&format!("Here you go:\n```json\n{ANSWER}\n```"))).unwrap();
        let FixOutcome::Corrected(f, notes) = out else { panic!("expected a correction") };
        assert_eq!(notes.as_deref(), Some("fixed the STT sign"));
        assert_eq!(f.broker, "zerodha");
        let g = &f.groups[0];
        assert_eq!(g.trades[1].quantity, 50);
        assert_eq!(g.trades[1].rate, 3_237_500);
        assert_eq!(g.trades[0].amount, 1_538_450);
        assert_eq!(g.charges.len(), 6, "zero line dropped");
        assert_eq!(g.charges[3].kind, "stt");
        assert_eq!(g.net_obligation, Some(-83_832));
        assert_eq!(g.obligation, Some(-80_300));
        let issues = crate::trades::reconcile::check(&f);
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn not_a_contract_note_and_errors() {
        let out = interpret(&envelope(r#"{"isContractNote": false, "notContractNoteReason": "a holdings report"}"#))
            .unwrap();
        assert!(matches!(out, FixOutcome::NotContractNote(r) if r.contains("holdings")));

        let err = serde_json::json!({ "type": "result", "is_error": true, "result": "rate limited" }).to_string();
        assert!(interpret(&err).unwrap_err().to_string().contains("rate limited"));
        assert!(interpret("not json").is_err());
        assert!(interpret(&envelope("no json here")).is_err());
    }

    #[test]
    fn extraction_round_trips_through_the_schema() {
        let FixOutcome::Corrected(f, _) = interpret(&envelope(ANSWER)).unwrap() else { panic!() };
        let again = from_ai(serde_json::from_str(&serde_json::to_string(&to_ai(&f)).unwrap()).unwrap()).unwrap();
        assert_eq!(again.groups[0].trades[0].rate, f.groups[0].trades[0].rate);
        assert_eq!(again.groups[0].charges.len(), f.groups[0].charges.len());
        assert_eq!(again.groups[0].net_obligation, f.groups[0].net_obligation);
    }

    /// End-to-end against the real CLI, when TRADE_AI_SAMPLE names a contract
    /// note (skipped otherwise — it calls the model).
    #[test]
    #[ignore = "the Claude Code CLI + a sample note (TRADE_AI_SAMPLE)"]
    fn real_cli_when_available() {
        let Ok(path) = std::env::var("TRADE_AI_SAMPLE") else { return };
        let path = std::path::PathBuf::from(path);
        let bytes = std::fs::read(&path).unwrap();
        let ext = path.extension().unwrap().to_string_lossy().to_lowercase();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let out = rt
            .block_on(fix(
                DEFAULT_AI_COMMAND,
                FixRequest {
                    file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
                    ext,
                    bytes,
                    extras: vec![],
                    parsed: None,
                    issues: vec!["the automatic parser could not read this layout".into()],
                    tag: "test".into(),
                },
            ))
            .unwrap();
        println!("{out:?}");
    }
}
