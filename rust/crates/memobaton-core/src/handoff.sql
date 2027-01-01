-- Scope names use disjoint namespaces for explicit projects, private inboxes
-- and pre-attribution local data. All externally visible IDs are opaque.
CREATE TABLE IF NOT EXISTS agent_materials (
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    source TEXT NOT NULL,
    description TEXT,
    session_id TEXT NOT NULL,
    message_id TEXT,
    turn TEXT,
    occurred_at TEXT,
    received_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_material_scope ON agent_materials(scope, source);

CREATE TABLE IF NOT EXISTS agent_facts (
    id TEXT PRIMARY KEY,
    material_id TEXT NOT NULL REFERENCES agent_materials(id),
    type TEXT NOT NULL,
    topic_key TEXT NOT NULL,
    condition_key TEXT NOT NULL,
    statement TEXT NOT NULL,
    event_at TEXT
);
CREATE INDEX IF NOT EXISTS agent_fact_material ON agent_facts(material_id);

-- A completion links to its own evidence without destroying the creation
-- record. Each version retains its author and is written in the same
-- transaction as the corresponding change and idempotency receipt.
CREATE TABLE IF NOT EXISTS agent_todos (
    id TEXT NOT NULL,
    version INTEGER NOT NULL,
    scope TEXT NOT NULL,
    source TEXT NOT NULL,
    material_id TEXT REFERENCES agent_materials(id),
    item TEXT NOT NULL,
    PRIMARY KEY(id, version)
);
CREATE INDEX IF NOT EXISTS agent_todo_scope ON agent_todos(scope, id, version);
CREATE TABLE IF NOT EXISTS agent_changes (
    seq INTEGER PRIMARY KEY,
    cursor TEXT NOT NULL UNIQUE,
    scope TEXT NOT NULL,
    source TEXT NOT NULL,
    operation TEXT NOT NULL,
    record_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    message_id TEXT,
    digest TEXT NOT NULL,
    at TEXT NOT NULL,
    UNIQUE(scope,source,operation,session_id,message_id)
);
CREATE INDEX IF NOT EXISTS agent_change_scope ON agent_changes(scope, seq);

CREATE INDEX IF NOT EXISTS agent_session ON agent_materials(scope,source,session_id);
CREATE TABLE IF NOT EXISTS agent_evidence_links (
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    source TEXT NOT NULL,
    src_kind TEXT NOT NULL, src_id TEXT NOT NULL,
    dst_kind TEXT NOT NULL, dst_id TEXT NOT NULL,
    relation TEXT NOT NULL, note TEXT NOT NULL,
    UNIQUE(scope,source,src_kind,src_id,dst_kind,dst_id,relation)
);
CREATE INDEX IF NOT EXISTS agent_link_src ON agent_evidence_links(scope,src_kind,src_id);
CREATE INDEX IF NOT EXISTS agent_link_dst ON agent_evidence_links(scope,dst_kind,dst_id);

CREATE TABLE IF NOT EXISTS memory_edits (
    id INTEGER PRIMARY KEY,
    memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    at TEXT NOT NULL,
    editor TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    before_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS commitment_states (
    memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (category IN ('my_todos', 'their_commitments', 'decisions', 'next')),
    item_key TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (memory_id, category, item_key)
);
CREATE INDEX IF NOT EXISTS memory_edits_memory ON memory_edits(memory_id, id);

-- Keep original reports immutable. Revisions inherit the material's audience.
CREATE TABLE IF NOT EXISTS agent_fact_edits (
    fact_id TEXT NOT NULL REFERENCES agent_facts(id),
    version INTEGER NOT NULL,
    actor TEXT NOT NULL,
    at TEXT NOT NULL,
    reason TEXT NOT NULL,
    statement TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('proposed','confirmed','retracted')),
    PRIMARY KEY(fact_id,version)
);
CREATE VIEW IF NOT EXISTS agent_current_facts AS
SELECT f.rowid AS ordinal,f.id,f.material_id,f.type,f.topic_key,f.condition_key,f.event_at,
       f.statement AS reported_statement,coalesce(e.statement,f.statement) AS statement,
       coalesce(e.state,'proposed') AS state,coalesce(e.version,0) AS version
FROM agent_facts f LEFT JOIN agent_fact_edits e ON e.fact_id=f.id
    AND e.version=(SELECT max(version) FROM agent_fact_edits WHERE fact_id=f.id);
