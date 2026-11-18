import { PageHeader } from "../../components/PageHeader";
import { ImportView } from "./ImportView";

/**
 * Bank › Import statement. (The expense-report import was removed: expenses
 * now come from the paired Kharcha phones — Settings › Mobile devices.)
 */
export function BankImportPage({ onSaved }: { onSaved: (fileHash: string) => void }) {
  return (
    <div class="page">
      <PageHeader
        title="Import statement"
        subtitle="Pick a bank export (csv / txt / xls / xlsx); the account is suggested from its number."
      />
      <ImportView embedded onSaved={onSaved} />
    </div>
  );
}
