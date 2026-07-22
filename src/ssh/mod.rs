mod handler;

use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use russh::keys::{HashAlg, PrivateKey};
use russh::server::Server as _;
use russh::{MethodKind, MethodSet, Preferred};
use tokio::net::TcpListener;
use tracing::info;

use crate::state::AppState;

use self::handler::SshServer;

pub async fn run(state: Arc<AppState>) -> Result<()> {
    let host_key = PrivateKey::read_openssh_file(&state.configuration.server.host_key)
        .context("load SSH host key")?;

    // Prefer modern algorithms only
    let preferred = Preferred {
        kex: Cow::Borrowed(&[
            russh::kex::MLKEM768X25519_SHA256,
            russh::kex::CURVE25519,
            russh::kex::CURVE25519_PRE_RFC_8731,
        ]),
        key: Cow::Borrowed(&[russh::keys::Algorithm::Ed25519]),
        cipher: Cow::Borrowed(&[
            russh::cipher::CHACHA20_POLY1305,
            russh::cipher::AES_256_GCM,
        ]),
        mac: Cow::Borrowed(&[
            russh::mac::HMAC_SHA512_ETM,
            russh::mac::HMAC_SHA256_ETM,
            russh::mac::HMAC_SHA512,
            russh::mac::HMAC_SHA256,
        ]),
        compression: Cow::Borrowed(&[russh::compression::NONE]),
    };

    let mut methods = MethodSet::empty();
    methods.push(MethodKind::PublicKey);

    let config = russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(24 * 3600)),
        auth_rejection_time: Duration::from_secs(2),
        auth_rejection_time_initial: Some(Duration::from_secs(0)),
        keys: vec![host_key],
        preferred,
        methods,
        max_auth_attempts: 5,
        ..Default::default()
    };

    let listen = state.configuration.server.listen;
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("bind {listen}"))?;
    info!(%listen, "SSH listener ready");

    let mut server = SshServer { state };
    server
        .run_on_socket(Arc::new(config), &listener)
        .await
        .context("SSH server terminated")?;
    Ok(())
}

pub fn peer_string(addr: Option<SocketAddr>) -> Option<String> {
    addr.map(|a| a.ip().to_string())
}

#[allow(dead_code)]
pub fn fingerprint_key(key: &russh::keys::PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}
