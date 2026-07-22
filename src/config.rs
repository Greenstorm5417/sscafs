use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use russh::keys::{HashAlg, PublicKey};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct Configuration {
    pub server: ServerConfig,
    pub chat: ChatConfig,
    pub files: FilesConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
    pub users: Vec<UserConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub database: PathBuf,
    pub host_key: PathBuf,
    #[serde(default = "default_history_page_size")]
    pub history_page_size: u32,
}

fn default_history_page_size() -> u32 {
    100
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatConfig {
    #[serde(default = "default_room_name")]
    pub room_name: String,
    #[serde(default = "default_max_message_bytes")]
    pub maximum_message_bytes: usize,
    #[serde(default = "default_typing_timeout")]
    pub typing_timeout_seconds: u64,
    #[serde(default = "default_sftp_host")]
    pub sftp_host: String,
}

fn default_room_name() -> String {
    "Green Storm Chat".into()
}

fn default_max_message_bytes() -> usize {
    8000
}

fn default_typing_timeout() -> u64 {
    3
}

fn default_sftp_host() -> String {
    "chat.green-storm.site".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct FilesConfig {
    pub directory: PathBuf,
    pub temporary_directory: PathBuf,
    #[serde(default = "default_max_file_size")]
    pub maximum_file_size_bytes: u64,
    #[serde(default = "default_max_total_storage")]
    pub maximum_total_storage_bytes: u64,
}

fn default_max_file_size() -> u64 {
    262_144_000
}

fn default_max_total_storage() -> u64 {
    21_474_836_480
}

#[derive(Debug, Clone, Deserialize)]
pub struct LimitsConfig {
    #[serde(default = "default_max_message_bytes")]
    pub maximum_message_bytes: usize,
    #[serde(default = "default_messages_per_10s")]
    pub messages_per_10_seconds: u32,
    #[serde(default = "default_typing_per_sec")]
    pub typing_events_per_second: u32,
    #[serde(default = "default_sessions_per_user")]
    pub maximum_sessions_per_user: u32,
    #[serde(default = "default_sessions_per_ip")]
    pub maximum_sessions_per_ip: u32,
    #[serde(default = "default_concurrent_uploads")]
    pub maximum_concurrent_uploads_per_user: u32,
    #[serde(default = "default_auth_timeout")]
    #[allow(dead_code)]
    pub authentication_timeout_seconds: u64,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            maximum_message_bytes: default_max_message_bytes(),
            messages_per_10_seconds: default_messages_per_10s(),
            typing_events_per_second: default_typing_per_sec(),
            maximum_sessions_per_user: default_sessions_per_user(),
            maximum_sessions_per_ip: default_sessions_per_ip(),
            maximum_concurrent_uploads_per_user: default_concurrent_uploads(),
            authentication_timeout_seconds: default_auth_timeout(),
        }
    }
}

fn default_messages_per_10s() -> u32 {
    10
}
fn default_typing_per_sec() -> u32 {
    2
}
fn default_sessions_per_user() -> u32 {
    3
}
fn default_sessions_per_ip() -> u32 {
    10
}
fn default_concurrent_uploads() -> u32 {
    2
}
fn default_auth_timeout() -> u64 {
    20
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserConfig {
    pub username: String,
    pub display_name: String,
    pub public_key: String,
}

#[derive(Debug, Clone)]
pub struct AllowlistedUser {
    pub username: String,
    pub display_name: String,
    #[allow(dead_code)]
    pub fingerprint: String,
}

impl Configuration {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        let config: Self = toml::from_str(&raw).context("failed to parse configuration TOML")?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if self.users.is_empty() {
            bail!("configuration must declare at least one user");
        }

        let mut usernames = HashMap::new();
        let mut fingerprints = HashMap::new();

        for user in &self.users {
            if user.username.trim().is_empty() {
                bail!("username must not be empty");
            }
            if user.username == "files" {
                bail!("username 'files' is reserved for the SFTP interface");
            }
            if !is_safe_identifier(&user.username) {
                bail!("unsafe username: {}", user.username);
            }
            if user.display_name.trim().is_empty() {
                bail!("display_name must not be empty for {}", user.username);
            }
            if usernames.insert(user.username.clone(), ()).is_some() {
                bail!("duplicate username: {}", user.username);
            }

            let key = parse_public_key(&user.public_key)
                .with_context(|| format!("malformed public key for user {}", user.username))?;
            let fp = fingerprint_of(&key);
            if fingerprints.insert(fp.clone(), user.username.clone()).is_some() {
                bail!(
                    "duplicate public key fingerprint {} (user {})",
                    fp,
                    user.username
                );
            }
        }

        validate_storage_path(&self.files.directory, "files.directory")?;
        validate_storage_path(&self.files.temporary_directory, "files.temporary_directory")?;
        if let Some(parent) = self.server.database.parent() {
            if !parent.as_os_str().is_empty() {
                validate_storage_path(parent, "server.database parent")?;
            }
        }

        if !self.server.host_key.exists() {
            bail!(
                "host key missing: {} (generate with: ssh-keygen -t ed25519 -f {} -N \"\")",
                self.server.host_key.display(),
                self.server.host_key.display()
            );
        }

        Ok(())
    }

    pub fn allowlist(&self) -> Result<HashMap<String, AllowlistedUser>> {
        let mut map = HashMap::new();
        for user in &self.users {
            let key = parse_public_key(&user.public_key)?;
            let fingerprint = fingerprint_of(&key);
            map.insert(
                fingerprint.clone(),
                AllowlistedUser {
                    username: user.username.clone(),
                    display_name: user.display_name.clone(),
                    fingerprint,
                },
            );
        }
        Ok(map)
    }

    pub fn typing_timeout(&self) -> Duration {
        Duration::from_secs(self.chat.typing_timeout_seconds)
    }
}

pub fn parse_public_key(openssh: &str) -> Result<PublicKey> {
    let line = openssh.trim();
    // Accept "algo blob [comment]" lines
    PublicKey::from_openssh(line)
        .or_else(|_| {
            // Some keys include comments; try first two fields only
            let mut parts = line.split_whitespace();
            let algo = parts.next().context("missing key algorithm")?;
            let blob = parts.next().context("missing key blob")?;
            PublicKey::from_openssh(&format!("{algo} {blob}"))
                .map_err(|e| anyhow::anyhow!("{e}"))
        })
        .map_err(|e| anyhow::anyhow!("invalid public key: {e}"))
}

pub fn fingerprint_of(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

fn is_safe_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        && !s.contains("..")
}

fn validate_storage_path(path: &Path, label: &str) -> Result<()> {
    if path.as_os_str().is_empty() {
        bail!("{label} must not be empty");
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        bail!("{label} must not contain '..'");
    }
    Ok(())
}
