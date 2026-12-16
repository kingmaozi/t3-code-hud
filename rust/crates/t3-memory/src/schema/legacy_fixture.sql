CREATE TABLE IF NOT EXISTS memories(
    id TEXT PRIMARY KEY,
    project_slug TEXT NOT NULL,
    project_root TEXT,
    module TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    agent TEXT NOT NULL,
    tags_json TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
ALTER TABLE memories ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
ALTER TABLE memories ADD COLUMN hit_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memories ADD COLUMN last_recalled_at TEXT;
ALTER TABLE memories ADD COLUMN history_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE memories ADD COLUMN supersedes_id TEXT;
ALTER TABLE memories ADD COLUMN memory_scope TEXT NOT NULL DEFAULT 'shared';
ALTER TABLE memories ADD COLUMN worktree_id TEXT NOT NULL DEFAULT '';
ALTER TABLE memories ADD COLUMN branch_name TEXT NOT NULL DEFAULT '';
