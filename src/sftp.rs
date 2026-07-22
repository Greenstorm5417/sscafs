use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use russh_sftp::server::{Handler, StatusReply};
use sha2::{Digest, Sha256};
use tokio::fs::{self, File as TokioFile, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tracing::{info, warn};
use uuid::Uuid;

use crate::state::{AppState, ChatEvent, MessageType};
use crate::util::validate_shared_filename;

const SHARED: &str = "/shared";

pub struct SftpSession {
    state: Arc<AppState>,
    user_id: String,
    display_name: String,
    version: Option<u32>,
    handles: HashMap<String, OpenHandle>,
    dir_done: HashMap<String, bool>,
}

enum OpenHandle {
    Dir {
        path: String,
    },
    File {
        file: TokioFile,
        writable: bool,
        upload: Option<Box<UploadState>>,
    },
}

struct UploadState {
    filename: String,
    tmp_path: PathBuf,
    reserved_id: String,
    bytes_written: u64,
    hasher: Sha256,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl SftpSession {
    pub fn new(state: Arc<AppState>, user_id: String, display_name: String) -> Self {
        Self {
            state,
            user_id,
            display_name,
            version: None,
            handles: HashMap::new(),
            dir_done: HashMap::new(),
        }
    }

    fn attrs_for_file(size: u64, mtime: u32) -> FileAttributes {
        let mut a = FileAttributes {
            size: Some(size),
            uid: Some(1000),
            gid: Some(1000),
            permissions: Some(0o100644),
            atime: Some(mtime),
            mtime: Some(mtime),
            ..Default::default()
        };
        a.set_regular(true);
        a
    }

    fn attrs_dir() -> FileAttributes {
        let mut a = FileAttributes {
            permissions: Some(0o040755),
            uid: Some(1000),
            gid: Some(1000),
            ..Default::default()
        };
        a.set_dir(true);
        a
    }

    fn normalize_vpath(path: &str) -> Result<String, StatusCode> {
        let p = if path.is_empty() { "/" } else { path };
        let mut parts = Vec::new();
        for part in p.split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                parts.pop();
                continue;
            }
            parts.push(part);
        }
        if parts.is_empty() {
            Ok("/".into())
        } else {
            Ok(format!("/{}", parts.join("/")))
        }
    }

    fn shared_filename(vpath: &str) -> Result<String, StatusCode> {
        let n = Self::normalize_vpath(vpath)?;
        if let Some(rest) = n.strip_prefix("/shared/") {
            if rest.is_empty() || rest.contains('/') {
                return Err(StatusCode::NoSuchFile);
            }
            return validate_shared_filename(rest).map_err(|_| StatusCode::Failure);
        }
        // Bare filename relative to /shared (cwd)
        if !n.contains('/') || n.starts_with('/') && n.matches('/').count() == 0 {
            let name = n.trim_start_matches('/');
            if !name.is_empty() && !name.contains('/') {
                return validate_shared_filename(name).map_err(|_| StatusCode::Failure);
            }
        }
        // /filename → treat as /shared/filename
        if let Some(name) = n.strip_prefix('/') {
            if !name.is_empty() && !name.contains('/') && name != "shared" {
                return validate_shared_filename(name).map_err(|_| StatusCode::Failure);
            }
        }
        Err(StatusCode::NoSuchFile)
    }

    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        }
    }
}

impl Handler for SftpSession {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }

    async fn init(
        &mut self,
        version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        if self.version.is_some() {
            return Err(StatusCode::Failure.into());
        }
        self.version = Some(version);
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        // Land clients in /shared so `get filename` works as documented.
        let n = if path.is_empty() || path == "." || path == "./" {
            SHARED.to_string()
        } else {
            Self::normalize_vpath(&path).unwrap_or_else(|_| SHARED.to_string())
        };
        let n = if n == "/" { SHARED.to_string() } else { n };
        Ok(Name {
            id,
            files: vec![File::new(n, Self::attrs_dir())],
        })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let n = Self::normalize_vpath(&path).map_err(StatusReply::from)?;
        if n != "/" && n != SHARED {
            return Err(StatusCode::NoSuchFile.into());
        }
        let handle = Uuid::new_v4().to_string();
        self.dir_done.insert(handle.clone(), false);
        self.handles
            .insert(handle.clone(), OpenHandle::Dir { path: n });
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let done = self.dir_done.get(&handle).copied().unwrap_or(true);
        if done {
            return Err(StatusCode::Eof.into());
        }
        let path = match self.handles.get(&handle) {
            Some(OpenHandle::Dir { path }) => path.clone(),
            _ => return Err(StatusCode::Failure.into()),
        };
        self.dir_done.insert(handle, true);

        let mut files = Vec::new();
        if path == "/" {
            files.push(File::new(".", Self::attrs_dir()));
            files.push(File::new("..", Self::attrs_dir()));
            files.push(File::new("shared", Self::attrs_dir()));
        } else if path == SHARED {
            files.push(File::new(".", Self::attrs_dir()));
            files.push(File::new("..", Self::attrs_dir()));
            match self.state.database.list_active_files().await {
                Ok(list) => {
                    for f in list {
                        let path = self
                            .state
                            .configuration
                            .files
                            .directory
                            .join(&f.storage_path);
                        if !path.exists() {
                            continue;
                        }
                        files.push(File::new(
                            f.filename,
                            Self::attrs_for_file(f.size_bytes as u64, f.uploaded_at as u32),
                        ));
                    }
                }
                Err(e) => {
                    warn!(error = %e, "list files failed");
                    return Err(StatusCode::Failure.into());
                }
            }
        }
        Ok(Name { id, files })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        match self.handles.remove(&handle) {
            Some(OpenHandle::File {
                mut file,
                upload: Some(upload),
                ..
            }) => {
                if let Err(e) = finalize_upload(
                    &self.state,
                    &self.user_id,
                    &self.display_name,
                    *upload,
                    &mut file,
                )
                .await
                {
                    warn!(error = %e, user = %self.user_id, "upload finalize failed");
                    return Err(StatusCode::Failure
                        .with_message(format!("Upload failed: {e}")));
                }
            }
            Some(_) => {
                self.dir_done.remove(&handle);
            }
            None => {}
        }
        Ok(Self::ok(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let n = Self::normalize_vpath(&path).map_err(StatusReply::from)?;
        let attrs = if n == "/" || n == SHARED {
            Self::attrs_dir()
        } else {
            let filename = Self::shared_filename(&n).map_err(StatusReply::from)?;
            let rec = self
                .state
                .database
                .get_file_by_name(&filename)
                .await
                .map_err(|_| StatusReply::from(StatusCode::Failure))?
                .ok_or_else(|| StatusReply::from(StatusCode::NoSuchFile))?;
            if rec.deleted_at.is_some() {
                return Err(StatusCode::NoSuchFile.into());
            }
            Self::attrs_for_file(rec.size_bytes as u64, rec.uploaded_at as u32)
        };
        Ok(Attrs { id, attrs })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        match self.handles.get(&handle) {
            Some(OpenHandle::Dir { .. }) => Ok(Attrs {
                id,
                attrs: Self::attrs_dir(),
            }),
            Some(OpenHandle::File { file, upload, .. }) => {
                let size = if let Some(u) = upload {
                    u.bytes_written
                } else {
                    file.metadata().await.map(|m| m.len()).unwrap_or(0)
                };
                Ok(Attrs {
                    id,
                    attrs: Self::attrs_for_file(size, chrono::Utc::now().timestamp() as u32),
                })
            }
            None => Err(StatusCode::Failure.into()),
        }
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let n = Self::normalize_vpath(&filename).map_err(StatusReply::from)?;
        let name = Self::shared_filename(&n).map_err(StatusReply::from)?;

        let creating = flags.contains(OpenFlags::CREATE) || flags.contains(OpenFlags::TRUNCATE);
        let writing =
            flags.contains(OpenFlags::WRITE) || flags.contains(OpenFlags::APPEND) || creating;
        let reading = flags.contains(OpenFlags::READ) || !writing;

        if writing {
            info!(user = %self.user_id, file = %name, "upload attempt");
            if let Ok(Some(_)) = self.state.database.get_file_by_name(&name).await {
                warn!(user = %self.user_id, file = %name, "duplicate filename rejected");
                return Err(StatusCode::Failure.with_message(format!(
                    "Upload denied: a file named \"{name}\" already exists."
                )));
            }

            let permit = self
                .state
                .upload_permit(&self.user_id)
                .await
                .ok_or_else(|| {
                    StatusCode::Failure.with_message("too many concurrent uploads")
                })?;

            let file_id = Uuid::new_v4().to_string();
            let tmp_path = self
                .state
                .configuration
                .files
                .temporary_directory
                .join(format!("{file_id}.part"));
            let storage_name = format!("{file_id}.bin");
            let now = chrono::Utc::now().timestamp();

            let insert = sqlx::query(
                r#"
                INSERT INTO files (id, filename, storage_path, uploaded_by, uploaded_at, size_bytes, sha256, mime_type, deleted_at)
                VALUES (?, ?, ?, ?, ?, 0, 'pending', NULL, NULL)
                "#,
            )
            .bind(&file_id)
            .bind(&name)
            .bind(&storage_name)
            .bind(&self.user_id)
            .bind(now)
            .execute(self.state.database.pool())
            .await;

            if let Err(e) = insert {
                warn!(error = %e, file = %name, "filename reservation failed");
                return Err(StatusCode::Failure.with_message(format!(
                    "Upload denied: a file named \"{name}\" already exists."
                )));
            }

            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .await
                .map_err(|e| {
                    warn!(error = %e, "temp file create failed");
                    StatusReply::from(StatusCode::Failure)
                })?;

            let handle = Uuid::new_v4().to_string();
            self.handles.insert(
                handle.clone(),
                OpenHandle::File {
                    file,
                    writable: true,
                    upload: Some(Box::new(UploadState {
                        filename: name,
                        tmp_path,
                        reserved_id: file_id,
                        bytes_written: 0,
                        hasher: Sha256::new(),
                        _permit: permit,
                    })),
                },
            );
            return Ok(Handle { id, handle });
        }

        if reading {
            info!(user = %self.user_id, file = %name, "download attempt");
            let rec = self
                .state
                .database
                .get_file_by_name(&name)
                .await
                .map_err(|_| StatusReply::from(StatusCode::Failure))?
                .ok_or_else(|| StatusReply::from(StatusCode::NoSuchFile))?;
            if rec.deleted_at.is_some() {
                return Err(StatusCode::NoSuchFile.into());
            }
            let path = self
                .state
                .configuration
                .files
                .directory
                .join(&rec.storage_path);
            let canon_root = fs::canonicalize(&self.state.configuration.files.directory)
                .await
                .map_err(|_| StatusReply::from(StatusCode::Failure))?;
            let canon = fs::canonicalize(&path)
                .await
                .map_err(|_| StatusReply::from(StatusCode::NoSuchFile))?;
            if !canon.starts_with(&canon_root) {
                return Err(StatusCode::NoSuchFile.into());
            }
            let file = TokioFile::open(&canon)
                .await
                .map_err(|_| StatusReply::from(StatusCode::NoSuchFile))?;
            let handle = Uuid::new_v4().to_string();
            self.handles.insert(
                handle.clone(),
                OpenHandle::File {
                    file,
                    writable: false,
                    upload: None,
                },
            );
            return Ok(Handle { id, handle });
        }

        Err(StatusCode::OpUnsupported.into())
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let OpenHandle::File { file, writable, .. } = self
            .handles
            .get_mut(&handle)
            .ok_or_else(|| StatusReply::from(StatusCode::Failure))?
        else {
            return Err(StatusCode::Failure.into());
        };
        if *writable {
            return Err(StatusCode::Failure.into());
        }
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|_| StatusReply::from(StatusCode::Failure))?;
        let mut buf = vec![0u8; len as usize];
        let n = file
            .read(&mut buf)
            .await
            .map_err(|_| StatusReply::from(StatusCode::Failure))?;
        if n == 0 {
            return Err(StatusCode::Eof.into());
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let OpenHandle::File {
            file,
            writable,
            upload,
            ..
        } = self
            .handles
            .get_mut(&handle)
            .ok_or_else(|| StatusReply::from(StatusCode::Failure))?
        else {
            return Err(StatusCode::Failure.into());
        };
        if !*writable {
            return Err(StatusCode::PermissionDenied.into());
        }
        let upload = upload
            .as_mut()
            .ok_or_else(|| StatusReply::from(StatusCode::Failure))?;
        let max_file = self.state.configuration.files.maximum_file_size_bytes;
        if offset != upload.bytes_written {
            warn!(user = %self.user_id, "non-sequential upload write");
            return Err(StatusCode::Failure.into());
        }
        let new_size = upload.bytes_written.saturating_add(data.len() as u64);
        if new_size > max_file {
            warn!(user = %self.user_id, "upload exceeds max file size");
            return Err(StatusCode::Failure.with_message("file exceeds maximum size"));
        }
        let total = self
            .state
            .database
            .total_storage_bytes()
            .await
            .unwrap_or(0);
        if total.saturating_add(new_size)
            > self.state.configuration.files.maximum_total_storage_bytes
        {
            warn!(user = %self.user_id, "upload exceeds total storage");
            return Err(StatusCode::Failure.with_message("storage limit exceeded"));
        }

        file.write_all(&data)
            .await
            .map_err(|_| StatusReply::from(StatusCode::Failure))?;
        upload.hasher.update(&data);
        upload.bytes_written = new_size;
        Ok(Self::ok(id))
    }

    async fn remove(&mut self, _id: u32, _filename: String) -> Result<Status, Self::Error> {
        Err(StatusCode::PermissionDenied.into())
    }

    async fn mkdir(
        &mut self,
        _id: u32,
        _path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        Err(StatusCode::PermissionDenied.into())
    }

    async fn rmdir(&mut self, _id: u32, _path: String) -> Result<Status, Self::Error> {
        Err(StatusCode::PermissionDenied.into())
    }

    async fn rename(
        &mut self,
        _id: u32,
        _oldpath: String,
        _newpath: String,
    ) -> Result<Status, Self::Error> {
        Err(StatusCode::PermissionDenied.into())
    }
}

async fn finalize_upload(
    state: &AppState,
    user_id: &str,
    display_name: &str,
    upload: UploadState,
    file: &mut TokioFile,
) -> Result<()> {
    file.flush().await?;
    file.sync_all().await?;

    let size = upload.bytes_written;
    if size == 0 {
        cleanup_failed_upload(state, &upload).await;
        return Err(anyhow!("empty upload"));
    }

    let sha = hex::encode(upload.hasher.finalize());
    let mime = mime_guess::from_path(&upload.filename)
        .first_raw()
        .map(|s| s.to_string());

    let final_path = state
        .configuration
        .files
        .directory
        .join(format!("{}.bin", upload.reserved_id));

    fs::rename(&upload.tmp_path, &final_path)
        .await
        .with_context(|| "move upload into shared directory")?;

    let storage_path = format!("{}.bin", upload.reserved_id);
    let now = chrono::Utc::now().timestamp();

    sqlx::query(
        r#"
        UPDATE files
        SET size_bytes = ?, sha256 = ?, mime_type = ?, uploaded_at = ?, storage_path = ?
        WHERE id = ?
        "#,
    )
    .bind(size as i64)
    .bind(&sha)
    .bind(&mime)
    .bind(now)
    .bind(&storage_path)
    .bind(&upload.reserved_id)
    .execute(state.database.pool())
    .await?;

    let msg_uuid = Uuid::new_v4().to_string();
    let mut msg = state
        .database
        .insert_message(
            &msg_uuid,
            user_id,
            MessageType::FileUpload,
            Some(&upload.filename),
            now,
            Some(&upload.reserved_id),
        )
        .await?;
    msg.display_name = display_name.to_string();
    msg.file_size = Some(size as i64);
    msg.file_sha256 = Some(sha.clone());

    let _ = state.chat_events.send(ChatEvent::Message(msg));
    info!(
        user = %user_id,
        file = %upload.filename,
        size,
        sha256 = %sha,
        "upload completed"
    );
    Ok(())
}

async fn cleanup_failed_upload(state: &AppState, upload: &UploadState) {
    let _ = fs::remove_file(&upload.tmp_path).await;
    let _ = sqlx::query("DELETE FROM files WHERE id = ? AND sha256 = 'pending'")
        .bind(&upload.reserved_id)
        .execute(state.database.pool())
        .await;
}

impl Drop for SftpSession {
    fn drop(&mut self) {
        let leftovers: Vec<(String, PathBuf)> = self
            .handles
            .drain()
            .filter_map(|(_, h)| match h {
                OpenHandle::File {
                    upload: Some(u), ..
                } => Some((u.reserved_id.clone(), u.tmp_path.clone())),
                _ => None,
            })
            .collect();
        if leftovers.is_empty() {
            return;
        }
        let state = self.state.clone();
        tokio::spawn(async move {
            for (id, tmp) in leftovers {
                let _ = fs::remove_file(&tmp).await;
                let _ = sqlx::query("DELETE FROM files WHERE id = ? AND sha256 = 'pending'")
                    .bind(&id)
                    .execute(state.database.pool())
                    .await;
            }
        });
    }
}

pub async fn cleanup_temp_dir(tmp: &Path) -> Result<()> {
    if !tmp.exists() {
        fs::create_dir_all(tmp).await?;
        return Ok(());
    }
    let mut rd = fs::read_dir(tmp).await?;
    while let Some(entry) = rd.next_entry().await? {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("part") {
            let _ = fs::remove_file(&path).await;
        }
    }
    Ok(())
}
