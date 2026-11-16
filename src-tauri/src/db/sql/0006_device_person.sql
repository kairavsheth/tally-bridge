-- A paired device's person and its company are the same thing: drop the
-- separate per-device `person` (devices, pairing_tokens). No index, trigger or
-- view references either column (0004 indexes cover other columns only).
ALTER TABLE devices DROP COLUMN person;
ALTER TABLE pairing_tokens DROP COLUMN person;
