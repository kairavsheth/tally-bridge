// One way to show dates and money everywhere (Indian conventions):
// dates as "1 Oct 2026" (never US month/day order), amounts in the Indian
// digit grouping with ₹.

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

function parts(iso: string | null | undefined): [number, number, number] | null {
  if (!iso) return null;
  const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(iso);
  if (!m) return null;
  return [Number(m[1]), Number(m[2]), Number(m[3])];
}

/** "2026-10-01" → "1 Oct 2026" ("—" when absent). */
export function formatDate(iso: string | null | undefined): string {
  const p = parts(iso);
  if (!p) return iso || "—";
  return `${p[2]} ${MONTHS[p[1] - 1]} ${p[0]}`;
}

/** "2026-10-01" → "01 Oct" — for dense lists where the year is implied. */
export function formatDateShort(iso: string | null | undefined): string {
  const p = parts(iso);
  if (!p) return iso || "—";
  return `${String(p[2]).padStart(2, "0")} ${MONTHS[p[1] - 1]}`;
}

/** Epoch ms → "7 Nov 2026". */
export function formatDay(ms: number | null | undefined): string {
  if (ms == null) return "—";
  const d = new Date(ms);
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${d.getFullYear()}`;
}

/** Epoch ms / ISO timestamp → "7 Nov 2026, 14:05". */
export function formatDateTime(v: number | string | null | undefined): string {
  if (v == null || v === "") return "—";
  const d = typeof v === "number" ? new Date(v) : new Date(v.includes("T") || v.includes("Z") ? v : v.replace(" ", "T") + "Z");
  if (isNaN(d.getTime())) return String(v);
  const hm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${d.getFullYear()}, ${hm}`;
}

/** Paise → "₹1,23,456.78" (unsigned). */
export function rupee(paise: number): string {
  return (
    "₹" +
    (Math.abs(paise) / 100).toLocaleString("en-IN", { minimumFractionDigits: 2, maximumFractionDigits: 2 })
  );
}

/** "today" as YYYY-MM-DD in local time. */
export function todayIso(): string {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

/** The last day of the previous month, YYYY-MM-DD. */
export function endOfLastMonthIso(): string {
  const d = new Date();
  const e = new Date(d.getFullYear(), d.getMonth(), 0);
  return `${e.getFullYear()}-${String(e.getMonth() + 1).padStart(2, "0")}-${String(e.getDate()).padStart(2, "0")}`;
}

/** Paise + direction → "+₹1,200.00" (received) / "−₹150.00" (paid). */
export function signedRupee(paise: number, deposit: boolean): string {
  return `${deposit ? "+" : "−"}${rupee(paise)}`;
}

/** "1 Oct 2026 → 31 Oct 2026", or one side when the other is missing. */
export function formatRange(from: string | null | undefined, to: string | null | undefined): string {
  if (from && to) return from === to ? formatDate(from) : `${formatDate(from)} → ${formatDate(to)}`;
  return formatDate(from ?? to);
}
