-- Add-on cards: the add-on holder's ledger names the parent card's ledger
-- (PARENTCARDLEDGER UDF, `tdl/LedgerMappingUDFs.tdl`) so an expense report
-- from the add-on holder matches entries imported in the parent card's
-- statement (validated by the statement's card-holder column).
ALTER TABLE tally_ledgers ADD COLUMN parent_card_ledger_guid TEXT;
-- On an add-on card link: which company is the add-on holder's side (the
-- child), and the parent card ledger (in the other company).
ALTER TABLE intercompany_links ADD COLUMN child_company TEXT;
ALTER TABLE intercompany_links ADD COLUMN parent_card_guid TEXT;
ALTER TABLE intercompany_links ADD COLUMN parent_card_name TEXT;
