// Group roles (Settings → Tally groups): which Tally groups are banks,
// overdrafts, brokers, Shares, ETFs … Each ledger / stock item carries the
// roles it plays; pickers narrow their options to the roles a field needs.
// Mirrors `group_roles::filter_by_roles` on the backend.

/** Role keys (mirror `group_roles::ROLES`). */
export const ROLE = {
  bank: "bank",
  bankOd: "bankOd",
  cash: "cash",
  familyLoan: "familyLoan",
  addonCard: "addonCard",
  broker: "broker",
  investment: "investment",
  capital: "capital",
  capitalGains: "capitalGains",
  dividend: "dividend",
  tradeExpense: "tradeExpense",
  shares: "shares",
  etf: "etf",
} as const;

/** Items playing any of `roles` that is active (configured or guessed). No
 *  active role — or no item matching (the configured groups don't exist in
 *  this company) — offers everything, so an unset role never hides options. */
export function filterByRoles<T extends { roles?: string[] }>(
  items: T[],
  roles: readonly string[],
  activeRoles: readonly string[]
): T[] {
  const active = roles.filter((r) => activeRoles.includes(r));
  if (active.length === 0) return items;
  const hit = items.filter((i) => (i.roles ?? []).some((r) => active.includes(r)));
  return hit.length > 0 ? hit : items;
}
