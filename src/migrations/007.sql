-- An agent can be deleted, and what it added to General stays with its name. Both tables are
-- made anew for that. The order of notes of the same second is only in their row ids.
CREATE TABLE notes_new (
    id         TEXT PRIMARY KEY,
    -- The agent in whose section it is. Null for General.
    agent_id   TEXT REFERENCES agents (id),
    author     TEXT NOT NULL CHECK (author IN ('agent', 'operator')),
    -- The agent that wrote it, as long as it is there. After that, its name.
    author_id  TEXT REFERENCES agents (id),
    deleted_author TEXT,
    body       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    mark       TEXT CHECK (mark IN ('outdated', 'wrong')),
    -- In General, an agent marks only what it wrote itself.
    marked_by  TEXT CHECK (marked_by IN ('agent', 'operator')),
    marked_at  TEXT,
    CHECK ((author = 'agent') = (author_id IS NOT NULL) + (deleted_author IS NOT NULL))
) STRICT;
INSERT INTO notes_new (rowid, id, agent_id, author, author_id, body, created_at, mark, marked_by, marked_at)
    SELECT rowid, id, agent_id, author, author_id, body, created_at, mark, marked_by, marked_at
    FROM notes;
DROP TABLE notes;
ALTER TABLE notes_new RENAME TO notes;
CREATE INDEX notes_of_section ON notes (agent_id);

CREATE TABLE files_new (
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
    -- Who saved it last, as for notes, and when.
    author     TEXT NOT NULL CHECK (author IN ('agent', 'operator')),
    author_id  TEXT REFERENCES agents (id),
    deleted_author TEXT,
    saved_at   TEXT NOT NULL,
    -- How its conversion ended, for a document that somebody has read: text, no text, or
    -- a sentence that says why there is none.
    converted  TEXT CHECK (converted IN ('text', 'cut', 'empty', 'failed')),
    problem    TEXT,
    CHECK ((author = 'agent') = (author_id IS NOT NULL) + (deleted_author IS NOT NULL))
) STRICT;
INSERT INTO files_new (rowid, id, agent_id, name, name_key, content_id, kind, size, secret,
                       author, author_id, saved_at, converted, problem)
    SELECT rowid, id, agent_id, name, name_key, content_id, kind, size, secret,
           author, author_id, saved_at, converted, problem
    FROM files;
DROP TABLE files;
ALTER TABLE files_new RENAME TO files;
CREATE UNIQUE INDEX files_by_name ON files (ifnull(agent_id, ''), name_key);

-- Agents that are deleted, until their folder in the data folder is removed.
CREATE TABLE removed_agents (
    id TEXT PRIMARY KEY
) STRICT;
