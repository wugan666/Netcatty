//! Per-terminal SSH diagnostics. Never serialize a transport event, prompt,
//! host label, credential, remote banner or an error's free-form text.
use crate::{ConnectionStage, SessionStatus, SshConnectConfig, TransportError, TransportEvent};
use chrono::{SecondsFormat, Utc};
use netcatty_domain::session_exit::SessionExit;
use serde_json::{Value, json};
use std::{
    future::Future,
    io::Write,
    path::{Path, PathBuf},
};
use tokio::sync::mpsc;

pub const FILE_NAME: &str = "netcatty-ssh.log";

pub fn path() -> PathBuf {
    crate::local_pty::netcatty_temp_dir().join(FILE_NAME)
}

pub fn size(path: &Path) -> u64 {
    path.symlink_metadata()
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len())
}

/// Above this size the older half of the log is dropped.
const MAX_BYTES: u64 = 5 * 1024 * 1024;
static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn append(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _writing = WRITING.lock();
    if size(path) + bytes.len() as u64 > MAX_BYTES {
        drop_older(path, MAX_BYTES / 2)?;
    }
    open(path, std::fs::OpenOptions::new().create(true).append(true))?.write_all(bytes)
}

fn drop_older(path: &Path, keep: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = open(path, std::fs::OpenOptions::new().read(true).write(true))?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(keep)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    // Start at a whole line.
    let start = tail.iter().position(|b| *b == b'\n').map_or(tail.len(), |i| i + 1);
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&tail[start..])
}

pub fn clear() -> std::io::Result<()> {
    let _writing = WRITING.lock();
    match std::fs::remove_file(path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn open(path: &Path, options: &mut std::fs::OpenOptions) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.nlink() != 1 {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        if metadata.mode() & 0o077 != 0 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}

#[derive(Clone)]
struct Sender {
    id: uuid::Uuid,
    tx: mpsc::Sender<String>,
}

impl Sender {
    fn record(&self, message: &'static str, mut fields: Value) {
        fields["sessionId"] = json!(self.id);
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        // Discard diagnostics on saturation instead of stalling SSH or input.
        let _ = self.tx.try_send(format!("[{now}] {message} {fields}\n"));
    }
}

tokio::task_local! { static ACTIVE: Sender; }

/// Captured by russh when creating each hop, before spawning the protocol task.
#[derive(Default)]
pub(super) struct Handshake(Option<(Sender, u32)>);

impl Handshake {
    pub(super) fn current(hop: u32) -> Self {
        Self(ACTIVE.try_with(|tx| (tx.clone(), hop)).ok())
    }

    pub(super) fn negotiated(&self, names: &russh::Names) {
        if let Some((log, hop)) = &self.0 {
            log.record(
                "handshake",
                json!({"hop":hop, "kex":names.kex.as_ref(),
                "cipher":names.client_cipher.as_ref(),"serverCipher":names.server_cipher.as_ref(),"serverHostKey":names.key.as_str(),
                "clientMac":names.client_mac.as_ref(), "serverMac":names.server_mac.as_ref()}),
            );
        }
    }

    pub(super) fn disconnected(&self, io_error: bool) {
        if let Some((log, hop)) = &self.0 {
            log.record(
                "transport disconnected",
                json!({"hop":hop,
                "reason": if io_error {"transport error"} else {"peer disconnected"}}),
            );
        }
    }
}

#[derive(Default)]
pub struct Session(Option<Sender>);

impl Session {
    pub fn start(enabled: bool, cfg: &SshConnectConfig, reuse: bool) -> Self {
        if !enabled && std::env::var_os("NETCATTY_SSH_DEBUG").as_deref() != Some("1".as_ref()) {
            return Self::default();
        }
        let dest = path();
        let (session, mut rx) = Self::channel(cfg, reuse);
        tokio::spawn(async move {
            while let Some(mut batch) = rx.recv().await {
                while batch.len() < 32768 {
                    let Ok(next) = rx.try_recv() else { break };
                    batch.push_str(&next);
                }
                let dest = dest.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let Ok(dir) = crate::local_pty::safe_netcatty_temp_dir() else {
                        return;
                    };
                    if dest == dir.join(FILE_NAME) {
                        let _ = append(&dest, batch.as_bytes());
                    }
                })
                .await;
            }
        });
        session
    }

    fn channel(cfg: &SshConnectConfig, reuse: bool) -> (Self, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel(128);
        let log = Sender {
            id: uuid::Uuid::new_v4(),
            tx,
        };
        // A pasted URL or proxy command may contain userinfo. Accept host literals only.
        let hostname = if cfg.hostname.len() <= 255
            && cfg
                .hostname
                .chars()
                .all(|c| c.is_alphanumeric() || ".-_:%[]".contains(c))
        {
            &cfg.hostname
        } else {
            "[redacted]"
        };
        log.record(
            "session starting",
            json!({"hostname":hostname, "port":cfg.port,
            "jumpHosts":cfg.jump_chain.len(),"reuseRequested":reuse, "proxy":cfg.proxy.is_some()}),
        );
        log.record(
            "Auth configuration",
            json!({"method":cfg.auth_method, "keys":cfg.keys.len(),
            "agent":cfg.use_ssh_agent,"mfa":cfg.requires_mfa,"legacy":cfg.legacy_algorithms}),
        );
        (Self(Some(log)), rx)
    }

    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        match &self.0 {
            Some(tx) => ACTIVE.scope(tx.clone(), future).await,
            None => future.await,
        }
    }

    pub fn event(&self, event: &TransportEvent) {
        let Some(log) = &self.0 else { return };
        match event {
            TransportEvent::ConnectionProgress(p) => {
                let method = if p.stage == ConnectionStage::AuthAttempt {
                    p.detail.as_deref().filter(|s| {
                        matches!(
                            *s,
                            "agent"
                                | "password"
                                | "publickey"
                                | "keyboard-interactive"
                                | "keyboard-interactive rejected"
                                | "password rejected"
                        )
                    })
                } else {
                    None
                };
                log.record(
                    "connection progress",
                    json!({"hop":p.hop,"total":p.total_hops,
                    "stage":p.stage,"method":method}),
                );
            }
            TransportEvent::Status(SessionStatus::Disconnected) => {
                log.record("disconnected", json!({}))
            }
            TransportEvent::Error(_) => log.record("shell error", json!({})),
            TransportEvent::Exited(exit) => {
                let reason = match exit {
                    SessionExit::Exited(_) => "exited",
                    SessionExit::IdleLogout(_) => "idle logout",
                    SessionExit::RemoteSignal(_) => "remote signal",
                    SessionExit::RemoteClosedWithoutStatus => "remote closed without status",
                    SessionExit::Unexpected => "unexpected disconnect",
                };
                log.record("shell exit", json!({"reason":reason,"code":exit.code()}));
            }
            _ => {}
        }
    }

    pub fn failed(&self, error: &TransportError) {
        let Some(log) = &self.0 else { return };
        let reason = match error {
            TransportError::Auth(_) => "authentication failed",
            TransportError::HostKeyRejected(_) => "host key rejected",
            TransportError::Timeout(_) => "timeout",
            TransportError::Cancelled => "cancelled",
            TransportError::Io(_) => "I/O error",
            TransportError::PermissionDenied(_) => "permission denied",
            TransportError::Connect(s) if s.contains("ECONNREFUSED") => "connection refused",
            TransportError::Connect(_) => "connection failed",
            TransportError::Unsupported(_) => "unsupported",
            _ => "protocol error",
        };
        log.record("connection error", json!({"reason":reason}));
    }

    pub fn closed(&self, cancelled: bool, lost: bool) {
        if let Some(log) = &self.0 {
            log.record(
                "connection closed",
                json!({"cancelled":cancelled,"networkLoss":lost}),
            );
        }
    }
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;
