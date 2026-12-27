-- Named places from the phones (PROTOCOL.md section 3.3, Place): one row per
-- place id, holding the name of the highest revision seen. The learner keys
-- on the id, so a renamed place keeps what was learned. Only an id, a name and
-- the no-splits flag arrive: never an address or a location.
CREATE TABLE mobile_places (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    name TEXT NOT NULL,
    no_splits INTEGER NOT NULL DEFAULT 0,
    seen_at INTEGER NOT NULL
);
