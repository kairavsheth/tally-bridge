-- Preserve the parsed statement's column headers so the Day Book can show the
-- original statement row (header -> value) when an entry is expanded, and offer
-- those columns as @mention fields for bulk narration templates. JSON array of
-- the header strings; NULL for statements imported before this migration.
ALTER TABLE statements ADD COLUMN raw_headers TEXT;
