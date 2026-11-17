import { ParkedScreen } from "../../components/ParkedScreen";

const COLUMNS = ["Date", "Particulars", "Chq / Ref", "Withdrawal", "Deposit", "Balance"];

/**
 * Bank › Passbook entry — parked. For accounts with only a physical passbook:
 * rows typed in a statement-shaped grid and saved like an imported statement.
 * Design: docs/manual-passbook-entry.md.
 */
export function PassbookEntryView() {
  return (
    <ParkedScreen
      title="Passbook entry"
      summary="For accounts that only have a physical passbook: copy it row by row into a statement-style grid. It will reconcile the running balance like a statement import and save the rows as a statement, so Daybook and Push to Tally work unchanged. This screen is parked until the feature is built (see docs/manual-passbook-entry.md)."
    >
      <div class="grid-wrap parked-preview" aria-hidden="true">
        <table class="txn-table">
          <thead>
            <tr>
              {COLUMNS.map((c) => (
                <th key={c} class={c === "Withdrawal" || c === "Deposit" || c === "Balance" ? "num" : undefined}>
                  {c}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {[0, 1, 2].map((r) => (
              <tr key={r}>
                {COLUMNS.map((c) => (
                  <td key={c}>&nbsp;</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </ParkedScreen>
  );
}
