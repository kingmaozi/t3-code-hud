CREATE TABLE IF NOT EXISTS companion_messages(
 seq INTEGER PRIMARY KEY AUTOINCREMENT, scope_key TEXT NOT NULL, message_id TEXT NOT NULL,
 version INTEGER NOT NULL, content_hash TEXT NOT NULL, role TEXT NOT NULL, actor TEXT NOT NULL,
 streaming_state INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, redacted_text TEXT NOT NULL,
 attachments_meta_json TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
 UNIQUE(scope_key,message_id)
) STRICT;
CREATE INDEX IF NOT EXISTS companion_range ON companion_messages(scope_key,seq);
CREATE VIRTUAL TABLE IF NOT EXISTS companion_messages_fts USING fts5(terms);
CREATE TABLE IF NOT EXISTS summary_nodes(
 scope_key TEXT NOT NULL,node_id TEXT NOT NULL,level INTEGER NOT NULL,parent_id TEXT,
 msg_seq_start INTEGER NOT NULL,msg_seq_end INTEGER NOT NULL,turn_count INTEGER NOT NULL,
 summary_text TEXT NOT NULL,verbatim_sha256 TEXT NOT NULL,status TEXT NOT NULL,
 PRIMARY KEY(scope_key,node_id),
 FOREIGN KEY(scope_key,parent_id) REFERENCES summary_nodes(scope_key,node_id)
) STRICT;
CREATE TABLE IF NOT EXISTS ledger_events(
 scope_key TEXT NOT NULL,revision INTEGER NOT NULL,delta_json TEXT NOT NULL,
 PRIMARY KEY(scope_key,revision)
) STRICT;
CREATE TRIGGER IF NOT EXISTS immutable_ledger_update BEFORE UPDATE ON ledger_events
 BEGIN SELECT RAISE(ABORT,'immutable ledger'); END;
CREATE TRIGGER IF NOT EXISTS immutable_ledger_delete BEFORE DELETE ON ledger_events
 BEGIN SELECT RAISE(ABORT,'immutable ledger'); END;
CREATE TABLE IF NOT EXISTS claims(
 scope_key TEXT NOT NULL,id TEXT NOT NULL,source_message_id TEXT NOT NULL,revision INTEGER NOT NULL,
 status TEXT NOT NULL,claim_json TEXT NOT NULL,PRIMARY KEY(scope_key,id),
 FOREIGN KEY(scope_key,source_message_id) REFERENCES companion_messages(scope_key,message_id)
) STRICT;
CREATE INDEX IF NOT EXISTS claims_source ON claims(scope_key,source_message_id);
CREATE TABLE IF NOT EXISTS user_habits(
 scope_key TEXT NOT NULL,id TEXT NOT NULL,observation TEXT NOT NULL,trigger_text TEXT NOT NULL,
 expectation TEXT NOT NULL,PRIMARY KEY(scope_key,id)
) STRICT;
CREATE TABLE IF NOT EXISTS forgotten_rules(
 scope_key TEXT NOT NULL,term TEXT NOT NULL,raw_len INTEGER NOT NULL,digest TEXT NOT NULL,PRIMARY KEY(scope_key,digest)
) STRICT;
CREATE TABLE IF NOT EXISTS sync_cursors(
 scope_key TEXT PRIMARY KEY,sequence INTEGER NOT NULL,pending_finalize TEXT NOT NULL,blocked_count INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS blocked_messages(
 scope_key TEXT NOT NULL,message_id TEXT NOT NULL,version INTEGER NOT NULL,
 PRIMARY KEY(scope_key,message_id,version)
) STRICT;
CREATE TABLE IF NOT EXISTS active_blocked_messages(
 scope_key TEXT NOT NULL,message_id TEXT NOT NULL,
 PRIMARY KEY(scope_key,message_id)
) STRICT;
CREATE TABLE IF NOT EXISTS companion_chat_turns(
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 scope_key TEXT NOT NULL,
 project_id TEXT NOT NULL,
 thread_id TEXT NOT NULL,
 role TEXT NOT NULL,
 redacted_text TEXT NOT NULL,
 draft_prompt TEXT,
 verdict TEXT,
 decision_kind TEXT,
 refs_json TEXT NOT NULL DEFAULT '[]',
 created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS companion_chat_scope ON companion_chat_turns(scope_key, id);
CREATE INDEX IF NOT EXISTS companion_chat_project ON companion_chat_turns(project_id, id);
