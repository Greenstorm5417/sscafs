-- Initial schema for sscafs (simple SSH chat and file server)

PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS files (
    id               TEXT PRIMARY KEY NOT NULL,
    filename         TEXT NOT NULL UNIQUE,
    storage_path     TEXT NOT NULL UNIQUE,
    uploaded_by      TEXT NOT NULL,
    uploaded_at      INTEGER NOT NULL,
    size_bytes       INTEGER NOT NULL,
    sha256           TEXT NOT NULL,
    mime_type        TEXT,
    deleted_at       INTEGER
);

CREATE INDEX IF NOT EXISTS files_uploaded_at_idx ON files(uploaded_at);
CREATE INDEX IF NOT EXISTS files_uploaded_by_idx ON files(uploaded_by);

CREATE TABLE IF NOT EXISTS messages (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    message_uuid  TEXT NOT NULL UNIQUE,
    user_id       TEXT NOT NULL,
    message_type  TEXT NOT NULL,
    content       TEXT,
    created_at    INTEGER NOT NULL,
    file_id       TEXT,
    FOREIGN KEY (file_id) REFERENCES files(id)
);

CREATE INDEX IF NOT EXISTS messages_created_at_idx ON messages(created_at);
CREATE INDEX IF NOT EXISTS messages_user_id_idx ON messages(user_id);

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    message_uuid UNINDEXED,
    user_id,
    content,
    filename,
    content='messages',
    content_rowid='id'
);

CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, message_uuid, user_id, content, filename)
    VALUES (
        new.id,
        new.message_uuid,
        new.user_id,
        COALESCE(new.content, ''),
        CASE
            WHEN new.message_type = 'file_upload' THEN COALESCE(new.content, '')
            ELSE ''
        END
    );
END;

CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, message_uuid, user_id, content, filename)
    VALUES ('delete', old.id, old.message_uuid, old.user_id, COALESCE(old.content, ''), '');
END;

CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, message_uuid, user_id, content, filename)
    VALUES ('delete', old.id, old.message_uuid, old.user_id, COALESCE(old.content, ''), '');
    INSERT INTO messages_fts(rowid, message_uuid, user_id, content, filename)
    VALUES (
        new.id,
        new.message_uuid,
        new.user_id,
        COALESCE(new.content, ''),
        CASE
            WHEN new.message_type = 'file_upload' THEN COALESCE(new.content, '')
            ELSE ''
        END
    );
END;
