# 04 — Book-keeping & ITR Correctness Gaps

## Status at v1.0.0 (2026-11-22)

Re-checked against `main` @ `9ef6cb9` (tag v1.0.0). Open items map to [DECISIONS.md](DECISIONS.md) (`D-…`) or [TASKS.md](TASKS.md) (`T-…`). The original 2026-09-30 text below is kept for history; its line numbers are stale.

| Gap | v1.0.0 | Next |
| --- | --- | --- |
| §1 Grandfathering 112A | Open | D-GRANDFATHER |
| §1 23-Jul-2024 regime | **Partial**: holding-period rules honour it (`trades/holding_period.rs:68-96`); one STCG + one LTCG ledger | D-REGIME |
| §1 Holding-period test | **Fixed**: calendar months + per-class table, overridable per stock item | — |
| §1 Intraday | Open | D-INTRADAY |
| §1 F&O | Open (skipped by design) | D-FNO |
| §1 Buybacks | **Fixed** for post-1-Oct-2024 treatment (`build_buyback`); earlier dates not distinguished | D-BUYBACK-OLD |
| §1 Mergers | **Fixed** (`build_merger`, cost + dates carried) | — |
| §1 Dividends | Open (no income recognition) | D-INCOME |
| §1 Loss set-off / CG summary | Open | D-CG-REPORT |
| §1 CA cost-basis tests | **Partial** (quantities tested, not post-CA CG class) | T-9 |
| §2 Costing method pre-flight | Open; app creates items as Avg. Cost | D-COSTING |
| §2 Batch-wise pre-flight | **Partial** (app-created items are batch-wise; others unchecked) | T-10 |
| §3 BANKALLOCATIONS | Open | D-BRS |
| §3 Blank narration | **Fixed** | — |
| §3 Split vouchers | Open | D-SPLIT |
| §3 Bill-wise | Open | D-BILLWISE |
| §3 Cost centres | Open | D-COSTCENTRE |
| §4 Income recognition | Open (learner can learn it; no ITR tagging) | D-INCOME, D-STARTER |
| §4 AIS / 26AS | Open | D-AIS |
| §5 GST / TDS | Open, scope never decided | D-GST |
| §6 Locked-through date | Open | D-LOCK |
| §6 Books-beginning date check | Open | T-11 |

---

The end goal is accurate books **and** a correct ITR. This file lists where
the current vouchers diverge from what an Indian return (ITR-2/ITR-3,
Schedules CG, 112A, OS, BP) needs, and where Tally-side hygiene is missing.

> Tax rules below are summarised for engineering scoping. They aren't tax
> advice. Have a CA confirm the exact treatment and the thresholds for each
> assessment year before implementing.

## 1. Capital gains (trade module)

Current behaviour (`vouchers/trade.rs:1112-1204`): per FIFO batch,
gain = sale − cost − deductible charges. It's LTCG if
`(trade_date − acquired).num_days() > 365`, otherwise STCG. Gains are
credited to one STCG ledger and one LTCG ledger per group.

| Gap | Why it matters for ITR | Suggested handling |
| --- | --- | --- |
| **Grandfathering (Sec 112A, pre-1-Feb-2018 acquisitions)** | For listed equity bought before 1-Feb-2018, cost = max(actual cost, min(FMV on 31-Jan-2018, sale value)). Without this, LTCG is overstated. Schedule 112A asks for FMV per scrip. | Add a per-ISIN FMV table (import the exchange's 31-Jan-2018 price file once) and compute the grandfathered cost per batch. Store both the actual and the grandfathered cost in the CG voucher narration or a UDF. |
| **Regime split at 23-Jul-2024** | STCG (111A) and LTCG (112A) rates and the exemption changed for transfers on or after 23-Jul-2024. The return form wants the two periods separately. | Book to period-specific ledgers (e.g. `STCG 111A – upto 22.07.24` / `– from 23.07.24`), chosen by trade date. Make the cut-over date a setting rather than code. |
| **Holding-period test** | "More than 12 months" isn't `> 365 days` around leap years. Non-equity instruments (debt/gold/international ETFs, units covered by Sec 50AA) follow different periods or are always short-term. | Compute months with calendar arithmetic (`acq + 12 months < sale`). Classify the instrument by ISIN/type master and apply a per-class rule table. |
| **Intraday (speculative) trades** | Same-day buy+sell squares-off in equity are speculative business income (Sec 43(5)), not STCG. They need ITR-3 and separate loss set-off rules. | Detect square-off pairs within a contract note (same scrip, same day, buy qty = sell qty, or the broker's intraday marker). Route to a *Speculative P&L* ledger and keep them out of the FIFO pool. |
| **F&O** | Non-speculative business income. It needs turnover calculation for the audit threshold. Notes with only F&O are skipped today (`trades/zerodha_xml.rs:238`). | Out of scope now; document it. Later, add a P&L-only journal per settlement. |
| **Buybacks (from 1-Oct-2024)** | The consideration is taxed as a deemed dividend. The cost of the shares becomes a capital loss. | Add a "Buyback" corporate-action renderer: dividend income + a capital-loss journal. |
| **Mergers / amalgamations** | Currently blocked. Cost and holding period carry over. | Reuse the demerger reallocation with a 100 % cost ratio into the new item. |
| **Dividends** | Skipped at import (`skipped_dividends`). They're taxable (Schedule OS) and TDS'd under 194. | Import them as income suggestions matched to the bank credit (see §4), not as trade groups. |
| **Loss set-off / carry-forward** | STCL/LTCL tracking across years is needed for Schedule CFL. | Report only: produce a year-wise CG summary (see `06` → "ITR pack"). |
| **Corporate-action cost basis** | Demerger apportionment and rights cost are handled. **Bonus** is nil-cost with a holding period from allotment (correct). **Split** keeps the original acquisition date via the batch-name prefix (correct). | Keep these. Add tests that assert the *CG classification* of post-CA sells, not just the quantities. |

## 2. Stock valuation in Tally

- The FIFO plan uses Tally's batch `OPENINGVALUE` as cost (demerger) and
  pushed buy values. If the Tally stock item uses a costing method other than
  FIFO/batch-wise (e.g. Avg. Cost), Tally's own stock valuation won't match
  the CG vouchers. **Pre-flight check:** fetch the `COSTINGMETHOD` of each
  stock item and warn when it isn't FIFO.
- Batch-wise details must be enabled on the stock items. A missing batch
  setting would make Tally drop `BATCHALLOCATIONS`. Pre-flight this as well.

## 3. Bank vouchers in Tally

| Gap | Impact | Fix |
| --- | --- | --- |
| **No `BANKALLOCATIONS.LIST`** (instrument no., date, transaction type, bank date) | Tally's BRS can't auto-reconcile. The accountant reconciles every entry by hand, even though the app already knows the bank date is the statement date. | Emit bank allocations on the bank ledger line with `BANKERSDATE` = statement date and `INSTRUMENTNUMBER` = the UTR/cheque ref. **The books are then reconciled on push.** |
| **Blank narration** | See `03` #2. | Fallback template. |
| **Only two-line vouchers** | Split transactions can't be represented: salary with deductions, EMI (principal + interest), a card bill across several heads, or a payment + GST + TDS. | Allow an entry to carry N counterpart lines that sum to the amount (the "split" editor). Voucher rendering already supports many lines on the trade side. |
| **No bill-wise details** | Party ledgers with "Maintain balances bill-by-bill" get *On Account* entries, so outstanding reports become meaningless. | For party (Sundry Debtors/Creditors) counterparts, emit `BILLALLOCATIONS` (default *On Account*, optional *Agst Ref*). |
| **No cost centres** | Some users track per-property or per-person costs. | Optional cost-centre column; low priority. |

## 4. Income side for ITR (Schedule OS / HP / BP)

Bank statements already contain most income evidence. Recognise it
explicitly:

| Income | Signal in statement | Ledger / treatment |
| --- | --- | --- |
| Savings interest | "INT PD", "INTEREST CREDIT", quarterly | Savings Interest (80TTA/80TTB) |
| FD interest / TDS | "FD INT", "TDS", paired entries | Gross interest + TDS receivable. Tie out to 26AS. |
| Dividends | "DIV", "ACH CR" + company name | Dividend income (TDS 194) |
| Rent received | Recurring monthly credit, same payer | House Property income |
| Refund of income tax | "CMP REF", "ITD", "REFUND" | IT Refund + interest u/s 244A (taxable) |
| Salary | "SAL", same employer monthly | Salary (verify against Form 16) |

**AIS/TIS/26AS reconciliation:** import the AIS JSON/PDF, match it against
booked income by payer, amount and date, and flag income that's in the AIS but
not in the books (and the reverse). This is the single most valuable ITR
check the app can offer. The matching engine already exists (the expense
matcher's account+date+amount logic generalises).

## 5. GST / TDS (for entities that are registered or deduct)

- There's no support for input GST on expenses or TDS on payments. For
  individual/HUF books (the apparent primary use) this is usually fine.
  For a proprietorship on ITR-3 with GST, a Payment voucher to an expense
  head should split base + CGST/SGST/IGST.
- **Recommendation:** Make it explicit in scope. Add per-ledger "GST rate"
  metadata so a classified expense can auto-split, but only once split
  vouchers (§3) exist.

## 6. Period integrity

- Add a **locked-through date** per company (e.g. after ITR filing or audit).
  Refuse imports, edits and pushes dated on or before it, and show a banner.
- Check each voucher date against the Tally company's *books beginning* date
  and the current FY at push time.
