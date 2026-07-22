use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Row, SqlitePool};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use crate::config::Configuration;
use crate::state::{MessageType, StoredMessage};

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
}

impl Database {
    pub async fn connect(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("create database directory {}", parent.display()))?;
        }

        let options = SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_millis(5000))
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .context("connect to sqlite")?;

        let db = Self { pool };
        db.migrate().await?;
        Ok(db)
    }

    async fn migrate(&self) -> Result<()> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .context("run migrations")?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn insert_message(
        &self,
        message_uuid: &str,
        user_id: &str,
        message_type: MessageType,
        content: Option<&str>,
        created_at: i64,
        file_id: Option<&str>,
    ) -> Result<StoredMessage> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            INSERT INTO messages (message_uuid, user_id, message_type, content, created_at, file_id)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(message_uuid)
        .bind(user_id)
        .bind(message_type.as_str())
        .bind(content)
        .bind(created_at)
        .bind(file_id)
        .execute(&mut *tx)
        .await?;

        let id = result.last_insert_rowid();
        tx.commit().await?;

        self.get_message_by_id(id).await
    }

    pub async fn get_message_by_id(&self, id: i64) -> Result<StoredMessage> {
        let row = sqlx::query(
            r#"
            SELECT m.id, m.message_uuid, m.user_id, m.message_type, m.content, m.created_at, m.file_id,
                   f.size_bytes, f.sha256, f.filename
            FROM messages m
            LEFT JOIN files f ON f.id = m.file_id
            WHERE m.id = ?
            "#,
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?;

        Ok(row_to_message(&row))
    }

    pub async fn recent_messages(&self, limit: u32) -> Result<Vec<StoredMessage>> {
        let rows = sqlx::query(
            r#"
            SELECT m.id, m.message_uuid, m.user_id, m.message_type, m.content, m.created_at, m.file_id,
                   f.size_bytes, f.sha256, f.filename
            FROM messages m
            LEFT JOIN files f ON f.id = m.file_id
            ORDER BY m.created_at DESC, m.id DESC
            LIMIT ?
            "#,
        )
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut msgs: Vec<_> = rows.iter().map(row_to_message).collect();
        msgs.reverse();
        Ok(msgs)
    }

    pub async fn messages_before(&self, before_id: i64, limit: u32) -> Result<Vec<StoredMessage>> {
        let rows = sqlx::query(
            r#"
            SELECT m.id, m.message_uuid, m.user_id, m.message_type, m.content, m.created_at, m.file_id,
                   f.size_bytes, f.sha256, f.filename
            FROM messages m
            LEFT JOIN files f ON f.id = m.file_id
            WHERE m.id < ?
            ORDER BY m.id DESC
            LIMIT ?
            "#,
        )
        .bind(before_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut msgs: Vec<_> = rows.iter().map(row_to_message).collect();
        msgs.reverse();
        Ok(msgs)
    }

    pub async fn search_messages(
        &self,
        query: &str,
        username: Option<&str>,
        from_ts: Option<i64>,
        to_ts: Option<i64>,
        limit: u32,
    ) -> Result<Vec<StoredMessage>> {
        let trimmed = query.trim();
        if trimmed.is_empty() && username.is_none() && from_ts.is_none() && to_ts.is_none() {
            return Ok(Vec::new());
        }

        let mut qb = QueryBuilder::new(
            r#"
            SELECT m.id, m.message_uuid, m.user_id, m.message_type, m.content, m.created_at, m.file_id,
                   f.size_bytes, f.sha256, f.filename
            FROM messages m
            LEFT JOIN files f ON f.id = m.file_id
            "#,
        );

        if !trimmed.is_empty() {
            qb.push(
                r#"
                WHERE m.id IN (
                    SELECT rowid FROM messages_fts WHERE messages_fts MATCH "#,
            );
            qb.push_bind(fts_query(trimmed));
            qb.push(") ");
        } else {
            qb.push(" WHERE 1=1 ");
        }

        if let Some(user) = username {
            qb.push(" AND m.user_id = ");
            qb.push_bind(user);
        }
        if let Some(from) = from_ts {
            qb.push(" AND m.created_at >= ");
            qb.push_bind(from);
        }
        if let Some(to) = to_ts {
            qb.push(" AND m.created_at <= ");
            qb.push_bind(to);
        }

        qb.push(" ORDER BY m.created_at DESC, m.id DESC LIMIT ");
        qb.push_bind(limit as i64);

        let rows = qb.build().fetch_all(&self.pool).await?;
        Ok(rows.iter().map(row_to_message).collect())
    }

    pub async fn total_storage_bytes(&self) -> Result<u64> {
        let row = sqlx::query(
            r#"
            SELECT COALESCE(SUM(size_bytes), 0) AS total
            FROM files
            WHERE deleted_at IS NULL
            "#,
        )
        .fetch_one(&self.pool)
        .await?;
        let total: i64 = row.get("total");
        Ok(total.max(0) as u64)
    }

    pub async fn get_file_by_name(&self, filename: &str) -> Result<Option<FileRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, filename, storage_path, uploaded_by, uploaded_at, size_bytes, sha256, mime_type, deleted_at
            FROM files WHERE filename = ?
            "#,
        )
        .bind(filename)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| row_to_file(&r)))
    }

    pub async fn list_active_files(&self) -> Result<Vec<FileRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT id, filename, storage_path, uploaded_by, uploaded_at, size_bytes, sha256, mime_type, deleted_at
            FROM files
            WHERE deleted_at IS NULL AND sha256 != 'pending'
            ORDER BY filename COLLATE NOCASE
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(row_to_file).collect())
    }

    pub async fn mark_missing_files(&self, config: &Configuration) -> Result<u32> {
        let files = self.list_active_files().await?;
        let now = chrono::Utc::now().timestamp();
        let mut marked = 0u32;
        for f in files {
            let path = config.files.directory.join(&f.storage_path);
            if !path.exists() {
                sqlx::query("UPDATE files SET deleted_at = ? WHERE id = ? AND deleted_at IS NULL")
                    .bind(now)
                    .bind(&f.id)
                    .execute(&self.pool)
                    .await?;
                marked += 1;
            }
        }
        Ok(marked)
    }
}

#[derive(Debug, Clone)]
pub struct FileRecord {
    pub id: String,
    pub filename: String,
    pub storage_path: String,
    #[allow(dead_code)]
    pub uploaded_by: String,
    pub uploaded_at: i64,
    pub size_bytes: i64,
    #[allow(dead_code)]
    pub sha256: String,
    #[allow(dead_code)]
    pub mime_type: Option<String>,
    pub deleted_at: Option<i64>,
}

fn row_to_message(row: &sqlx::sqlite::SqliteRow) -> StoredMessage {
    let message_type = MessageType::parse(row.get::<String, _>("message_type").as_str());
    let content: Option<String> = row.get("content");
    // For file uploads prefer filename from files table when present
    let filename: Option<String> = row.try_get("filename").ok();
    let content = match message_type {
        MessageType::FileUpload => filename.or(content),
        _ => content,
    };
    StoredMessage {
        id: row.get("id"),
        message_uuid: row.get("message_uuid"),
        user_id: row.get("user_id"),
        display_name: String::new(), // filled by caller from allowlist/config
        message_type,
        content,
        created_at: row.get("created_at"),
        file_id: row.get("file_id"),
        file_size: row.try_get("size_bytes").ok(),
        file_sha256: row.try_get("sha256").ok(),
    }
}

fn row_to_file(row: &sqlx::sqlite::SqliteRow) -> FileRecord {
    FileRecord {
        id: row.get("id"),
        filename: row.get("filename"),
        storage_path: row.get("storage_path"),
        uploaded_by: row.get("uploaded_by"),
        uploaded_at: row.get("uploaded_at"),
        size_bytes: row.get("size_bytes"),
        sha256: row.get("sha256"),
        mime_type: row.get("mime_type"),
        deleted_at: row.get("deleted_at"),
    }
}

fn fts_query(q: &str) -> String {
    // Escape FTS5 special chars by wrapping tokens in quotes
    let cleaned: String = q
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == ' ' {
            c
        } else {
            ' '
        })
        .collect();
    cleaned
        .split_whitespace()
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" ")
}
