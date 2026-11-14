-- What the operator calls a conversation. Without a title, the page shows the start
-- of the first message.
ALTER TABLE conversations ADD COLUMN title TEXT;
