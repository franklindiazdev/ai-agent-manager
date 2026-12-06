-- Notes can now also be in General, which belongs to no agent. The table is made anew
-- for that. The order of notes of the same second is only in their row ids.
CREATE TABLE notes_new (
    id         TEXT PRIMARY KEY,
    -- The agent in whose section it is. Null for General.
    agent_id   TEXT REFERENCES agents (id),
    author     TEXT NOT NULL CHECK (author IN ('agent', 'operator')),
    -- The agent that wrote it.
    author_id  TEXT REFERENCES agents (id),
    body       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    mark       TEXT CHECK (mark IN ('outdated', 'wrong')),
    -- In General, an agent marks only what it wrote itself.
    marked_by  TEXT CHECK (marked_by IN ('agent', 'operator')),
    marked_at  TEXT,
    CHECK ((author = 'agent') = (author_id IS NOT NULL))
) STRICT;
INSERT INTO notes_new (rowid, id, agent_id, author, author_id, body, created_at, mark, marked_by, marked_at)
    SELECT rowid, id, agent_id, author, iif(author = 'agent', agent_id, NULL),
           body, created_at, mark, marked_by, marked_at
    FROM notes;
DROP TABLE notes;
ALTER TABLE notes_new RENAME TO notes;
CREATE INDEX notes_of_section ON notes (agent_id);

-- Whether the agent may add notes and files to General.
ALTER TABLE access ADD COLUMN general INTEGER NOT NULL DEFAULT 0 CHECK (general IN (0, 1));

CREATE TABLE files (
    id         TEXT PRIMARY KEY,
    -- As for notes.
    agent_id   TEXT REFERENCES agents (id),
    name       TEXT NOT NULL,
    -- The name in the form in which it is compared.
    name_key   TEXT NOT NULL,
    -- The name of its content in the folder files. Every save makes a new one.
    content_id TEXT NOT NULL UNIQUE,
    kind       TEXT NOT NULL CHECK (kind IN ('text', 'image', 'pdf', 'word', 'excel',
                                             'old-excel', 'powerpoint', 'epub', 'other')),
    size       INTEGER NOT NULL,
    secret     INTEGER NOT NULL CHECK (secret IN (0, 1)),
    -- Who saved it last, and when.
    author     TEXT NOT NULL CHECK (author IN ('agent', 'operator')),
    author_id  TEXT REFERENCES agents (id),
    saved_at   TEXT NOT NULL,
    -- How its conversion ended, for a document that somebody has read: text, no text, or
    -- a sentence that says why there is none.
    converted  TEXT CHECK (converted IN ('text', 'cut', 'empty', 'failed')),
    problem    TEXT,
    CHECK ((author = 'agent') = (author_id IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX files_by_name ON files (ifnull(agent_id, ''), name_key);

-- Contents that no file has any more, until they are removed from the folder.
CREATE TABLE removed_contents (
    content_id TEXT PRIMARY KEY
) STRICT;
