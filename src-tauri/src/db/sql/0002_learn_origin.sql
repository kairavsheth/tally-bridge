-- Assignment learner: keep **seed** knowledge (imported from historical Tally
-- vouchers, see docs/daybook-seed.md) apart from what the user taught, so a
-- seed can be replaced or removed without touching the user's decisions.
-- `origin` = 'user' | 'seed:<file hash>', part of the identity of an example.
CREATE TABLE learn_examples_new (
    id INTEGER PRIMARY KEY,
    domain TEXT NOT NULL,
    field TEXT NOT NULL,
    company TEXT NOT NULL DEFAULT '',   -- company GUID the master belongs to
    origin TEXT NOT NULL DEFAULT 'user',
    feature_key TEXT NOT NULL,
    features TEXT NOT NULL,             -- JSON [[feature, weight], …]
    label_id TEXT NOT NULL,             -- master GUID (or a domain label: a type, a template)
    label_name TEXT NOT NULL,           -- display label (cross-company name transfer)
    weight REAL NOT NULL,
    last_outcome TEXT NOT NULL,
    uses INTEGER NOT NULL DEFAULT 1,
    source_ref TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (domain, field, company, origin, feature_key, label_id)
);
INSERT INTO learn_examples_new
    (id, domain, field, company, feature_key, features, label_id, label_name, weight,
     last_outcome, uses, source_ref, created_at, updated_at)
SELECT id, domain, field, company, feature_key, features, label_id, label_name, weight,
       last_outcome, uses, source_ref, created_at, updated_at
FROM learn_examples;
DROP TABLE learn_examples;
ALTER TABLE learn_examples_new RENAME TO learn_examples;
CREATE INDEX idx_learn_examples_field ON learn_examples(domain, field);
