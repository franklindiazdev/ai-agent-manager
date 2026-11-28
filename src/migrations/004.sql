-- What the operator allows an agent to use. Without a row, it is nothing.
CREATE TABLE access (
    agent_id TEXT PRIMARY KEY REFERENCES agents (id),
    commands INTEGER NOT NULL CHECK (commands IN (0, 1)),
    internet TEXT NOT NULL CHECK (internet IN ('none', 'sites', 'public')),
    sites    TEXT NOT NULL,
    work_dir TEXT NOT NULL,
    folders  TEXT NOT NULL,
    -- For each folder, the path and the inode of every Git repository that was in it
    -- before the agent could change it, as JSON. The agent cannot change them. What it
    -- makes later is not here.
    repos    TEXT NOT NULL
) STRICT;

-- The commands, pages and searches of a reply, in the order of their row ids.
CREATE TABLE steps (
    id          TEXT PRIMARY KEY,
    message_id  TEXT NOT NULL REFERENCES messages (id),
    -- The id that Claude Code gave to the call.
    call_id     TEXT,
    kind        TEXT NOT NULL CHECK (kind IN ('command', 'page', 'search')),
    -- The length of the reply before it, in UTF-16 units.
    place       INTEGER NOT NULL,
    input       TEXT NOT NULL,
    state       TEXT NOT NULL
                CHECK (state IN ('waiting', 'running', 'done', 'failed', 'refused', 'stopped')),
    exit_code   INTEGER,
    -- Why it was refused or ended, for the operator.
    reason      TEXT,
    -- How many characters are missing in the middle of the output. Null if none are.
    characters_left_out INTEGER,
    -- Why each folder of the agent that the command had to do without could not be
    -- used, as JSON.
    folders_left_out    TEXT NOT NULL DEFAULT '[]',
    created_at  TEXT NOT NULL,
    -- When it began to run. Null while it waits, and if it never ran.
    started_at  TEXT,
    duration_ms INTEGER,
    -- The sites that it reached or was refused, as JSON. This and the output are long, and
    -- come last because a list of steps does not need them: SQLite reads all that is before
    -- a column to get to it.
    visits      TEXT NOT NULL DEFAULT '[]',
    output      TEXT NOT NULL DEFAULT ''
) STRICT;
CREATE INDEX steps_of_message ON steps (message_id);
CREATE INDEX messages_of_conversation ON messages (conversation_id);
