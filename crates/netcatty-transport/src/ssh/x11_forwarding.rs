//! X11 forwarding display resolution, MIT-MAGIC-COOKIE-1 setup packet rewriting,
//! and incoming SSH `x11` channel bridging (`electron/bridges/x11Forwarding.cjs`).

use std::path::PathBuf;
use std::process::Command;

use russh::client::{ChannelOpenHandle, Msg};
use russh::{Channel, ChannelOpenFailure, ChannelStream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const X11_PORT_BASE: u16 = 6000;
pub const MIT_MAGIC_COOKIE_PROTOCOL: &str = "MIT-MAGIC-COOKIE-1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum X11DisplayTarget {
    UnixSocket(PathBuf),
    Tcp { host: String, port: u16 },
}

impl X11DisplayTarget {
    pub fn format_display_target(&self) -> String {
        match self {
            Self::UnixSocket(p) => p.to_string_lossy().into_owned(),
            Self::Tcp { host, port } => format!("{host}:{port}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X11Platform {
    MacOs,
    Linux,
    Windows,
}

impl X11Platform {
    pub fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }
}

/// Resolves an X11 `DISPLAY` target across `:N`, `:`, `unix:N`, explicit Unix
/// socket paths (`/tmp/...`), and TCP `host:N` (`11b2-225`).
pub fn resolve_x11_display_spec(
    spec: Option<&str>,
    env_display: Option<&str>,
    platform: X11Platform,
) -> X11DisplayTarget {
    let default_disp = if platform == X11Platform::Windows {
        "localhost:0"
    } else {
        ":0"
    };
    let chosen = spec
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| env_display.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or(default_disp);

    let raw = if chosen == ":" { ":0" } else { chosen };

    if raw.starts_with('/') {
        return X11DisplayTarget::UnixSocket(PathBuf::from(raw));
    }

    // Match `^(.*):(\d+)(?:\.(\d+))?$`
    let parsed = raw.rsplit_once(':').and_then(|(host_part, tail)| {
        let disp_str = tail.split('.').next()?;
        if disp_str.is_empty() || !disp_str.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let screen_ok = tail
            .split_once('.')
            .map(|(_, s)| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(true);
        if !screen_ok {
            return None;
        }
        let display: u32 = disp_str.parse().ok()?;
        Some((host_part, display))
    });

    let Some((host, display)) = parsed else {
        return if platform == X11Platform::Windows {
            X11DisplayTarget::Tcp {
                host: raw.to_string(),
                port: X11_PORT_BASE,
            }
        } else {
            X11DisplayTarget::UnixSocket(PathBuf::from(raw))
        };
    };

    let port = if display >= 100 {
        display.min(u32::from(u16::MAX)) as u16
    } else {
        X11_PORT_BASE.saturating_add(display as u16)
    };

    if host.eq_ignore_ascii_case("unix") && platform != X11Platform::Windows {
        return X11DisplayTarget::UnixSocket(PathBuf::from(format!("/tmp/.X11-unix/X{display}")));
    }

    if host.is_empty() {
        if platform == X11Platform::Windows {
            return X11DisplayTarget::Tcp {
                host: "localhost".to_string(),
                port,
            };
        }
        return X11DisplayTarget::UnixSocket(PathBuf::from(format!("/tmp/.X11-unix/X{display}")));
    }

    if host.starts_with('/') {
        return X11DisplayTarget::UnixSocket(PathBuf::from(host));
    }

    X11DisplayTarget::Tcp {
        host: host.to_string(),
        port,
    }
}

pub fn platform_hint(platform: X11Platform) -> &'static str {
    match platform {
        X11Platform::Windows => "Install and start VcXsrv or Xming, then try again.",
        X11Platform::MacOs => "Install and start XQuartz, then try again.",
        X11Platform::Linux => {
            "Check DISPLAY and make sure Xorg, Xwayland, or your X server is running."
        }
    }
}

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// Normalizes an X11 auth cookie from hex string (even-length `[0-9a-fA-F]+`) or raw bytes (`11b2-226`).
pub fn normalize_cookie_str(cookie: &str) -> Option<Vec<u8>> {
    let trimmed = cookie.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() % 2 == 0 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = Vec::with_capacity(trimmed.len() / 2);
        for chunk in trimmed.as_bytes().chunks_exact(2) {
            let s = std::str::from_utf8(chunk).ok()?;
            out.push(u8::from_str_radix(s, 16).ok()?);
        }
        return Some(out);
    }
    Some(trimmed.as_bytes().to_vec())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11AuthRewriteResult {
    pub buffer: Vec<u8>,
    pub complete: bool,
    pub rewritten: bool,
}

/// Largest initial setup packet worth waiting for. Names and cookies are tiny.
const MAX_X11_SETUP_PACKET: usize = 4096;

/// Checks the cookie of an X11 client's setup packet (little-endian `'l'` or
/// big-endian `'B'`) and swaps in the local one (`11b2-226`). The server was told
/// only the fake cookie, so a client without it is somebody else on that server.
/// `Err` closes the channel, as OpenSSH does. Without a local cookie the packet is
/// checked and forwarded with no authorization, which local X servers without
/// access control accept.
pub fn rewrite_x11_auth_setup_packet(
    buffer: &[u8],
    fake_cookie: &[u8],
    real_cookie: Option<&[u8]>,
) -> Result<X11AuthRewriteResult, &'static str> {
    let waiting = |buffer: &[u8]| X11AuthRewriteResult {
        buffer: buffer.to_vec(),
        complete: false,
        rewritten: false,
    };
    let little_endian = match buffer.first() {
        None => return Ok(waiting(buffer)),
        Some(0x6c) => true,  // 'l'
        Some(0x42) => false, // 'B'
        Some(_) => return Err("X11 setup packet has an unknown byte order"),
    };
    if buffer.len() < 12 {
        return Ok(waiting(buffer));
    }

    let read_u16 = |off: usize| -> usize {
        let pair = [buffer[off], buffer[off + 1]];
        if little_endian {
            u16::from_le_bytes(pair) as usize
        } else {
            u16::from_be_bytes(pair) as usize
        }
    };

    let protocol_len = read_u16(6);
    let data_len = read_u16(8);
    let protocol_start = 12usize;
    let data_start = protocol_start + pad4(protocol_len);
    let total_len = data_start + pad4(data_len);
    if total_len > MAX_X11_SETUP_PACKET {
        return Err("X11 setup packet is too large");
    }
    if buffer.len() < total_len {
        return Ok(waiting(buffer));
    }

    let protocol = &buffer[protocol_start..protocol_start + protocol_len];
    let cookie = &buffer[data_start..data_start + data_len];
    if fake_cookie.is_empty()
        || protocol != MIT_MAGIC_COOKIE_PROTOCOL.as_bytes()
        || aws_lc_rs::constant_time::verify_slices_are_equal(cookie, fake_cookie).is_err()
    {
        return Err("X11 client did not present the forwarded cookie");
    }

    let write_u16 = |value: usize| {
        let value = value as u16;
        if little_endian { value.to_le_bytes() } else { value.to_be_bytes() }
    };
    let real = real_cookie.unwrap_or_default();
    let protocol = if real.is_empty() { &[][..] } else { protocol };
    let mut next = buffer[..12].to_vec();
    next[6..8].copy_from_slice(&write_u16(protocol.len()));
    next[8..10].copy_from_slice(&write_u16(real.len()));
    next.extend_from_slice(protocol);
    next.resize(12 + pad4(protocol.len()), 0);
    next.extend_from_slice(real);
    next.resize(12 + pad4(protocol.len()) + pad4(real.len()), 0);
    next.extend_from_slice(&buffer[total_len..]);
    Ok(X11AuthRewriteResult {
        buffer: next,
        complete: true,
        rewritten: true,
    })
}

pub fn get_display_number(display: &str) -> Option<u32> {
    let trimmed = display.trim();
    let normalized = if trimmed.is_empty() || trimmed == ":" {
        ":0"
    } else {
        trimmed
    };
    if let Some((_, tail)) = normalized.rsplit_once(':') {
        if let Some(num_str) = tail.split('.').next() {
            if let Ok(n) = num_str.parse::<u32>() {
                return Some(if n >= u32::from(X11_PORT_BASE) {
                    n - u32::from(X11_PORT_BASE)
                } else {
                    n
                });
            }
        }
    }
    if let Some((_, tail)) = normalized.rsplit_once("/X") {
        if let Ok(n) = tail.parse::<u32>() {
            return Some(n);
        }
    }
    None
}

pub fn parse_xauth_cookie(output: &str, display: &str) -> Option<Vec<u8>> {
    let requested = get_display_number(display);
    for line in output.lines() {
        let mut tokens = line.split_whitespace();
        let Some(target) = tokens.next() else {
            continue;
        };
        let Some(proto) = tokens.next() else {
            continue;
        };
        let Some(hex_cookie) = tokens.next() else {
            continue;
        };
        if proto != MIT_MAGIC_COOKIE_PROTOCOL {
            continue;
        }
        if let Some(req) = requested {
            if get_display_number(target) != Some(req) {
                continue;
            }
        }
        if let Some(bytes) = normalize_cookie_str(hex_cookie) {
            return Some(bytes);
        }
    }
    None
}

pub fn read_local_x11_auth_cookie(display: Option<&str>, platform: X11Platform) -> Option<Vec<u8>> {
    let xauth_cmd = if platform == X11Platform::MacOs
        && std::path::Path::new("/opt/X11/bin/xauth").exists()
    {
        "/opt/X11/bin/xauth"
    } else {
        "xauth"
    };
    let env_disp = std::env::var("DISPLAY").ok();
    let disp = display
        .or(env_disp.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(":0");
    let normalized = if disp == ":" { ":0" } else { disp };
    let out = Command::new(xauth_cmd)
        .arg("list")
        .env("DISPLAY", normalized)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_xauth_cookie(&String::from_utf8_lossy(&out.stdout), normalized)
}

/// Active X11 forwarding state attached to an SSH connection (`11b2-229`).
#[derive(Debug, Clone)]
pub struct X11ForwardingSession {
    pub display: Option<String>,
    pub fake_cookie_hex: String,
    pub real_cookie: Option<Vec<u8>>,
    pub platform: X11Platform,
}

impl X11ForwardingSession {
    pub fn new(display: Option<String>, fake_cookie_hex: String) -> Self {
        let platform = X11Platform::current();
        let real_cookie = read_local_x11_auth_cookie(display.as_deref(), platform);
        Self {
            display,
            fake_cookie_hex,
            real_cookie,
            platform,
        }
    }

    pub fn resolve_target(&self) -> X11DisplayTarget {
        let env_disp = std::env::var("DISPLAY").ok();
        resolve_x11_display_spec(self.display.as_deref(), env_disp.as_deref(), self.platform)
    }
}

enum LocalX11Stream {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    Tcp(TcpStream),
}

async fn connect_local_x11(session: &X11ForwardingSession) -> Result<LocalX11Stream, String> {
    match session.resolve_target() {
        #[cfg(unix)]
        X11DisplayTarget::UnixSocket(path) => {
            let stream = tokio::net::UnixStream::connect(&path)
                .await
                .map_err(|e| {
                    format!(
                        "[X11] Could not connect to local X11 server at {}: {e}. {}",
                        path.display(),
                        platform_hint(session.platform)
                    )
                })?;
            Ok(LocalX11Stream::Unix(stream))
        }
        #[cfg(not(unix))]
        X11DisplayTarget::UnixSocket(path) => Err(format!(
            "[X11] Unix domain socket {} is unsupported on this platform. {}",
            path.display(),
            platform_hint(session.platform)
        )),
        X11DisplayTarget::Tcp { host, port } => {
            let stream = TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|e| {
                    format!(
                        "[X11] Could not connect to local X11 server at {host}:{port}: {e}. {}",
                        platform_hint(session.platform)
                    )
                })?;
            let _ = stream.set_nodelay(true);
            Ok(LocalX11Stream::Tcp(stream))
        }
    }
}

trait X11ChannelOpener {
    type Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin;

    async fn accept(self) -> Self::Stream;
    async fn reject(self, reason: ChannelOpenFailure);
}

struct RusshX11ChannelOpener {
    channel: Channel<Msg>,
    reply: ChannelOpenHandle,
}

impl X11ChannelOpener for RusshX11ChannelOpener {
    type Stream = ChannelStream<Msg>;

    async fn accept(self) -> Self::Stream {
        self.reply.accept().await;
        self.channel.into_stream()
    }

    async fn reject(self, reason: ChannelOpenFailure) {
        self.reply.reject(reason).await;
    }
}

async fn bridge_x11_with_opener<O: X11ChannelOpener>(
    opener: O,
    session: X11ForwardingSession,
) -> Result<(), String> {
    let local = match connect_local_x11(&session).await {
        Ok(stream) => stream,
        Err(err) => {
            opener.reject(ChannelOpenFailure::ConnectFailed).await;
            return Err(err);
        }
    };

    let remote = opener.accept().await;
    let fake_cookie = normalize_cookie_str(&session.fake_cookie_hex);
    let real_cookie = session.real_cookie;

    match local {
        #[cfg(unix)]
        LocalX11Stream::Unix(stream) => {
            pump_x11_streams(remote, stream, fake_cookie, real_cookie, true).await
        }
        LocalX11Stream::Tcp(stream) => {
            pump_x11_streams(remote, stream, fake_cookie, real_cookie, false).await
        }
    }
}

/// Connects to the local X11 display socket before accepting the incoming SSH
/// `x11` channel (rejecting with `ConnectFailed` if unreachable), then bridges
/// traffic while rewriting the fake X11 cookie in the initial setup packet to
/// the local `xauth` cookie (`11b2-229`).
pub async fn bridge_x11_channel(
    channel: Channel<Msg>,
    reply: ChannelOpenHandle,
    session: X11ForwardingSession,
) -> Result<(), String> {
    bridge_x11_with_opener(RusshX11ChannelOpener { channel, reply }, session).await
}

async fn pump_x11_streams<C, L>(
    mut remote: C,
    mut local: L,
    fake_cookie: Option<Vec<u8>>,
    real_cookie: Option<Vec<u8>>,
    use_fd_guard: bool,
) -> Result<(), String>
where
    C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    L: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut fd_guard = use_fd_guard.then(|| super::x11_fd_guard::create_x11_fd_guard(None));

    // Check and rewrite the initial X11 setup packet before anything reaches the
    // local X server. Returning drops both streams, which closes the channel.
    let fake_cookie = fake_cookie.unwrap_or_default();
    let mut pending = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = remote
            .read(&mut buf)
            .await
            .map_err(|e| format!("X11 remote read error: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&buf[..n]);
        let res = match rewrite_x11_auth_setup_packet(&pending, &fake_cookie, real_cookie.as_deref()) {
            Ok(res) => res,
            Err(reason) => {
                let _ = remote.shutdown().await;
                return Err(reason.to_owned());
            }
        };
        if res.complete {
            if let Some((tracker, _)) = fd_guard.as_mut() {
                tracker.observe(&res.buffer);
            }
            local
                .write_all(&res.buffer)
                .await
                .map_err(|e| format!("X11 local write error: {e}"))?;
            break;
        }
    }

    if let Some((mut tracker, mut reply_filter)) = fd_guard {
        let (mut remote_r, mut remote_w) = tokio::io::split(remote);
        let (mut local_r, mut local_w) = tokio::io::split(local);

        let c2s = async {
            let mut buf = [0u8; 8192];
            loop {
                match remote_r.read(&mut buf).await {
                    Ok(0) => {
                        let _ = local_w.shutdown().await;
                        break;
                    }
                    Ok(n) => {
                        tracker.observe(&buf[..n]);
                        if local_w.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        };

        let s2c = async {
            let mut buf = [0u8; 8192];
            loop {
                match local_r.read(&mut buf).await {
                    Ok(0) => {
                        let tail = reply_filter.flush();
                        if !tail.is_empty() {
                            let _ = remote_w.write_all(&tail).await;
                        }
                        let _ = remote_w.shutdown().await;
                        break;
                    }
                    Ok(n) => {
                        let filtered = reply_filter.filter(&buf[..n]);
                        if !filtered.is_empty() && remote_w.write_all(&filtered).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        };

        let _ = tokio::join!(c2s, s2c);
    } else {
        let _ = tokio::io::copy_bidirectional(&mut remote, &mut local).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_x11_setup_packet(little_endian: bool, proto: &str, cookie: &[u8]) -> Vec<u8> {
        let mut pkt = vec![0u8; 12];
        pkt[0] = if little_endian { b'l' } else { b'B' };
        let plen = (proto.len() as u16).to_ne_bytes();
        let dlen = (cookie.len() as u16).to_ne_bytes();
        let (p_bytes, d_bytes) = if little_endian {
            ((proto.len() as u16).to_le_bytes(), (cookie.len() as u16).to_le_bytes())
        } else {
            ((proto.len() as u16).to_be_bytes(), (cookie.len() as u16).to_be_bytes())
        };
        let _ = (plen, dlen);
        pkt[6..8].copy_from_slice(&p_bytes);
        pkt[8..10].copy_from_slice(&d_bytes);
        pkt.extend_from_slice(proto.as_bytes());
        while pkt.len() < 12 + pad4(proto.len()) {
            pkt.push(0);
        }
        pkt.extend_from_slice(cookie);
        while pkt.len() < 12 + pad4(proto.len()) + pad4(cookie.len()) {
            pkt.push(0);
        }
        pkt
    }

    #[test]
    fn resolves_x11_display_specs_across_unix_tcp_and_platforms() {
        assert_eq!(
            resolve_x11_display_spec(Some(":0"), None, X11Platform::Linux),
            X11DisplayTarget::UnixSocket(PathBuf::from("/tmp/.X11-unix/X0"))
        );
        assert_eq!(
            resolve_x11_display_spec(Some(":"), None, X11Platform::MacOs),
            X11DisplayTarget::UnixSocket(PathBuf::from("/tmp/.X11-unix/X0"))
        );
        assert_eq!(
            resolve_x11_display_spec(Some("unix:2.0"), None, X11Platform::Linux),
            X11DisplayTarget::UnixSocket(PathBuf::from("/tmp/.X11-unix/X2"))
        );
        assert_eq!(
            resolve_x11_display_spec(
                Some("/private/tmp/com.apple.launchd.abc/org.xquartz:0"),
                None,
                X11Platform::MacOs
            ),
            X11DisplayTarget::UnixSocket(PathBuf::from(
                "/private/tmp/com.apple.launchd.abc/org.xquartz:0"
            ))
        );
        assert_eq!(
            resolve_x11_display_spec(Some("127.0.0.1:10.0"), None, X11Platform::Linux),
            X11DisplayTarget::Tcp {
                host: "127.0.0.1".into(),
                port: 6010
            }
        );
        assert_eq!(
            resolve_x11_display_spec(Some(":0"), None, X11Platform::Windows),
            X11DisplayTarget::Tcp {
                host: "localhost".into(),
                port: 6000
            }
        );
    }

    #[test]
    fn rewrites_x11_auth_setup_packet_for_little_and_big_endian() {
        let fake = normalize_cookie_str("11223344556677889900aabbccddeeff").unwrap();
        let real = normalize_cookie_str("ffeeddccbbaa00998877665544332211").unwrap();

        for le in [true, false] {
            let mut pkt = build_x11_setup_packet(le, MIT_MAGIC_COOKIE_PROTOCOL, &fake);
            pkt.extend_from_slice(b"EXTRA");

            // Partial buffer reports complete=false
            let partial = rewrite_x11_auth_setup_packet(&pkt[..15], &fake, Some(&real)).unwrap();
            assert!(!partial.complete);
            assert!(!partial.rewritten);

            // Full packet rewrites fake -> real and preserves trailing bytes
            let rewritten = rewrite_x11_auth_setup_packet(&pkt, &fake, Some(&real)).unwrap();
            assert!(rewritten.complete);
            assert!(rewritten.rewritten);
            let mut expected = build_x11_setup_packet(le, MIT_MAGIC_COOKIE_PROTOCOL, &real);
            expected.extend_from_slice(b"EXTRA");
            assert_eq!(rewritten.buffer, expected);

            // Without a local cookie the client still has to know the forwarded one.
            let open = rewrite_x11_auth_setup_packet(&pkt, &fake, None).unwrap();
            let mut expected = build_x11_setup_packet(le, "", &[]);
            expected.extend_from_slice(b"EXTRA");
            assert_eq!(open.buffer, expected);

            let wrong = normalize_cookie_str("00000000000000000000000000000000").unwrap();
            for real in [Some(real.as_slice()), None] {
                assert!(rewrite_x11_auth_setup_packet(&pkt, &wrong, real).is_err());
                assert!(rewrite_x11_auth_setup_packet(&pkt, &[], real).is_err());
                for (protocol, cookie) in [("", &[][..]), ("XDM-AUTHORIZATION-1", &fake[..])] {
                    let other = build_x11_setup_packet(le, protocol, cookie);
                    assert!(rewrite_x11_auth_setup_packet(&other, &fake, real).is_err());
                }
            }
        }
        assert!(rewrite_x11_auth_setup_packet(b"GET / HTTP/1.1", &fake, None).is_err());
        let huge = [b'l', 0, 11, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0, 0];
        assert!(rewrite_x11_auth_setup_packet(&huge, &fake, None).is_err());
    }

    #[tokio::test]
    async fn a_client_without_the_cookie_never_reaches_the_local_display() {
        let fake = normalize_cookie_str("11223344556677889900aabbccddeeff").unwrap();
        for real in [None, Some(vec![7u8; 16])] {
            let (mut remote_peer, remote_side) = tokio::io::duplex(1024);
            let (local_side, mut local_peer) = tokio::io::duplex(1024);
            let pump = tokio::spawn(pump_x11_streams(
                remote_side, local_side, Some(fake.clone()), real, false,
            ));
            remote_peer.write_all(&build_x11_setup_packet(true, "", &[])).await.unwrap();
            let mut received = Vec::new();
            local_peer.read_to_end(&mut received).await.unwrap();
            assert!(received.is_empty());
            assert!(pump.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn pump_x11_streams_rewrites_split_setup_packet_over_duplex() {
        let fake = normalize_cookie_str("11223344556677889900aabbccddeeff").unwrap();
        let real = normalize_cookie_str("ffeeddccbbaa00998877665544332211").unwrap();
        let pkt = build_x11_setup_packet(true, MIT_MAGIC_COOKIE_PROTOCOL, &fake);
        let expected = build_x11_setup_packet(true, MIT_MAGIC_COOKIE_PROTOCOL, &real);

        let (mut remote_peer, remote_side) = tokio::io::duplex(1024);
        let (local_side, mut local_peer) = tokio::io::duplex(1024);

        let pump = tokio::spawn(pump_x11_streams(
            remote_side,
            local_side,
            Some(fake),
            Some(real),
            false,
        ));

        // Send split across two writes
        remote_peer.write_all(&pkt[..14]).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        remote_peer.write_all(&pkt[14..]).await.unwrap();
        remote_peer.shutdown().await.unwrap();

        let mut received = Vec::new();
        local_peer.read_to_end(&mut received).await.unwrap();
        local_peer.shutdown().await.unwrap();
        pump.await.unwrap().unwrap();

        assert_eq!(received, expected);
    }

    #[test]
    fn parses_xauth_cookie_for_matching_display() {
        let out = "host/unix:1  MIT-MAGIC-COOKIE-1  0102030405060708090a0b0c0d0e0f10\n\
                   host/unix:0  MIT-MAGIC-COOKIE-1  aabbccddeeff00112233445566778899\n";
        let cookie = parse_xauth_cookie(out, ":0").unwrap();
        assert_eq!(
            cookie,
            normalize_cookie_str("aabbccddeeff00112233445566778899").unwrap()
        );
    }

    struct TestX11Opener {
        stream: Option<tokio::io::DuplexStream>,
        accepted: std::sync::Arc<std::sync::atomic::AtomicBool>,
        rejected: std::sync::Arc<std::sync::Mutex<Option<ChannelOpenFailure>>>,
    }

    impl TestX11Opener {
        fn new(
            stream: Option<tokio::io::DuplexStream>,
        ) -> (
            Self,
            std::sync::Arc<std::sync::atomic::AtomicBool>,
            std::sync::Arc<std::sync::Mutex<Option<ChannelOpenFailure>>>,
        ) {
            let accepted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let rejected = std::sync::Arc::new(std::sync::Mutex::new(None));
            (
                Self {
                    stream,
                    accepted: accepted.clone(),
                    rejected: rejected.clone(),
                },
                accepted,
                rejected,
            )
        }
    }

    impl X11ChannelOpener for TestX11Opener {
        type Stream = tokio::io::DuplexStream;

        async fn accept(self) -> Self::Stream {
            self.accepted
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.stream.expect("test stream must be provided on accept")
        }

        async fn reject(self, reason: ChannelOpenFailure) {
            *self.rejected.lock().unwrap() = Some(reason);
        }
    }

    #[tokio::test]
    async fn bridge_x11_rejects_when_local_tcp_server_unreachable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let (opener, accepted, rejected) = TestX11Opener::new(None);
        let session = X11ForwardingSession {
            display: Some(format!("127.0.0.1:{port}")),
            fake_cookie_hex: String::new(),
            real_cookie: None,
            platform: X11Platform::Windows,
        };

        let err = bridge_x11_with_opener(opener, session).await.unwrap_err();
        assert!(
            err.contains(&format!(
                "[X11] Could not connect to local X11 server at 127.0.0.1:{port}:"
            )),
            "unexpected error: {err}"
        );
        assert!(!accepted.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            *rejected.lock().unwrap(),
            Some(ChannelOpenFailure::ConnectFailed)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bridge_x11_rejects_when_unix_socket_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-X0");

        let (opener, accepted, rejected) = TestX11Opener::new(None);
        let session = X11ForwardingSession {
            display: Some(missing.to_string_lossy().into_owned()),
            fake_cookie_hex: String::new(),
            real_cookie: None,
            platform: X11Platform::Linux,
        };

        let err = bridge_x11_with_opener(opener, session).await.unwrap_err();
        assert!(
            err.contains(&format!(
                "[X11] Could not connect to local X11 server at {}:",
                missing.display()
            )),
            "unexpected error: {err}"
        );
        assert!(!accepted.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            *rejected.lock().unwrap(),
            Some(ChannelOpenFailure::ConnectFailed)
        );
    }

    #[tokio::test]
    async fn bridge_x11_accepts_and_bridges_when_local_server_reachable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            sock.read_to_end(&mut req).await.unwrap();
            sock.write_all(b"pong").await.unwrap();
            sock.shutdown().await.unwrap();
            req
        });

        let (mut remote_peer, remote_side) = tokio::io::duplex(1024);
        let (opener, accepted, rejected) = TestX11Opener::new(Some(remote_side));
        let session = X11ForwardingSession {
            display: Some(format!("127.0.0.1:{port}")),
            fake_cookie_hex: "11223344556677889900aabbccddeeff".into(),
            real_cookie: None,
            platform: X11Platform::Windows,
        };
        let fake = normalize_cookie_str(&session.fake_cookie_hex).unwrap();

        let bridge = tokio::spawn(bridge_x11_with_opener(opener, session));

        let mut setup = build_x11_setup_packet(true, MIT_MAGIC_COOKIE_PROTOCOL, &fake);
        setup.extend_from_slice(b"ping");
        remote_peer.write_all(&setup).await.unwrap();
        remote_peer.shutdown().await.unwrap();

        let mut reply = Vec::new();
        remote_peer.read_to_end(&mut reply).await.unwrap();

        bridge.await.unwrap().unwrap();
        let received_by_server = server.await.unwrap();

        let mut expected = build_x11_setup_packet(true, "", &[]);
        expected.extend_from_slice(b"ping");
        assert_eq!(received_by_server, expected);
        assert_eq!(reply, b"pong");
        assert!(accepted.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(*rejected.lock().unwrap(), None);
    }
}
