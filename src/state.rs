use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, Mutex, RwLock};

use crate::config::{AllowlistedUser, Configuration};
use crate::db::Database;

#[derive(Debug, Clone)]
pub enum ChatEvent {
    Message(StoredMessage),
    Presence,
}

#[derive(Debug, Clone)]
pub struct StoredMessage {
    pub id: i64,
    #[allow(dead_code)]
    pub message_uuid: String,
    pub user_id: String,
    pub display_name: String,
    pub message_type: MessageType,
    pub content: Option<String>,
    pub created_at: i64,
    pub file_id: Option<String>,
    pub file_size: Option<i64>,
    pub file_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    Text,
    FileUpload,
    System,
}

impl MessageType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::FileUpload => "file_upload",
            Self::System => "system",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "file_upload" => Self::FileUpload,
            "system" => Self::System,
            _ => Self::Text,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TypingEvent {
    #[allow(dead_code)]
    pub user_id: String,
    #[allow(dead_code)]
    pub display_name: String,
    #[allow(dead_code)]
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: u64,
    pub user_id: String,
    #[allow(dead_code)]
    pub display_name: String,
    pub peer_addr: Option<String>,
    pub kind: SessionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Chat,
    Sftp,
}

#[derive(Default)]
pub struct SessionRegistry {
    sessions: RwLock<HashMap<u64, SessionInfo>>,
    next_id: AtomicU64,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(&self, mut info: SessionInfo) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        info.session_id = id;
        self.sessions.write().await.insert(id, info);
        id
    }

    pub async fn unregister(&self, id: u64) -> Option<SessionInfo> {
        self.sessions.write().await.remove(&id)
    }

    pub async fn online_user_count(&self) -> usize {
        let sessions = self.sessions.read().await;
        let mut users = HashSet::new();
        for s in sessions.values() {
            if s.kind == SessionKind::Chat {
                users.insert(s.user_id.clone());
            }
        }
        users.len()
    }

    pub async fn count_user_sessions(&self, user_id: &str) -> usize {
        self.sessions
            .read()
            .await
            .values()
            .filter(|s| s.user_id == user_id)
            .count()
    }

    pub async fn count_ip_sessions(&self, peer: &str) -> usize {
        self.sessions
            .read()
            .await
            .values()
            .filter(|s| s.peer_addr.as_deref() == Some(peer))
            .count()
    }
}

#[derive(Clone)]
pub struct TypingState {
    inner: Arc<Mutex<HashMap<String, Instant>>>,
}

impl TypingState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn set_typing(&self, user_id: &str) {
        self.inner
            .lock()
            .await
            .insert(user_id.to_string(), Instant::now());
    }

    pub async fn clear(&self, user_id: &str) {
        self.inner.lock().await.remove(user_id);
    }

    pub async fn active(&self, timeout: Duration) -> Vec<String> {
        let mut map = self.inner.lock().await;
        let now = Instant::now();
        map.retain(|_, t| now.duration_since(*t) < timeout);
        map.keys().cloned().collect()
    }
}

pub struct AppState {
    pub database: Database,
    pub chat_events: broadcast::Sender<ChatEvent>,
    pub typing_events: broadcast::Sender<TypingEvent>,
    pub sessions: SessionRegistry,
    pub typing: TypingState,
    pub configuration: Arc<Configuration>,
    pub allowlist: HashMap<String, AllowlistedUser>,
    pub upload_semaphores: Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
}

impl AppState {
    pub fn new(
        database: Database,
        configuration: Arc<Configuration>,
        allowlist: HashMap<String, AllowlistedUser>,
    ) -> Arc<Self> {
        let (chat_events, _) = broadcast::channel(512);
        let (typing_events, _) = broadcast::channel(256);
        Arc::new(Self {
            database,
            chat_events,
            typing_events,
            sessions: SessionRegistry::new(),
            typing: TypingState::new(),
            configuration,
            allowlist,
            upload_semaphores: Mutex::new(HashMap::new()),
        })
    }

    pub fn lookup_user(&self, fingerprint: &str) -> Option<&AllowlistedUser> {
        self.allowlist.get(fingerprint)
    }

    pub async fn upload_permit(&self, user_id: &str) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let limit = self
            .configuration
            .limits
            .maximum_concurrent_uploads_per_user
            .max(1) as usize;
        let mut map = self.upload_semaphores.lock().await;
        let sem = map
            .entry(user_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(limit)))
            .clone();
        drop(map);
        sem.try_acquire_owned().ok()
    }
}
