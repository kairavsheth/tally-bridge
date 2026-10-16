// The inline expanded view of a Day Book row. Read-only: it shows the preserved
// original statement / expense data and — for a transfer / cross-posting — the
// **nested counter-entry** (its Debit & Credit ledgers + metadata), i.e. the
// saved metadata from both entries. Editing happens inline in the row and via
// the ⋮ menu; this view does not edit.
import { useEffect, useState } from "preact/hooks";
import { entryDetail } from "../../lib/ipc";
import type { EntryDetail, LedgerEntryRow } from "../../lib/types";
import { companyName } from "../../lib/companies";

function fmtPaise(p: number | null | undefined): string {
  if (p == null) return "—";
  return (p / 100).toLocaleString("en-IN", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

/** A header -> value definition grid. */
function ColumnGrid({ title, cols }: { title: string; cols: { key: string; value: string }[] }) {
  if (!cols.length) return null;
  return (
    <div class="detail-block">
      <h4 class="detail-h">{title}</h4>
      <dl class="detail-cols">
        {cols.map((c, i) => (
          <div class="detail-col" key={i}>
            <dt>{c.key}</dt>
            <dd>{c.value || "—"}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** Read-only original statement/expense data + entry details for one entry. */
function EntryFacts({ entry, detail }: { entry: LedgerEntryRow; detail: EntryDetail | null }) {
  return (
    <>
      {detail?.statementNarration && (
        <div class="detail-block">
          <h4 class="detail-h">Original statement narration</h4>
          <p class="detail-original">{detail.statementNarration}</p>
        </div>
      )}
      <ColumnGrid title="Statement row" cols={detail?.statementColumns ?? []} />
      <ColumnGrid title="Expense row" cols={detail?.expenseColumns ?? []} />
      <div class="detail-block">
        <h4 class="detail-h">Details</h4>
        <dl class="detail-cols">
          <div class="detail-col">
            <dt>Running balance</dt>
            <dd>{fmtPaise(detail?.runningBalance)}</dd>
          </div>
          {detail?.reference && (
            <div class="detail-col">
              <dt>Reference</dt>
              <dd>{detail.reference}</dd>
            </div>
          )}
          {detail?.txnRef && (
            <div class="detail-col">
              <dt>Txn ref</dt>
              <dd>{detail.txnRef}</dd>
            </div>
          )}
          <div class="detail-col">
            <dt>Occurrence</dt>
            <dd>#{detail?.occurrenceIndex ?? 0}</dd>
          </div>
          {entry.tallyVoucherId && (
            <div class="detail-col">
              <dt>Tally voucher</dt>
              <dd>#{entry.tallyVoucherId}</dd>
            </div>
          )}
          {detail?.overrideComment && (
            <div class="detail-col">
              <dt>Override</dt>
              <dd>{detail.overrideComment}</dd>
            </div>
          )}
          {detail?.statementOverridden && (
            <div class="detail-col">
              <dt>Balance override (import)</dt>
              <dd>{detail.statementOverrideComment ?? "imported despite a balance mismatch"}</dd>
            </div>
          )}
          {detail?.deletedComment && (
            <div class="detail-col">
              <dt>Deleted</dt>
              <dd>{detail.deletedComment}</dd>
            </div>
          )}
        </dl>
      </div>
    </>
  );
}

export function RowDetail({
  entry,
  partner,
  onError,
}: {
  entry: LedgerEntryRow;
  /** The linked counter-entry (already loaded), shown above as the linked row;
   *  here we add its saved metadata. */
  partner: LedgerEntryRow | null;
  onError: (e: string) => void;
}) {
  const [detail, setDetail] = useState<EntryDetail | null>(null);
  const [partnerDetail, setPartnerDetail] = useState<EntryDetail | null>(null);
  const partnerId = partner?.id ?? null;

  useEffect(() => {
    let live = true;
    setPartnerDetail(null);
    entryDetail(entry.id)
      .then((d) => live && setDetail(d))
      .catch((e) => onError(String(e)));
    if (partnerId != null) {
      entryDetail(partnerId)
        .then((d) => live && setPartnerDetail(d))
        .catch((e) => onError(String(e)));
    }
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entry.id, partnerId]);

  const crossRole =
    entry.entryType === "crossPosting"
      ? entry.isMirror
        ? { cls: "role-target", label: "Booked here (target)" }
        : { cls: "role-source", label: "Occurred here (source)" }
      : null;

  return (
    <div class="row-detail">
      <div class="row-detail-main">
        {crossRole && <span class={`role-tag ${crossRole.cls}`}>{crossRole.label}</span>}
        <EntryFacts entry={entry} detail={detail} />
      </div>

      {partner && (
        <div class="row-detail-linked">
          <h4 class="detail-h linked-h">
            {entry.entryType === "contra" ? "Merged transaction" : "Linked transaction"} ·{" "}
            {companyName(partner.company)}
          </h4>
          <EntryFacts entry={partner} detail={partnerDetail} />
        </div>
      )}
    </div>
  );
}
