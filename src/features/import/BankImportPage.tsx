import { PageHeader } from "../../components/PageHeader";
import { Segmented } from "../../components/Segmented";
import { ExpenseImportView } from "../expense/ExpenseImportView";
import { ImportView } from "./ImportView";

export type ImportMode = "statement" | "expense";

const SUBTITLE: Record<ImportMode, string> = {
  statement: "Pick a bank export (csv / txt / xls / xlsx); the account is suggested from its number.",
  expense: "Match an expense-tracker report to imported statement entries and enrich them.",
};

/**
 * Bank › Import statement: the statement import, with the expense-report
 * import as its second mode (Alt+E) — kept until mobile sync replaces it.
 */
export function BankImportPage({
  mode,
  onMode,
  onSaved,
}: {
  mode: ImportMode;
  onMode: (m: ImportMode) => void;
  onSaved: (fileHash: string) => void;
}) {
  return (
    <div class="page">
      <PageHeader title={mode === "statement" ? "Import statement" : "Import expense report"} subtitle={SUBTITLE[mode]}>
        <Segmented
          label="What to import"
          value={mode}
          onChange={onMode}
          options={[
            { id: "statement", label: "Statement", title: "Alt+S" },
            { id: "expense", label: "Expense report", title: "Alt+E" },
          ]}
        />
      </PageHeader>
      {mode === "statement" ? <ImportView key="s" embedded onSaved={onSaved} /> : <ExpenseImportView key="e" embedded />}
    </div>
  );
}
