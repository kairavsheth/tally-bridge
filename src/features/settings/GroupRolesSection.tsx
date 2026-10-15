import { useEffect, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { getGroupRoles, setGroupRoles } from "../../lib/ipc";
import type { GroupRoleRow, GroupRolesView, TallyGroupInfo } from "../../lib/types";

/**
 * Settings → Tally groups: which Tally groups are banks, overdrafts, brokers,
 * Shares, ETFs … (backend `group_roles`). A group also covers its subgroups.
 * Pickers across the app narrow their options to the roles a field needs; a
 * role left unset keeps its built-in guess (banking roles) or filters nothing.
 * Every change saves immediately and re-derives the cached masters' roles.
 */
export function GroupRolesSection() {
  const [view, setView] = useState<GroupRolesView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = async (refresh: boolean) => {
    setBusy(true);
    setError(null);
    try {
      setView(await getGroupRoles(refresh));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  useEffect(() => {
    load(false);
  }, []);

  const save = async (role: GroupRoleRow, groups: string[]) => {
    if (!view) return;
    const map: Record<string, string[]> = {};
    for (const r of view.roles) map[r.key] = r.key === role.key ? groups : r.groups;
    setBusy(true);
    setError(null);
    try {
      const next = await setGroupRoles(map);
      setView({ ...next, warnings: view.warnings });
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const rows = (kind: "ledger" | "stock") => (view?.roles ?? []).filter((r) => r.kind === kind);

  return (
    <>
      <h3>Tally groups</h3>
      <p class="placeholder small">
        Tell the app which Tally groups hold which kind of account or stock — a group includes all of its
        subgroups. Dropdowns then offer only the relevant ledgers / stock items (e.g. only broker ledgers for
        a contract note's party, only Shares items for an equity trade). A role left unset keeps the old name
        guess where it had one, otherwise offers everything. Group names apply to every company.
      </p>
      <div class="btn-row">
        <button type="button" disabled={busy} onClick={() => load(true)} title="Re-read every company's groups from Tally">
          {busy ? "Working…" : "↻ Refresh groups from Tally"}
        </button>
      </div>
      {error && <p class="error">{error}</p>}
      {view?.warnings.map((w) => (
        <p class="warning" key={w}>
          {w}
        </p>
      ))}
      {view && (
        <>
          <h4>Ledgers (account groups)</h4>
          {rows("ledger").map((r) => (
            <RoleRow key={r.key} role={r} groups={view.ledgerGroups} busy={busy} onSave={(g) => save(r, g)} />
          ))}
          <h4>Stock items (stock groups)</h4>
          {rows("stock").map((r) => (
            <RoleRow key={r.key} role={r} groups={view.stockGroups} busy={busy} onSave={(g) => save(r, g)} />
          ))}
        </>
      )}
    </>
  );
}

function groupHint(g: TallyGroupInfo): string {
  const under = g.parent ? `under ${g.parent}` : "top level";
  const n = g.companies.length;
  return `${under} · ${n} compan${n === 1 ? "y" : "ies"}`;
}

function RoleRow({
  role,
  groups,
  busy,
  onSave,
}: {
  role: GroupRoleRow;
  groups: TallyGroupInfo[];
  busy: boolean;
  onSave: (groups: string[]) => void;
}) {
  const chosen = new Set(role.groups.map((g) => g.toLowerCase()));
  const options: ComboOption[] = groups
    .filter((g) => !chosen.has(g.name.toLowerCase()))
    .map((g) => ({ value: g.name, label: g.name, hint: groupHint(g) }));
  const known = new Set(groups.map((g) => g.name.toLowerCase()));

  return (
    <div class="group-role">
      <div class="group-role-head">
        <strong>{role.label}</strong>
        <span class="hints"> — {role.hint}</span>
      </div>
      <div class="group-role-body">
        {role.groups.length > 0 ? (
          <span class="chips">
            {role.groups.map((g) => (
              <button
                key={g}
                type="button"
                class="chip"
                disabled={busy}
                title={known.has(g.toLowerCase()) ? "Remove" : "Not found in any cached company — remove"}
                onClick={() => onSave(role.groups.filter((x) => x !== g))}
              >
                {g}
                {!known.has(g.toLowerCase()) && " (not found)"} ✕
              </button>
            ))}
          </span>
        ) : role.hasFallback ? (
          <span class="hints">
            Not set — guessing by name:{" "}
            {role.guessed.length ? role.guessed.join(", ") : "no group matches the guess"}
            {role.guessed.length > 0 && (
              <>
                {" "}
                <button type="button" class="link-btn" disabled={busy} onClick={() => onSave(role.guessed)}>
                  Use these
                </button>
              </>
            )}
          </span>
        ) : (
          <span class="hints">Not set — dropdowns offer every {role.kind === "stock" ? "stock item" : "ledger"}.</span>
        )}
        <div class="group-role-add">
          <Combobox
            options={options}
            value=""
            disabled={busy}
            placeholder="Add a group…"
            emptyText="No groups cached — refresh from Tally"
            onChange={(v) => v && onSave([...role.groups, v])}
          />
        </div>
      </div>
    </div>
  );
}
