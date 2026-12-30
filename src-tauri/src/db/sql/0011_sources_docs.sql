-- Mailed statements and contract notes collected from Sources (plan step 2;
-- money-agent docs/formats/bridge.md). One row per Sources file id, replaced
-- whenever Sources changes it (a locked statement once a password opens it).
-- Nothing here is booked: the Import screens queue these for a person to check.
CREATE TABLE sources_docs (
    id TEXT PRIMARY KEY,                 -- Sources' file id
    kind TEXT NOT NULL CHECK (kind IN ('statement', 'contractNote')),
    status TEXT NOT NULL CHECK (status IN ('ready', 'locked', 'unreadable')),
    file_name TEXT NOT NULL,
    mailed_sha256 TEXT NOT NULL,         -- the attachment as mailed
    mail_from TEXT NOT NULL,
    subject TEXT NOT NULL,
    mailed_at TEXT NOT NULL,             -- RFC 3339
    member_id TEXT NOT NULL,             -- whose mailbox it came to (a hint for the company)
    member_name TEXT NOT NULL,
    problems TEXT NOT NULL DEFAULT '[]', -- JSON array of words
    reading TEXT,                        -- JSON: Sources' reading of a statement
    file BLOB,                           -- the bytes served (a locked PDF Sources opened comes unlocked)
    file_sha256 TEXT,                    -- of `file`
    file_error TEXT,                     -- why the last fetch of the bytes failed (retried later)
    file_tries INTEGER NOT NULL DEFAULT 0, -- failed fetches of this version; retried up to a limit
    received_at INTEGER NOT NULL,        -- unix seconds this version arrived
    queue_state TEXT NOT NULL DEFAULT 'new' CHECK (queue_state IN ('new', 'imported', 'dismissed')),
    queue_comment TEXT
);
CREATE INDEX idx_sources_docs_queue ON sources_docs(kind, queue_state);
