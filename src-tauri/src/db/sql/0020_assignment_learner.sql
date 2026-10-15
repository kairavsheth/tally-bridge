-- Human-in-the-loop assignment learner (`crate::learn`) + the auto-classify
-- review screen.
--
-- `learn_examples` is the classifier's memory: one row per (context, master)
-- pair with an accumulated, clamped, signed reward. Repeating a decision on an
-- identical context bumps the weight instead of adding rows. Masters are
-- remembered by Tally GUID (`label_id`); `label_name` is the name at decision
-- time (display + cross-company name transfer — Tally GUIDs are prefixed with
-- their company's GUID, so they never match across companies).
CREATE TABLE learn_examples (
    id INTEGER PRIMARY KEY,
    domain TEXT NOT NULL,             -- trade | daybook | …
    field TEXT NOT NULL,              -- brokerLedger | chargeLedger | stockItem | …
    company TEXT NOT NULL DEFAULT '', -- company the master belongs to
    feature_key TEXT NOT NULL,        -- stable identity of the context vector
    features TEXT NOT NULL,           -- JSON [[feature, weight], …], L2-normalised
    label_id TEXT NOT NULL,           -- Tally GUID of the master
    label_name TEXT NOT NULL,
    weight REAL NOT NULL,             -- accumulated signed reward
    last_outcome TEXT NOT NULL,       -- accepted | suggestion | corrected | manual | rejected
    uses INTEGER NOT NULL DEFAULT 1,
    source_ref TEXT,                  -- e.g. tradeGroup:12
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (domain, field, company, feature_key, label_id)
);
CREATE INDEX idx_learn_examples_field ON learn_examples(domain, field);

-- The classifier's current verdict per assignment slot of an entity (a trade
-- group today; a ledger entry later). `state`: auto (assigned by the
-- classifier, awaiting review) | suggested (undecided — chips only) |
-- conflict (the stored value disagrees with a confident verdict) | reviewed
-- (a human decided; never overwritten by a re-run).
CREATE TABLE learn_assignments (
    id INTEGER PRIMARY KEY,
    domain TEXT NOT NULL,
    entity_id INTEGER NOT NULL,
    slot TEXT NOT NULL,               -- e.g. brokerLedger | chargeLedger:40 | stockItem:17
    field TEXT NOT NULL,
    label_id TEXT,                    -- the classifier's pick (NULL = undecided)
    label_name TEXT,
    state TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 0,
    suggestions TEXT NOT NULL DEFAULT '[]', -- JSON ranked candidates
    reason TEXT,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (domain, entity_id, slot)
);
CREATE INDEX idx_learn_assignments_entity ON learn_assignments(domain, entity_id);

-- The original imported document, kept (encrypted with the rest of the DB) so
-- the review screen can show it beside the parsed data.
CREATE TABLE trade_import_sources (
    import_id INTEGER PRIMARY KEY REFERENCES trade_imports(id),
    file_ext TEXT NOT NULL,
    content BLOB NOT NULL
);

-- Audit of "advanced edits" (values / lines changed by hand after import).
CREATE TABLE trade_edit_log (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    comment TEXT NOT NULL,
    before_json TEXT NOT NULL,
    after_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_trade_edit_log_group ON trade_edit_log(group_id);
