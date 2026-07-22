use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use russh::server::{Auth, Handler, Msg, Session};
use russh::{Channel, ChannelId};
use tracing::{info, warn};

use crate::chat::{run_chat_session, ChatOptions};
use crate::config::fingerprint_of;
use crate::sftp::SftpSession;
use crate::ssh::peer_string;
use crate::state::{AppState, SessionInfo, SessionKind};

#[derive(Clone)]
pub struct SshServer {
    pub state: Arc<AppState>,
}

impl russh::server::Server for SshServer {
    type Handler = SshHandler;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> Self::Handler {
        SshHandler {
            state: self.state.clone(),
            peer,
            channels: HashMap::new(),
            auth_user: None,
            ssh_username: None,
            interface: Interface::Unknown,
            pty: None,
            session_id: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Interface {
    Unknown,
    Chat,
    Files,
}

#[derive(Clone, Copy)]
struct PtySize {
    cols: u32,
    rows: u32,
}

pub struct SshHandler {
    state: Arc<AppState>,
    peer: Option<SocketAddr>,
    channels: HashMap<ChannelId, Channel<Msg>>,
    auth_user: Option<crate::config::AllowlistedUser>,
    ssh_username: Option<String>,
    interface: Interface,
    pty: Option<PtySize>,
    session_id: Option<u64>,
}

impl Handler for SshHandler {
    type Error = anyhow::Error;

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        warn!(peer = ?self.peer, "password authentication rejected");
        Ok(Auth::Reject {
            proceed_with_methods: None,
            partial_success: false,
        })
    }

    async fn auth_keyboard_interactive(
        &mut self,
        _user: &str,
        _submethods: &str,
        _response: Option<russh::server::Response<'_>>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Reject {
            proceed_with_methods: None,
            partial_success: false,
        })
    }

    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Reject {
            proceed_with_methods: None,
            partial_success: false,
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        public_key: &russh::keys::PublicKey,
    ) -> Result<Auth, Self::Error> {
        let peer_s = peer_string(self.peer);
        if let Some(ref peer) = peer_s {
            let max_ip = self.state.configuration.limits.maximum_sessions_per_ip;
            if self.state.sessions.count_ip_sessions(peer).await as u32 >= max_ip {
                warn!(peer = %peer, "sessions per IP limit");
                return Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                });
            }
        }

        let fp = fingerprint_of(public_key);
        match self.state.lookup_user(&fp) {
            Some(u) => {
                let max_user = self.state.configuration.limits.maximum_sessions_per_user;
                if self.state.sessions.count_user_sessions(&u.username).await as u32 >= max_user {
                    warn!(user = %u.username, fingerprint = %fp, "sessions per user limit");
                    return Ok(Auth::Reject {
                        proceed_with_methods: None,
                        partial_success: false,
                    });
                }

                let interface = if user == "files" {
                    Interface::Files
                } else {
                    Interface::Chat
                };

                info!(
                    user = %u.username,
                    fingerprint = %fp,
                    ssh_user = %user,
                    interface = ?interface,
                    peer = ?self.peer,
                    "authentication succeeded"
                );

                self.auth_user = Some(u.clone());
                self.ssh_username = Some(user.to_string());
                self.interface = interface;
                Ok(Auth::Accept)
            }
            None => {
                warn!(fingerprint = %fp, ssh_user = %user, peer = ?self.peer, "rejected key");
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.auth_user.is_none() {
            reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        _host_to_connect: &str,
        _port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
        Ok(())
    }

    async fn channel_open_direct_streamlocal(
        &mut self,
        _channel: Channel<Msg>,
        _socket_path: &str,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
        Ok(())
    }

    async fn channel_open_x11(
        &mut self,
        _channel: Channel<Msg>,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        _address: &str,
        _port: &mut u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        _address: &str,
        _port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }

    async fn agent_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        session.channel_failure(channel)?;
        Ok(false)
    }

    async fn x11_request(
        &mut self,
        channel: ChannelId,
        _single_connection: bool,
        _x11_auth_protocol: &str,
        _x11_auth_cookie: &str,
        _x11_screen_number: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.interface != Interface::Chat {
            session.channel_failure(channel)?;
            return Ok(());
        }
        self.pty = Some(PtySize {
            cols: col_width.max(20),
            rows: row_height.max(5),
        });
        session.channel_success(channel)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.pty = Some(PtySize {
            cols: col_width.max(20),
            rows: row_height.max(5),
        });
        // Forward to chat via ChannelMsg::WindowChange — russh delivers this to channel.wait()
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel_id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.interface != Interface::Chat {
            session.channel_failure(channel_id)?;
            return Ok(());
        }
        let Some(user) = self.auth_user.clone() else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        let Some(channel) = self.channels.remove(&channel_id) else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        session.channel_success(channel_id)?;

        let pty = self.pty.unwrap_or(PtySize {
            cols: 80,
            rows: 24,
        });
        let state = self.state.clone();
        let peer = peer_string(self.peer);
        let mouse = true; // optional mouse; users can disable with no-mouse clients

        tokio::spawn(async move {
            if let Err(e) = run_chat_session(
                state,
                channel,
                user.username,
                user.display_name,
                peer,
                ChatOptions {
                    cols: pty.cols as u16,
                    rows: pty.rows as u16,
                    mouse,
                },
            )
            .await
            {
                warn!(error = %e, "chat session error");
            }
        });
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        _data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // No arbitrary command execution
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" || self.interface != Interface::Files {
            warn!(subsystem = %name, interface = ?self.interface, "subsystem rejected");
            session.channel_failure(channel_id)?;
            return Ok(());
        }
        let Some(user) = self.auth_user.clone() else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        let Some(channel) = self.channels.remove(&channel_id) else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        session.channel_success(channel_id)?;

        let state = self.state.clone();
        let peer = peer_string(self.peer);
        let session_id = state
            .sessions
            .register(SessionInfo {
                session_id: 0,
                user_id: user.username.clone(),
                display_name: user.display_name.clone(),
                peer_addr: peer,
                kind: SessionKind::Sftp,
            })
            .await;
        self.session_id = Some(session_id);
        info!(user = %user.username, "sftp session started");

        tokio::spawn(async move {
            let sftp = SftpSession::new(state.clone(), user.username.clone(), user.display_name);
            russh_sftp::server::run(channel.into_stream(), sftp).await;
            state.sessions.unregister(session_id).await;
            info!(user = %user.username, "sftp session ended");
        });
        Ok(())
    }
}
