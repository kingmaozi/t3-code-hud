CREATE TABLE IF NOT EXISTS companion_strategy(
 project_key TEXT PRIMARY KEY, revision INTEGER NOT NULL,
 mode TEXT NOT NULL CHECK(mode IN ('stable','active')), items_json TEXT NOT NULL,
 preferences_json TEXT NOT NULL, legacy_digest TEXT NOT NULL DEFAULT '', updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS companion_session(
 scope_key TEXT PRIMARY KEY, revision INTEGER NOT NULL, generation INTEGER NOT NULL,
 working_state_json TEXT NOT NULL, locked_constraints_json TEXT NOT NULL,
 grill_state_json TEXT NOT NULL, model_override_json TEXT, l2_state_json TEXT NOT NULL,
 analyzed_through INTEGER NOT NULL DEFAULT 0, updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS companion_observations(
 scope_key TEXT NOT NULL, kind TEXT NOT NULL, fingerprint TEXT NOT NULL, hit_count INTEGER NOT NULL,
 first_sequence INTEGER NOT NULL, last_sequence INTEGER NOT NULL, evidence_ids_json TEXT NOT NULL,
 shown_at_ms INTEGER NOT NULL DEFAULT 0, suppressed_until_ms INTEGER NOT NULL DEFAULT 0,
 status TEXT NOT NULL, PRIMARY KEY(scope_key,kind,fingerprint)
) STRICT;
CREATE TABLE IF NOT EXISTS companion_exchanges(
 id INTEGER PRIMARY KEY AUTOINCREMENT, scope_key TEXT NOT NULL, request_id TEXT NOT NULL,
 kind TEXT NOT NULL, user_text TEXT NOT NULL, assistant_text TEXT NOT NULL, suggested_reply TEXT,
 refs_json TEXT NOT NULL, model_id TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
 UNIQUE(scope_key,request_id)
) STRICT;
CREATE INDEX IF NOT EXISTS exchange_history ON companion_exchanges(scope_key,id);
CREATE TRIGGER IF NOT EXISTS exchange_retention AFTER INSERT ON companion_exchanges BEGIN
 DELETE FROM companion_exchanges WHERE scope_key=NEW.scope_key AND id <=
 (SELECT id FROM companion_exchanges WHERE scope_key=NEW.scope_key ORDER BY id DESC LIMIT 1 OFFSET 100);
END;
CREATE TRIGGER IF NOT EXISTS observation_retention AFTER INSERT ON companion_observations BEGIN
 DELETE FROM companion_observations WHERE rowid IN
 (SELECT rowid FROM companion_observations WHERE scope_key=NEW.scope_key
 AND status<>'internal' AND kind<>'advisor_baseline'
 ORDER BY suppressed_until_ms DESC,last_sequence DESC,rowid DESC LIMIT -1 OFFSET 128);
END;
-- Only adjacent, complete pairs in the same canonical scope are eligible.
WITH turns AS (
 SELECT *,lag(role) OVER w previous_role,lag(redacted_text) OVER w question
 FROM companion_chat_turns WINDOW w AS (PARTITION BY scope_key ORDER BY id)
)
INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms)
 SELECT scope_key,'legacy:'||id,coalesce(verdict,'')||':'||coalesce(decision_kind,''),question,redacted_text,draft_prompt,
 CASE WHEN json_valid(refs_json) THEN refs_json ELSE '[]' END,'legacy',created_at_ms
 FROM turns WHERE role='assistant' AND previous_role='user' AND trim(question)<>'' AND trim(redacted_text)<>''
 ORDER BY id ON CONFLICT(scope_key,request_id) DO NOTHING;
UPDATE summary_nodes SET status='invalidated',summary_text='' WHERE status='active';
