CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE logins (
    token_hash TEXT PRIMARY KEY,
    expires_at TEXT NOT NULL
) STRICT;

CREATE TABLE agents (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL UNIQUE,
    role_text  TEXT NOT NULL,
    role_hash  TEXT NOT NULL,
    state      TEXT NOT NULL CHECK (state IN ('active', 'archived')),
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE notes (
    id           TEXT PRIMARY KEY,
    agent_id     TEXT NOT NULL REFERENCES agents (id),
    author       TEXT NOT NULL CHECK (author IN ('agent', 'operator')),
    body         TEXT NOT NULL,
    marked_wrong INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT NOT NULL
) STRICT;

CREATE TABLE tool_receipts (
    agent_id   TEXT NOT NULL,
    request_id TEXT NOT NULL,
    digest     TEXT NOT NULL,
    result     TEXT NOT NULL,
    PRIMARY KEY (agent_id, request_id)
) STRICT;

CREATE TABLE conversations (
    id                TEXT PRIMARY KEY,
    agent_id          TEXT NOT NULL REFERENCES agents (id),
    claude_session_id TEXT,
    created_at        TEXT NOT NULL
) STRICT;

CREATE TABLE messages (
    id              TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations (id),
    author          TEXT NOT NULL CHECK (author IN ('operator', 'agent', 'system')),
    body            TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('streaming', 'done', 'failed', 'stopped')),
    error           TEXT,
    cost_usd        REAL,
    duration_ms     INTEGER,
    created_at      TEXT NOT NULL
) STRICT;
