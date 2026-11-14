-- No table is made anew: the order of the notes is only in their hidden row id.
ALTER TABLE notes ADD COLUMN mark TEXT CHECK (mark IN ('outdated', 'wrong'));
ALTER TABLE notes ADD COLUMN marked_by TEXT CHECK (marked_by IN ('agent', 'operator'));
ALTER TABLE notes ADD COLUMN marked_at TEXT;

-- Only the operator could mark notes. The time was not kept.
UPDATE notes SET mark = 'wrong', marked_by = 'operator' WHERE marked_wrong;

ALTER TABLE notes DROP COLUMN marked_wrong;
