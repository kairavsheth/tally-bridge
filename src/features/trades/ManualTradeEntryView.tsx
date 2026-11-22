import { useState } from "preact/hooks";
import { PageHeader } from "../../components/PageHeader";
import { Segmented } from "../../components/Segmented";
import { IpoTab } from "../corporateActions/IpoTab";
import { OffMarketTab } from "../corporateActions/OffMarketTab";

type Kind = "ipo" | "offMarket";

let lastKind: Kind = "ipo";

const SUBTITLE: Record<Kind, string> = {
  ipo: "IPO / FPO / OFS allotments, entered by hand (the market-data feed has none).",
  offMarket: "Shares that moved without a contract note: off-market trades, gifts given and received.",
};

/**
 * Trades › Manual entry: trade groups entered by hand — IPO allotments and
 * off-market trades & gifts (they used to be tabs of Corporate actions). The
 * Trades counterpart of Bank › Passbook entry.
 */
export function ManualTradeEntryView({ onOpenPush }: { onOpenClassify?: () => void; onOpenPush?: () => void }) {
  const [kind, setKindState] = useState<Kind>(lastKind);
  const [note, setNote] = useState<string | null>(null);
  const setKind = (k: Kind) => {
    lastKind = k;
    setNote(null);
    setKindState(k);
  };
  const onBooked = (msg: string) => setNote(msg);
  return (
    <section class="import-screen ca-screen">
      <PageHeader title="Manual entry" subtitle={SUBTITLE[kind]}>
        <Segmented
          label="Entry kind"
          value={kind}
          onChange={setKind}
          options={[
            { id: "ipo", label: "IPO / FPO / OFS" },
            { id: "offMarket", label: "Off-market & gifts" },
          ]}
        />
      </PageHeader>
      {note && (
        <p class="ca-note">
          {note}{" "}
          {onOpenPush && (
            <button type="button" class="link-btn" onClick={onOpenPush}>
              Open Push to Tally →
            </button>
          )}
        </p>
      )}
      {kind === "ipo" ? <IpoTab key="ipo" onBooked={onBooked} /> : <OffMarketTab key="om" onBooked={onBooked} />}
    </section>
  );
}
