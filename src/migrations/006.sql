-- The key with which an agent logs in over SSH. The TPM of this computer made it, and only
-- that one can use the private part.
CREATE TABLE ssh_keys (
    agent_id    TEXT PRIMARY KEY REFERENCES agents (id),
    -- The line for `authorized_keys`.
    public_key  TEXT NOT NULL,
    tpm_public  BLOB NOT NULL,
    tpm_private BLOB NOT NULL,
    made_at     TEXT NOT NULL
) STRICT;

-- Where an agent may use its key. They go with it.
CREATE TABLE ssh_servers (
    id           TEXT PRIMARY KEY,
    agent_id     TEXT NOT NULL REFERENCES ssh_keys (agent_id) ON DELETE CASCADE,
    user         TEXT NOT NULL,
    host         TEXT NOT NULL,
    port         INTEGER NOT NULL,
    -- The keys that the server had when the operator added it, as JSON.
    host_keys    TEXT NOT NULL,
    looked_up_at TEXT NOT NULL,
    UNIQUE (agent_id, user, host, port)
) STRICT;

-- What a command did with the key, as JSON. See `visits`.
ALTER TABLE steps ADD COLUMN ssh TEXT NOT NULL DEFAULT '[]';
