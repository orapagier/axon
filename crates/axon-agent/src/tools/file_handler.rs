use anyhow::Context;
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentFile {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub size_bytes: usize,
    pub platform: Option<String>,
    pub chat_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: String,
    pub filename: String,
    pub mime_type: Option<String>,
    pub path: String,
    pub direction: String,
    pub size_bytes: Option<i64>,
    pub platform: Option<String>,
    pub chat_id: Option<String>,
    pub created_at: String,
}

#[derive(Clone)]
pub struct FileHandler {
    incoming_dir: PathBuf,
    _outgoing_dir: PathBuf,
    db: Arc<Pool<SqliteConnectionManager>>,
}

impl FileHandler {
    pub fn new(db: Arc<Pool<SqliteConnectionManager>>) -> anyhow::Result<Self> {
        // Shared resolver so the agent and every node read/write the same dir.
        let dir = axon_core::data_files_dir();
        std::fs::create_dir_all(&dir)?;
        Ok(FileHandler {
            incoming_dir: dir.clone(),
            _outgoing_dir: dir,
            db,
        })
    }
    /// Recursively scans JSON for paths in data/files and indexes them.
    /// `direction` labels what the scan represents: "incoming" for payloads
    /// that carry files INTO the system (trigger/user uploads), "outgoing"
    /// for files produced by agent tools or workflow nodes. Re-registering
    /// the same path is last-writer-wins, so a file the workflow re-emits
    /// downstream ends up labeled outgoing.
    pub async fn register_from_json(
        &self,
        val: &serde_json::Value,
        platform: Option<String>,
        direction: &str,
    ) {
        match val {
            serde_json::Value::String(s) => {
                let path = std::path::Path::new(s);
                let is_likely_ours = if s.len() > 3 {
                    let s_low = s.to_lowercase().replace("\\", "/");
                    s_low.contains("data/files")
                        || s_low.contains("/data/")
                        || s_low.contains("\\data\\")
                        || s_low.contains("axon-agent/data")
                } else {
                    false
                };

                if is_likely_ours && path.exists() && path.is_file() {
                    tracing::info!("Found potential file path in JSON: {}", s);
                    let filename = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("unknown")
                        .to_string();
                    if let Ok(bytes) = std::fs::read(path) {
                        let hash = format!("{:x}", Sha256::digest(&bytes));
                        tracing::info!(
                            "Registering discovered file: {} (hash: {})",
                            filename,
                            hash
                        );
                        let _ = self
                            .store_path(
                                hash,
                                filename,
                                s.clone(),
                                "application/octet-stream".to_string(), // Default
                                bytes.len(),
                                platform,
                                direction,
                            )
                            .await;
                    }
                }
            }
            serde_json::Value::Object(map) => {
                for v in map.values() {
                    Box::pin(self.register_from_json(v, platform.clone(), direction)).await;
                }
            }
            serde_json::Value::Array(arr) => {
                for v in arr {
                    Box::pin(self.register_from_json(v, platform.clone(), direction)).await;
                }
            }
            _ => {}
        }
    }

    /// Register an existing file in the staging directory into the database
    #[allow(clippy::too_many_arguments)]
    pub async fn store_path(
        &self,
        id: String,
        filename: String,
        path: String,
        mime_type: String,
        size: usize,
        platform: Option<String>,
        direction: &str,
    ) -> anyhow::Result<()> {
        let conn = self.db.get().context("DB pool")?;
        // Keep only the newest record for a given on-disk path: drop any prior
        // rows that point at the same (now overwritten) file under a different id.
        conn.execute(
            "DELETE FROM files WHERE path = ?1 AND id <> ?2",
            rusqlite::params![path, id],
        )?;
        // A user-supplied file stays incoming even when a later tool/agent pass
        // re-registers the same bytes (same hash → same id) as an output.
        conn.execute(
            "INSERT INTO files (id,filename,mime_type,path,direction,size_bytes,platform,chat_id,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,datetime('now'))
             ON CONFLICT(id) DO UPDATE SET
                 filename    = excluded.filename,
                 mime_type   = excluded.mime_type,
                 path        = excluded.path,
                 direction   = CASE WHEN files.direction = 'incoming' THEN 'incoming' ELSE excluded.direction END,
                 size_bytes  = excluded.size_bytes,
                 platform    = excluded.platform,
                 chat_id     = excluded.chat_id,
                 created_at  = excluded.created_at",
            rusqlite::params![id, filename, mime_type, path, direction, size as i64, platform, None::<String>],
        )?;
        Ok(())
    }

    /// Index files the user attached to a run (Telegram/Slack/Discord and
    /// dashboard chat uploads) so they appear in the Files page's Incoming
    /// bucket. The bytes are already staged; this only records them.
    pub async fn register_incoming(
        &self,
        files: &[crate::files::AttachedFile],
        platform: Option<String>,
    ) {
        for f in files {
            let Ok(bytes) = tokio::fs::read(&f.local_path).await else {
                continue;
            };
            let hash = format!("{:x}", Sha256::digest(&bytes));
            let _ = self
                .store_path(
                    hash,
                    f.original_name.clone(),
                    f.local_path.clone(),
                    f.mime_type.clone(),
                    bytes.len(),
                    platform.clone(),
                    "incoming",
                )
                .await;
        }
    }

    pub async fn store_file(
        &self,
        file: AgentFile,
        direction: &str,
    ) -> anyhow::Result<(String, String)> {
        let hash = format!("{:x}", Sha256::digest(&file.bytes));
        let safe = file
            .filename
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();

        let staged_name = if safe.is_empty() {
            "file".to_string()
        } else {
            safe
        };
        let dest = self.incoming_dir.join(&staged_name);

        // Overwrite any existing file with the same name so only the newest
        // copy is kept on disk.
        tokio::fs::write(&dest, &file.bytes)
            .await
            .context("write staged file")?;

        let path_str = dest.to_string_lossy().to_string();
        self.store_path(
            hash.clone(),
            file.filename,
            path_str.clone(),
            file.mime_type,
            file.size_bytes,
            file.platform,
            direction,
        )
        .await?;

        Ok((hash, path_str))
    }
    pub async fn read(&self, id: &str) -> anyhow::Result<AgentFile> {
        let (filename, mime_type, path) = {
            let conn = self.db.get().context("DB pool")?;
            conn.query_row(
                "SELECT filename,mime_type,path FROM files WHERE id=?1",
                rusqlite::params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .context("File not found")?
        };
        let bytes = tokio::fs::read(&path).await.context("read file")?;
        Ok(AgentFile {
            id: id.to_string(),
            filename,
            mime_type: mime_type.unwrap_or_else(|| {
                mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .to_string()
            }),
            size_bytes: bytes.len(),
            bytes,
            platform: None,
            chat_id: None,
        })
    }
    pub fn list(&self, direction: &str) -> anyhow::Result<Vec<FileRecord>> {
        let conn = self.db.get().context("DB pool")?;
        let mut s = conn.prepare("SELECT id,filename,mime_type,path,direction,size_bytes,platform,chat_id,created_at FROM files WHERE direction=?1 ORDER BY created_at DESC LIMIT 100")?;
        let rows = s.query_map(rusqlite::params![direction], |r| {
            Ok(FileRecord {
                id: r.get(0)?,
                filename: r.get(1)?,
                mime_type: r.get(2)?,
                path: r.get(3)?,
                direction: r.get(4)?,
                size_bytes: r.get(5)?,
                platform: r.get(6)?,
                chat_id: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;

        let res: Vec<FileRecord> = rows.filter_map(|r| r.ok()).collect();
        Ok(res)
    }

    pub async fn delete(&self, id: &str) -> anyhow::Result<()> {
        let path: Option<String> = {
            let conn = self.db.get().context("DB pool")?;
            conn.query_row(
                "SELECT path FROM files WHERE id = ?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .optional()?
        };

        if let Some(p) = path {
            let _ = tokio::fs::remove_file(p).await;
            let conn = self.db.get().context("DB pool")?;
            conn.execute("DELETE FROM files WHERE id = ?1", rusqlite::params![id])?;
        }
        Ok(())
    }

    pub async fn delete_all(&self, direction: Option<&str>) -> anyhow::Result<usize> {
        let to_delete: Vec<String> = {
            let conn = self.db.get().context("DB pool")?;
            let sql = if direction.is_some() {
                "SELECT path FROM files WHERE direction = ?1"
            } else {
                "SELECT path FROM files"
            };
            let mut stmt = conn.prepare(sql)?;
            if let Some(dir) = direction {
                let rows = stmt.query_map(rusqlite::params![dir], |r| r.get::<_, String>(0))?;
                rows.filter_map(|r| r.ok()).collect()
            } else {
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.filter_map(|r| r.ok()).collect()
            }
        };

        for path in &to_delete {
            let _ = tokio::fs::remove_file(path).await;
        }

        let conn = self.db.get().context("DB pool")?;
        if let Some(dir) = direction {
            conn.execute(
                "DELETE FROM files WHERE direction = ?1",
                rusqlite::params![dir],
            )?;
        } else {
            conn.execute("DELETE FROM files", [])?;
        }

        Ok(to_delete.len())
    }

    pub async fn cleanup_old(&self, max_age: std::time::Duration) -> anyhow::Result<usize> {
        let threshold = (chrono::Utc::now() - chrono::Duration::from_std(max_age).unwrap())
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();

        let to_delete: Vec<(String, String)> = {
            let conn = self.db.get().context("DB pool")?;
            let mut s = conn.prepare("SELECT id, path FROM files WHERE created_at < ?1")?;
            let rows = s.query_map(rusqlite::params![threshold], |r| {
                let id: String = r.get(0)?;
                let path: String = r.get(1)?;
                Ok((id, path))
            })?;
            rows.filter_map(|r| r.ok()).collect()
        };

        let mut count = 0;
        for (id, path) in to_delete {
            let _ = tokio::fs::remove_file(path).await;
            if let Ok(conn) = self.db.get() {
                let _ = conn.execute("DELETE FROM files WHERE id = ?1", rusqlite::params![id]);
            }
            count += 1;
        }

        if count > 0 {
            tracing::info!("Cleaned up {} old stored files", count);
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn incoming_stays_incoming_when_the_same_bytes_are_reregistered() {
        let db_path = std::env::temp_dir().join(format!(
            "axon_file_handler_test_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pool = Arc::new(Pool::new(SqliteConnectionManager::file(&db_path)).unwrap());
        pool.get()
            .unwrap()
            .execute_batch(
                "CREATE TABLE files (
                     id TEXT PRIMARY KEY, filename TEXT NOT NULL, mime_type TEXT,
                     path TEXT NOT NULL, direction TEXT NOT NULL, size_bytes INTEGER,
                     platform TEXT, chat_id TEXT, created_at TEXT NOT NULL
                 );",
            )
            .unwrap();

        let handler = FileHandler::new(Arc::clone(&pool)).unwrap();
        let args = |direction| {
            (
                "same-hash".to_string(),
                "a.txt".to_string(),
                "/staged/a.txt".to_string(),
                "text/plain".to_string(),
                1,
                None,
                direction,
            )
        };
        let (id, name, path, mime, size, platform, dir) = args("incoming");
        handler
            .store_path(id, name, path, mime, size, platform, dir)
            .await
            .unwrap();
        let (id, name, path, mime, size, platform, dir) = args("outgoing");
        handler
            .store_path(id, name, path, mime, size, platform, dir)
            .await
            .unwrap();

        assert_eq!(handler.list("incoming").unwrap().len(), 1);
        assert!(handler.list("outgoing").unwrap().is_empty());

        drop(handler);
        drop(pool);
        let _ = std::fs::remove_file(&db_path);
    }
}
