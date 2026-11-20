-- Tally Bridge schema (flattened baseline).
--
-- IDENTITY RULE: every reference to a Tally entity is stored by its **GUID**.
-- `company` columns hold the Tally **company GUID** (never its name); ledgers,
-- stock items and godowns are referenced by `*_guid`. A `*_name` / plain-name
-- column next to a GUID is a **display label only** — refreshed from the
-- masters cache whenever it is re-fetched (`db::cache::refresh_display_names`)
-- and never used as a key or written to Tally. Before anything is written to
-- Tally, current names are re-fetched live from Tally by GUID (see
-- `tally::resolve`), so renaming a company / ledger / stock item / godown in
-- Tally never breaks a link.
--
-- Money is integer paise unless noted. Forward-only: never edit a shipped
-- migration — append a new one.

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- --- Tally masters cache -----------------------------------------------------

-- Companies by GUID — only those the user chose to bring into Tally Bridge
-- (setup / Settings → Companies), never every company open in Tally. A company
-- removed from Bridge keeps its row with in_bridge = 0, so data booked under it
-- still has a name to show; it is hidden from every picker and never fetched.
CREATE TABLE tally_companies (
    guid TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    in_bridge INTEGER NOT NULL DEFAULT 1,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE tally_ledgers (
    guid TEXT PRIMARY KEY,
    company TEXT NOT NULL,               -- company GUID
    name TEXT NOT NULL,                  -- current name (display + picker)
    parent TEXT,                         -- account group name
    is_bank INTEGER NOT NULL DEFAULT 0,  -- derived from group roles (bank ∪ bankOd)
    is_od INTEGER NOT NULL DEFAULT 0,
    is_cash INTEGER NOT NULL DEFAULT 0,
    link_group TEXT,                     -- familyLoan | addonCard (derived)
    roles TEXT NOT NULL DEFAULT '',      -- comma-separated role keys (derived)
    bank_account_no TEXT,                -- from <BANKDETAILS>, may be masked
    opening_balance INTEGER,             -- paise, Tally's sign (negative = debit)
    closing_balance INTEGER,
    -- Intercompany link UDFs as read from Tally: the linked company's and
    -- ledger's GUIDs (written by the app; rename-proof).
    linked_company_guid TEXT,
    linked_ledger_guid TEXT,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_tally_ledgers_company ON tally_ledgers(company);

-- Account ('ledger') / stock ('stock') group trees per company. Group roles
-- are configured by group *name* (shared across companies by design).
CREATE TABLE tally_groups (
    company TEXT NOT NULL,               -- company GUID
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    parent TEXT,
    fetched_at TEXT,
    PRIMARY KEY (company, kind, name)
);

CREATE TABLE tally_stock_items (
    guid TEXT PRIMARY KEY,
    company TEXT NOT NULL,               -- company GUID
    name TEXT NOT NULL,
    parent TEXT,                         -- stock group name
    roles TEXT NOT NULL DEFAULT '',      -- derived from group roles
    fetched_at TEXT
);
CREATE INDEX idx_tally_stock_items_company ON tally_stock_items(company);

CREATE TABLE tally_godowns (
    guid TEXT PRIMARY KEY,
    company TEXT NOT NULL,               -- company GUID
    name TEXT NOT NULL,
    fetched_at TEXT
);
CREATE INDEX idx_tally_godowns_company ON tally_godowns(company);

-- --- Bank statements & the Day Book -----------------------------------------

CREATE TABLE statements (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    file_hash TEXT NOT NULL UNIQUE,      -- SHA-256; refuses exact duplicate files
    company TEXT NOT NULL,               -- company GUID
    bank_ledger_guid TEXT NOT NULL,
    entity TEXT,                         -- account/card no from the file
    entity_verified INTEGER NOT NULL DEFAULT 0,
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    from_date TEXT,
    to_date TEXT,
    opening_balance INTEGER,
    closing_balance INTEGER,
    total_debits INTEGER,
    total_credits INTEGER,
    debit_count INTEGER,
    credit_count INTEGER,
    overridden INTEGER NOT NULL DEFAULT 0, -- imported despite a severe balance mismatch
    override_comment TEXT,
    raw_headers TEXT,                    -- JSON array of the parsed column headers
    -- Voided (the undo for a wrong-account / wrong-file import): the row is
    -- kept for audit, its entries soft-deleted, its file hash released
    -- (renamed {hash}~voided~{id}) and it drops out of coverage.
    voided INTEGER NOT NULL DEFAULT 0,
    voided_comment TEXT,
    voided_at TEXT
);

CREATE TABLE ledger_entries (
    id INTEGER PRIMARY KEY,
    statement_id INTEGER NOT NULL REFERENCES statements(id) ON DELETE CASCADE,
    entry_date TEXT NOT NULL,

    -- Double entry by GUID (names are display labels). A statement Cr puts the
    -- bank ledger on the debit side, a Dr on the credit side; the open side
    -- stays NULL until classified.
    debit_ledger_guid TEXT,
    credit_ledger_guid TEXT,
    debit_ledger_name TEXT,
    credit_ledger_name TEXT,
    debit_locked INTEGER NOT NULL DEFAULT 0,
    credit_locked INTEGER NOT NULL DEFAULT 0,

    amount INTEGER NOT NULL CHECK (amount >= 0), -- side carries direction
    narration TEXT NOT NULL,
    running_balance INTEGER,
    status TEXT NOT NULL DEFAULT 'incomplete',   -- incomplete | valid

    txn_ref TEXT,
    occurrence_index INTEGER NOT NULL DEFAULT 0,
    dedupe_key TEXT NOT NULL,

    deleted INTEGER NOT NULL DEFAULT 0,
    deleted_comment TEXT,
    deleted_at TEXT,
    overridden INTEGER NOT NULL DEFAULT 0,
    override_comment TEXT,

    contra_status TEXT NOT NULL DEFAULT 'none',  -- none | potential | merged | superseded | cash
    contra_partner_id INTEGER REFERENCES ledger_entries(id),
    fund_transfer_status TEXT NOT NULL DEFAULT 'none', -- none | potential | linked
    fund_transfer_partner_id INTEGER REFERENCES ledger_entries(id),
    cross_post_status TEXT NOT NULL DEFAULT 'none',    -- none | posted
    cross_post_partner_id INTEGER REFERENCES ledger_entries(id),
    is_mirror INTEGER NOT NULL DEFAULT 0,
    mirror_source_id INTEGER REFERENCES ledger_entries(id),

    tally_voucher_id TEXT,                       -- set once pushed
    metadata TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_entries_statement ON ledger_entries(statement_id);
CREATE INDEX idx_entries_status ON ledger_entries(status);
CREATE INDEX idx_entries_contra ON ledger_entries(contra_status);
CREATE INDEX idx_entries_cross_post ON ledger_entries(cross_post_status);
CREATE INDEX idx_entries_dedupe ON ledger_entries(dedupe_key);
CREATE UNIQUE INDEX idx_entries_dedupe_active ON ledger_entries(dedupe_key) WHERE deleted = 0;
CREATE INDEX idx_entries_debit_guid ON ledger_entries(debit_ledger_guid);
CREATE INDEX idx_entries_credit_guid ON ledger_entries(credit_ledger_guid);

CREATE TABLE transfer_signatures (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    company TEXT NOT NULL,              -- originating entry's company GUID
    own_guid TEXT NOT NULL,             -- originating entry's bank ledger
    counterpart_guid TEXT NOT NULL,     -- the account named in the narration
    counterpart_company TEXT NOT NULL,  -- that account's company GUID
    entry_date TEXT NOT NULL,
    amount INTEGER NOT NULL,            -- abs paise
    direction TEXT NOT NULL,            -- cr | dr
    kind TEXT NOT NULL,                 -- contra | fundTransfer
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_transfer_sig_lookup
    ON transfer_signatures(counterpart_guid, entry_date, amount, direction);
CREATE INDEX idx_transfer_sig_entry ON transfer_signatures(entry_id);

CREATE TABLE intercompany_links (
    id INTEGER PRIMARY KEY,
    company_a TEXT NOT NULL,            -- company GUID
    ledger_a_guid TEXT NOT NULL,
    ledger_a_name TEXT NOT NULL,        -- display label
    group_kind_a TEXT NOT NULL,         -- familyLoan | addonCard
    company_b TEXT NOT NULL,
    ledger_b_guid TEXT NOT NULL,
    ledger_b_name TEXT NOT NULL,
    group_kind_b TEXT NOT NULL,
    synced_to_tally INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (ledger_a_guid),
    UNIQUE (ledger_b_guid)
);
CREATE INDEX idx_intercompany_links_company_a ON intercompany_links(company_a);
CREATE INDEX idx_intercompany_links_company_b ON intercompany_links(company_b);

CREATE TABLE expense_imports (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    file_hash TEXT NOT NULL UNIQUE,
    company TEXT NOT NULL,              -- company GUID
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    matched_count INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE voucher_log (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    request_xml TEXT NOT NULL,
    response_xml TEXT,
    ok INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- --- Trades ------------------------------------------------------------------

CREATE TABLE trade_imports (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    file_hash TEXT NOT NULL UNIQUE,     -- SHA-256 (renamed {hash}~superseded~{id} when reused)
    broker TEXT NOT NULL DEFAULT '',    -- normalized slug
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    group_count INTEGER NOT NULL DEFAULT 0,
    override_comment TEXT,              -- reason an overwrite of earlier groups was allowed
    ai_corrected INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE trade_import_sources (
    import_id INTEGER PRIMARY KEY REFERENCES trade_imports(id),
    file_ext TEXT NOT NULL,
    content BLOB NOT NULL
);

CREATE TABLE trade_groups (
    id INTEGER PRIMARY KEY,
    import_id INTEGER NOT NULL REFERENCES trade_imports(id),
    broker TEXT NOT NULL,
    investor TEXT NOT NULL,             -- client name as printed
    demat TEXT,
    trade_date TEXT NOT NULL,
    contract_no TEXT,
    source_kind TEXT NOT NULL,          -- contractNote | report | corporateAction
    company TEXT,                       -- company GUID
    broker_ledger_guid TEXT,
    broker_ledger_name TEXT,
    shares_ledger_guid TEXT,
    shares_ledger_name TEXT,
    etf_ledger_guid TEXT,
    etf_ledger_name TEXT,
    capital_ledger_guid TEXT,           -- bonus: investor's capital; sell: capitalise-deductible ledger
    capital_ledger_name TEXT,
    suspense_ledger_guid TEXT,          -- rights issue: paid-from ledger
    suspense_ledger_name TEXT,
    stcg_ledger_guid TEXT,
    stcg_ledger_name TEXT,
    ltcg_ledger_guid TEXT,
    ltcg_ledger_name TEXT,
    dividend_ledger_guid TEXT,          -- buyback: dividend income
    dividend_ledger_name TEXT,
    godown_guid TEXT,
    godown TEXT,                        -- display label
    parent_stock_item_guid TEXT,        -- demerger / merger: the old stock
    parent_stock_item TEXT,             -- display label
    demerger_cost_bps INTEGER,
    split_ratio_from INTEGER,
    split_ratio_to INTEGER,
    right_issue_rate INTEGER,           -- 1e-4 rupees
    net_obligation INTEGER,
    narration TEXT,
    tally_voucher_id TEXT,
    push_override_comment TEXT,         -- why it was pushed past a holdings-report mismatch
    deleted INTEGER NOT NULL DEFAULT 0,
    deleted_comment TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_trade_groups_import ON trade_groups(import_id);
CREATE INDEX idx_trade_groups_date ON trade_groups(trade_date);
CREATE INDEX idx_trade_groups_contract ON trade_groups(broker, contract_no);

CREATE TABLE trade_lines (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    isin TEXT,
    symbol TEXT NOT NULL,
    security_name TEXT,
    action TEXT NOT NULL,               -- buy | sell | corporateAction
    corporate_action TEXT,
    quantity INTEGER NOT NULL CHECK (quantity >= 0),
    rate INTEGER NOT NULL,              -- 1e-4 rupees
    amount INTEGER NOT NULL CHECK (amount >= 0),
    exchange TEXT,
    order_no TEXT,
    trade_ref TEXT,
    stock_item_guid TEXT,
    stock_item TEXT NOT NULL DEFAULT '', -- display label
    dedupe_key TEXT NOT NULL
);
CREATE INDEX idx_trade_lines_group ON trade_lines(group_id);
CREATE INDEX idx_trade_lines_dedupe ON trade_lines(dedupe_key);

CREATE TABLE trade_charges (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    kind TEXT NOT NULL,
    name TEXT NOT NULL,                 -- label as printed
    amount INTEGER NOT NULL,            -- positive = cost, negative = credit
    ledger_guid TEXT,
    ledger_name TEXT,                   -- display label
    deductible INTEGER NOT NULL DEFAULT 1,
    deductible_by_user INTEGER NOT NULL DEFAULT 0,
    split_method TEXT NOT NULL DEFAULT 'proportional', -- evenly | proportional | custom
    split_custom TEXT                   -- JSON {lineId: paise}
);
CREATE INDEX idx_trade_charges_group ON trade_charges(group_id);

CREATE TABLE trade_voucher_log (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    request_xml TEXT NOT NULL,
    response_xml TEXT,
    ok INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_trade_voucher_log_group ON trade_voucher_log(group_id);

CREATE TABLE trade_edit_log (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    comment TEXT NOT NULL,
    before_json TEXT NOT NULL,
    after_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_trade_edit_log_group ON trade_edit_log(group_id);

-- --- Assignment learner ------------------------------------------------------

CREATE TABLE learn_examples (
    id INTEGER PRIMARY KEY,
    domain TEXT NOT NULL,
    field TEXT NOT NULL,
    company TEXT NOT NULL DEFAULT '',   -- company GUID the master belongs to
    feature_key TEXT NOT NULL,
    features TEXT NOT NULL,             -- JSON [[feature, weight], …]
    label_id TEXT NOT NULL,             -- master GUID
    label_name TEXT NOT NULL,           -- display label (cross-company name transfer)
    weight REAL NOT NULL,
    last_outcome TEXT NOT NULL,
    uses INTEGER NOT NULL DEFAULT 1,
    source_ref TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (domain, field, company, feature_key, label_id)
);
CREATE INDEX idx_learn_examples_field ON learn_examples(domain, field);

CREATE TABLE learn_assignments (
    id INTEGER PRIMARY KEY,
    domain TEXT NOT NULL,
    entity_id INTEGER NOT NULL,
    slot TEXT NOT NULL,
    field TEXT NOT NULL,
    label_id TEXT,                      -- master GUID (NULL = undecided)
    label_name TEXT,
    state TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 0,
    suggestions TEXT NOT NULL DEFAULT '[]',
    reason TEXT,
    context TEXT,                       -- JSON features at decision time (undo)
    rewards TEXT NOT NULL DEFAULT '[]', -- JSON rewards applied (undo)
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (domain, entity_id, slot)
);
CREATE INDEX idx_learn_assignments_entity ON learn_assignments(domain, entity_id);

-- --- Corporate actions -------------------------------------------------------

CREATE TABLE ca_stocks (
    security TEXT PRIMARY KEY,          -- "NSE:RELIANCE" / "BSE:XYZ"
    exchange TEXT,
    symbol TEXT,
    company_name TEXT,                  -- the listed company's name per the API
    isin TEXT,
    resolved_at TEXT,
    confirmed INTEGER NOT NULL DEFAULT 0,
    last_ex_date TEXT,
    refetch_from TEXT,
    last_fetched_at TEXT,
    last_error TEXT
);

CREATE TABLE corporate_actions (
    id INTEGER PRIMARY KEY,
    security TEXT NOT NULL,
    isin TEXT,
    symbol TEXT,
    company_name TEXT,
    action_type TEXT NOT NULL,
    kind TEXT NOT NULL,                 -- bonus | split | rights | buyback | demerger | merger | other
    subject TEXT NOT NULL,
    ex_date TEXT,
    record_date TEXT,
    ratio_from REAL,
    ratio_to REAL,
    face_value REAL,
    raw TEXT NOT NULL,
    inputs TEXT NOT NULL DEFAULT '{}',  -- JSON; stock items referenced by GUID
    ignored INTEGER NOT NULL DEFAULT 0,
    ignore_comment TEXT,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (security, action_type, ex_date, subject)
);
CREATE INDEX idx_corporate_actions_ex ON corporate_actions(ex_date);

CREATE TABLE corporate_action_holdings (
    id INTEGER PRIMARY KEY,
    action_id INTEGER NOT NULL REFERENCES corporate_actions(id),
    company TEXT NOT NULL,              -- company GUID
    stock_item_guid TEXT NOT NULL,
    stock_item TEXT NOT NULL,           -- display label
    godown_guid TEXT NOT NULL,
    godown TEXT NOT NULL,               -- display label
    eligible_qty INTEGER NOT NULL,
    warning TEXT,
    participated INTEGER,
    inputs TEXT NOT NULL DEFAULT '{}',  -- JSON; ledgers / stock items by GUID
    group_id INTEGER REFERENCES trade_groups(id),
    UNIQUE (action_id, company, stock_item_guid, godown_guid)
);
CREATE INDEX idx_ca_holdings_action ON corporate_action_holdings(action_id);

CREATE TABLE ca_stock_items (
    company TEXT NOT NULL,              -- company GUID
    stock_item_guid TEXT NOT NULL,
    stock_item TEXT NOT NULL,           -- display label
    nse TEXT,
    bse TEXT,
    security TEXT,
    status TEXT NOT NULL,
    detail TEXT,
    suggestions TEXT,
    PRIMARY KEY (company, stock_item_guid)
);

CREATE TABLE ca_api_usage (
    key_id TEXT NOT NULL,
    day TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 0,
    exhausted INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (key_id, day)
);

-- The voucher(s) currently booked in Tally for a pushed group, one row per
-- REMOTEID. `fingerprint` is the SHA-256 of the GUID-canonical render: a
-- re-render that differs means the FIFO allocation (or another booked value)
-- changed and the voucher must be re-booked (ALTERed via its REMOTEID).
CREATE TABLE trade_booked_vouchers (
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    remote_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    xml TEXT NOT NULL,
    booked_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (group_id, remote_id)
);

-- Holdings reports (broker / depository statements of holdings) the push
-- matches quantities against. One file may hold several investors' holdings
-- (a combined broker report) or one, split into sections that are matched to
-- a (company, godown) automatically (client code / investor name / holdings
-- overlap) or by the user.
CREATE TABLE trade_holding_reports (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    file_hash TEXT NOT NULL,
    as_of TEXT NOT NULL,                    -- the date the holdings are as of
    as_of_source TEXT NOT NULL,             -- file | assumed | user
    report TEXT NOT NULL,                   -- JSON ParsedHoldingReport (rows + sections)
    qty_column INTEGER NOT NULL,
    mappings TEXT NOT NULL DEFAULT '{}',    -- JSON {rowIndex: [stock item GUID, name]} (user-mapped rows)
    uploaded_at TEXT NOT NULL DEFAULT (datetime('now')),
    active INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX idx_trade_holding_reports_active ON trade_holding_reports(active);

-- The user's decision for one section (absent = matched automatically):
-- assigned to a company + godown, or ignored.
CREATE TABLE trade_holding_report_sections (
    report_id INTEGER NOT NULL REFERENCES trade_holding_reports(id),
    section INTEGER NOT NULL,
    company TEXT,                           -- company GUID (NULL when ignored)
    godown_guid TEXT,
    godown TEXT,                            -- display label
    ignored INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (report_id, section)
);
