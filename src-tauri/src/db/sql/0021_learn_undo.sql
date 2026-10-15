-- Undo support for reviewed slots: what a human decision taught the learner,
-- so removing the "reviewed" mark can reverse it.
--   context  JSON features of the slot at decision time
--   rewards  JSON [{labelId, labelName, company, weight}] applied to learn_examples
ALTER TABLE learn_assignments ADD COLUMN context TEXT;
ALTER TABLE learn_assignments ADD COLUMN rewards TEXT NOT NULL DEFAULT '[]';
