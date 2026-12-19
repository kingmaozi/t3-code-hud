CREATE TABLE IF NOT EXISTS companion_wiki_docs(
 project_key TEXT NOT NULL, slug TEXT NOT NULL, title TEXT NOT NULL, body_md TEXT NOT NULL,
 revision INTEGER NOT NULL DEFAULT 1, updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(project_key,slug)
) STRICT;
CREATE TABLE IF NOT EXISTS companion_wiki_cursor(
 project_key TEXT PRIMARY KEY, last_thread_id TEXT NOT NULL DEFAULT '',
 last_sequence INTEGER NOT NULL DEFAULT 0, content_hash TEXT NOT NULL DEFAULT '',
 updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS companion_risk_alerts(
 scope_key TEXT PRIMARY KEY, sequence INTEGER NOT NULL, fingerprint TEXT NOT NULL,
 boundary_summary TEXT NOT NULL, question TEXT NOT NULL, options_json TEXT NOT NULL,
 dismissed INTEGER NOT NULL DEFAULT 0, created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS companion_wiki_recent ON companion_wiki_cursor(updated_at_ms);
CREATE INDEX IF NOT EXISTS companion_alert_active ON companion_risk_alerts(created_at_ms) WHERE dismissed=0;
