use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::Rng;
use remo_crypto::{
    build_server_config, cert_fingerprint_hex, cert_fingerprint_sha256, derive_sas_pin,
    export_tls_keying_material_server, DeviceIdentity, PacketCipher, PeerStore, TlsTrustMode,
    TrustedPeer,
};
use remo_proto::codec::{negotiate_codec, HostCapabilities, StreamConfig, VideoCodec};
use remo_proto::control::{read_control_frame, write_control_frame, ControlMessage, FileOffer};
use remo_proto::input::{FeedbackEvent, InputEvent, InputPacket};
use remo_proto::udp::{ChannelType, UdpHeader};
use remo_proto::PROTOCOL_VERSION;
use remo_transport::{
    read_file_stream_header, receive_file_stream_body, InputWatchdog, LossEstimator,
};
#[cfg(windows)]
use remo_transport::VideoPacketizer;
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, watch, Mutex, Notify, RwLock, Semaphore};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tracing::{error, info, warn};

use crate::capture::enumerate_displays;
use crate::companion;
use crate::config::HostConfig;
use crate::input::{send_input, vigem};
use crate::tray;

const MAX_CONTROL_CONNECTIONS: usize = 16;
const MAX_UNPAIRED_CONNECTIONS: usize = 4;
const MAX_FILE_CONNECTIONS: usize = 8;
const MAX_PENDING_FILES: usize = 32;
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const FILE_HEADER_TIMEOUT: Duration = Duration::from_secs(20);
const FILE_BODY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const FILE_OFFER_TTL: Duration = Duration::from_secs(5 * 60);
const PAIR_REJECT_COOLDOWN: Duration = Duration::from_secs(5);
const MAX_CLIPBOARD_BYTES: usize = 128 * 1024;

#[cfg(windows)]
fn pace_for(dur: Duration) {
    crate::sleep_high_res(dur);
}

#[cfg(windows)]
const UDP_SOCKET_BUF_BYTES: i32 = 4 * 1024 * 1024;

#[cfg(windows)]
fn configure_udp_buffers(sock: &std::net::UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF};

    let s = SOCKET(sock.as_raw_socket() as usize);
    let val = UDP_SOCKET_BUF_BYTES.to_ne_bytes();
    unsafe {
        let _ = setsockopt(s, SOL_SOCKET, SO_SNDBUF, Some(&val));
        let _ = setsockopt(s, SOL_SOCKET, SO_RCVBUF, Some(&val));
    }
}

#[cfg(windows)]
fn ensure_wsa_initialized() {
    static WSA_INIT: std::sync::Once = std::sync::Once::new();
    WSA_INIT.call_once(|| unsafe {
        let mut wsa = windows::Win32::Networking::WinSock::WSADATA::default();
        let _ = windows::Win32::Networking::WinSock::WSAStartup(0x0202, &mut wsa);
    });
}

#[cfg(windows)]
fn bind_dual_stack_tcp(port: u16) -> std::io::Result<TcpListener> {
    use std::net::{Ipv6Addr, SocketAddrV6};
    use std::os::windows::io::FromRawSocket;
    use windows::Win32::Networking::WinSock::{
        bind, listen, setsockopt, socket, AF_INET6, IN6_ADDR, IN6_ADDR_0, IPPROTO_IPV6,
        IPPROTO_TCP, IPV6_V6ONLY, SOCKADDR, SOCKADDR_IN6, SOCKADDR_IN6_0, SOCK_STREAM, SOMAXCONN,
    };

    let try_v6 = || -> std::io::Result<std::net::TcpListener> {
        ensure_wsa_initialized();
        unsafe {
            let s = socket(AF_INET6.0 as i32, SOCK_STREAM, IPPROTO_TCP.0)
                .map_err(|_| std::io::Error::last_os_error())?;
            let std_listener = std::net::TcpListener::from_raw_socket(s.0 as u64);
            let off: i32 = 0;
            if setsockopt(s, IPPROTO_IPV6.0, IPV6_V6ONLY, Some(&off.to_ne_bytes())) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let addr = SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0);
            let sa = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: addr.port().to_be(),
                sin6_flowinfo: 0,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: addr.ip().octets(),
                    },
                },
                Anonymous: SOCKADDR_IN6_0 { sin6_scope_id: 0 },
            };
            if bind(
                s,
                &sa as *const SOCKADDR_IN6 as *const SOCKADDR,
                std::mem::size_of::<SOCKADDR_IN6>() as i32,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if listen(s, SOMAXCONN as i32) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            std_listener.set_nonblocking(true)?;
            Ok(std_listener)
        }
    };

    match try_v6().and_then(TcpListener::from_std) {
        Ok(l) => Ok(l),
        Err(err) => {
            warn!(error = %err, port, "dual-stack IPv6 TCP bind failed; falling back to IPv4");
            let std_l = std::net::TcpListener::bind(("0.0.0.0", port))?;
            std_l.set_nonblocking(true)?;
            TcpListener::from_std(std_l)
        }
    }
}

#[cfg(windows)]
fn bind_dual_stack_udp_pair(port: u16) -> std::io::Result<(UdpSocket, Arc<std::net::UdpSocket>)> {
    use std::net::{Ipv6Addr, SocketAddrV6};
    use std::os::windows::io::FromRawSocket;
    use windows::Win32::Networking::WinSock::{
        bind, setsockopt, socket, AF_INET6, IN6_ADDR, IN6_ADDR_0, IPPROTO_IPV6, IPPROTO_UDP,
        IPV6_V6ONLY, SOCKADDR, SOCKADDR_IN6, SOCKADDR_IN6_0, SOCK_DGRAM,
    };

    let try_v6 = || -> std::io::Result<std::net::UdpSocket> {
        ensure_wsa_initialized();
        unsafe {
            let s = socket(AF_INET6.0 as i32, SOCK_DGRAM, IPPROTO_UDP.0)
                .map_err(|_| std::io::Error::last_os_error())?;
            let std_sock = std::net::UdpSocket::from_raw_socket(s.0 as u64);
            let off: i32 = 0;
            if setsockopt(s, IPPROTO_IPV6.0, IPV6_V6ONLY, Some(&off.to_ne_bytes())) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let addr = SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0);
            let sa = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: addr.port().to_be(),
                sin6_flowinfo: 0,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: addr.ip().octets(),
                    },
                },
                Anonymous: SOCKADDR_IN6_0 { sin6_scope_id: 0 },
            };
            if bind(
                s,
                &sa as *const SOCKADDR_IN6 as *const SOCKADDR,
                std::mem::size_of::<SOCKADDR_IN6>() as i32,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            configure_udp_buffers(&std_sock);
            std_sock.set_nonblocking(true)?;
            Ok(std_sock)
        }
    };

    let std_sock = match try_v6() {
        Ok(u) => u,
        Err(err) => {
            warn!(error = %err, port, "dual-stack IPv6 UDP bind failed; falling back to IPv4");
            let std_u = std::net::UdpSocket::bind(("0.0.0.0", port))?;
            configure_udp_buffers(&std_u);
            std_u.set_nonblocking(true)?;
            std_u
        }
    };
    let tx_clone = Arc::new(std_sock.try_clone()?);
    let tokio_sock = UdpSocket::from_std(std_sock)?;
    Ok((tokio_sock, tx_clone))
}

#[cfg(all(test, windows))]
fn bind_dual_stack_udp(port: u16) -> std::io::Result<UdpSocket> {
    bind_dual_stack_udp_pair(port).map(|(rx, _)| rx)
}

#[cfg(not(windows))]
fn bind_dual_stack_tcp(port: u16) -> std::io::Result<TcpListener> {
    let std_l = std::net::TcpListener::bind(("::", port))
        .or_else(|_| std::net::TcpListener::bind(("0.0.0.0", port)))?;
    std_l.set_nonblocking(true)?;
    TcpListener::from_std(std_l)
}

#[cfg(not(windows))]
fn bind_dual_stack_udp_pair(port: u16) -> std::io::Result<(UdpSocket, Arc<std::net::UdpSocket>)> {
    let std_u = std::net::UdpSocket::bind(("::", port))
        .or_else(|_| std::net::UdpSocket::bind(("0.0.0.0", port)))?;
    std_u.set_nonblocking(true)?;
    let tx_clone = Arc::new(std_u.try_clone()?);
    Ok((UdpSocket::from_std(std_u)?, tx_clone))
}

#[cfg(all(test, not(windows)))]
fn bind_dual_stack_udp(port: u16) -> std::io::Result<UdpSocket> {
    bind_dual_stack_udp_pair(port).map(|(rx, _)| rx)
}

#[cfg(test)]
type PairingPromptFn =
    dyn Fn(&str, &str, &Arc<tray::PairingPromptCancel>) -> bool + Send + Sync;

struct PendingFileTransfer {
    owner_conn_id: u64,
    peer_fp: [u8; 32],
    offer: FileOffer,
    token: [u8; 16],
    created_at: Instant,
    ctl_tx: mpsc::Sender<ControlMessage>,
}

pub struct HostState {
    pub config: RwLock<HostConfig>,
    pub identity: DeviceIdentity,
    pub peers: Mutex<PeerStore>,
    pairing_tls_cache: Mutex<Option<Arc<rustls::ServerConfig>>>,
    file_tls_cache: Mutex<Option<(u64, Arc<rustls::ServerConfig>)>>,
    peers_version: AtomicU64,
    pub hw_encoders: Vec<VideoCodec>,
    pub has_gamepad_driver: bool,
    pending_files: Mutex<HashMap<[u8; 16], PendingFileTransfer>>,
    session_lifecycle: Mutex<()>,
    active_session: Mutex<Option<ActiveSessionHandle>>,
    next_conn_id: AtomicU64,
    unpaired_limit: Arc<Semaphore>,
    pairing_in_progress: Arc<AtomicBool>,
    pair_reject_cooldown: Mutex<HashMap<IpAddr, Instant>>,
    pub shutdown_flag: Arc<AtomicBool>,
    pub shutdown: Arc<Notify>,
    #[cfg(test)]
    pairing_prompt_override: Option<Arc<PairingPromptFn>>,
}

struct ActiveSessionHandle {
    owner_conn_id: u64,
    owner_peer_fp: [u8; 32],
    stop_flag: Arc<AtomicBool>,
    stop_tx: watch::Sender<bool>,
    force_idr: Arc<AtomicBool>,
    target_bitrate_kbps: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    target_fec_pct: Arc<AtomicU32>,
    udp_rx_task: Option<JoinHandle<()>>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    audio_thread: Option<std::thread::JoinHandle<()>>,
}

impl HostState {
    pub fn new(
        config: HostConfig,
        identity: DeviceIdentity,
        peers: PeerStore,
        hw_encoders: Vec<VideoCodec>,
        has_gamepad_driver: bool,
        shutdown_flag: Arc<AtomicBool>,
        shutdown: Arc<Notify>,
    ) -> Self {
        Self {
            config: RwLock::new(config),
            identity,
            peers: Mutex::new(peers),
            pairing_tls_cache: Mutex::new(None),
            file_tls_cache: Mutex::new(None),
            peers_version: AtomicU64::new(1),
            hw_encoders,
            has_gamepad_driver,
            pending_files: Mutex::new(HashMap::new()),
            session_lifecycle: Mutex::new(()),
            active_session: Mutex::new(None),
            next_conn_id: AtomicU64::new(1),
            unpaired_limit: Arc::new(Semaphore::new(MAX_UNPAIRED_CONNECTIONS)),
            pairing_in_progress: Arc::new(AtomicBool::new(false)),
            pair_reject_cooldown: Mutex::new(HashMap::new()),
            shutdown_flag,
            shutdown,
            #[cfg(test)]
            pairing_prompt_override: None,
        }
    }

    pub fn request_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        self.shutdown.notify_waiters();
    }

    async fn wait_shutdown(&self) {
        loop {
            if self.shutdown_flag.load(Ordering::SeqCst) {
                return;
            }
            let fut = self.shutdown.notified();
            if self.shutdown_flag.load(Ordering::SeqCst) {
                return;
            }
            fut.await;
        }
    }

    async fn pairing_server_config(&self) -> Result<Arc<rustls::ServerConfig>, rustls::Error> {
        let mut cache = self.pairing_tls_cache.lock().await;
        if let Some(cfg) = cache.as_ref() {
            return Ok(cfg.clone());
        }
        let cfg = build_server_config(&self.identity, TlsTrustMode::PairingTofu)?;
        *cache = Some(cfg.clone());
        Ok(cfg)
    }

    async fn file_server_config(&self) -> Option<Arc<rustls::ServerConfig>> {
        let ver = self.peers_version.load(Ordering::SeqCst);
        if let Some((cached_ver, cfg)) = self.file_tls_cache.lock().await.as_ref() {
            if *cached_ver == ver {
                return Some(cfg.clone());
            }
        }
        let trusted = self.peers.lock().await.trusted_fingerprints();
        if trusted.is_empty() {
            return None;
        }
        let cfg = build_server_config(&self.identity, TlsTrustMode::Pinned(trusted)).ok()?;
        *self.file_tls_cache.lock().await = Some((ver, cfg.clone()));
        Some(cfg)
    }

    pub fn capabilities(&self, cfg: &HostConfig) -> HostCapabilities {
        HostCapabilities {
            device_id: cfg.device_id.clone(),
            device_name: cfg.device_name.clone(),
            protocol_version: PROTOCOL_VERSION,
            hw_encoders: self.hw_encoders.clone(),
            has_audio: cfg!(windows),
            has_gamepad_driver: self.has_gamepad_driver,
            power_control_enabled: cfg.power_control_enabled,
            media_port: cfg.media_port,
            file_port: cfg.file_port,
            displays: enumerate_displays(),
        }
    }
}

pub async fn run_server(
    state: Arc<HostState>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (ctl_port, file_port, media_port) = {
        let cfg = state.config.read().await;
        (cfg.control_port, cfg.file_port, cfg.media_port)
    };

    let ctl_listener = bind_dual_stack_tcp(ctl_port)?;
    let file_listener = bind_dual_stack_tcp(file_port)?;
    let (udp_sock, udp_tx_sock) = bind_dual_stack_udp_pair(media_port)?;
    let udp_sock = Arc::new(udp_sock);

    info!(ctl_port, media_port, file_port, "Remo Host listeners started");

    let file_state = state.clone();
    let file_task = tokio::spawn(async move {
        if let Err(err) = run_file_listener(file_listener, file_state).await {
            error!(error = %err, "file listener exited");
        }
    });

    let conn_limit = Arc::new(Semaphore::new(MAX_CONTROL_CONNECTIONS));

    loop {
        tokio::select! {
            _ = state.wait_shutdown() => {
                info!("shutdown signal received");
                break;
            }
            accepted = ctl_listener.accept() => {
                let (sock, peer_addr) = accepted?;
                let Ok(permit) = conn_limit.clone().try_acquire_owned() else {
                    warn!(%peer_addr, "control connection limit reached, rejecting client");
                    continue;
                };
                let st = state.clone();
                let udp = udp_sock.clone();
                let udp_tx = udp_tx_sock.clone();
                let conn_id = st.next_conn_id.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) = handle_control_client(conn_id, sock, peer_addr, st.clone(), udp, udp_tx).await {
                        warn!(%peer_addr, error = %err, "control client session ended");
                    }
                    let _guard = st.session_lifecycle.lock().await;
                    stop_session_if_owner_locked(&st, conn_id).await;
                });
            }
        }
    }

    let _guard = state.session_lifecycle.lock().await;
    stop_active_session_locked(&state).await;
    file_task.abort();
    Ok(())
}

async fn teardown_session_handle(mut handle: ActiveSessionHandle) {
    handle.stop_flag.store(true, Ordering::SeqCst);
    let _ = handle.stop_tx.send(true);

    // Кооперативно чекаємо завершення udp_rx_task, щоб відпустились клавіші/кнопки/геймпад.
    if let Some(mut task) = handle.udp_rx_task.take() {
        match tokio::time::timeout(Duration::from_millis(500), &mut task).await {
            Ok(_) => {}
            Err(_) => {
                task.abort();
                let _ = task.await;
            }
        }
    }

    // Чекаємо завершення потоків DXGI/MFT і WASAPI до старту нової сесії.
    let vt = handle.video_thread.take();
    let at = handle.audio_thread.take();
    let _ = tokio::task::spawn_blocking(move || {
        if let Some(t) = vt {
            let _ = t.join();
        }
        if let Some(t) = at {
            let _ = t.join();
        }
    })
    .await;
}

async fn stop_active_session_locked(state: &Arc<HostState>) {
    if let Some(handle) = state.active_session.lock().await.take() {
        teardown_session_handle(handle).await;
    }
}

async fn stop_session_if_owner_locked(state: &Arc<HostState>, conn_id: u64) {
    let maybe_handle = {
        let mut guard = state.active_session.lock().await;
        if guard.as_ref().map(|h| h.owner_conn_id) == Some(conn_id) {
            guard.take()
        } else {
            None
        }
    };
    if let Some(handle) = maybe_handle {
        teardown_session_handle(handle).await;
    }
}

fn cleanup_expired_file_offers(map: &mut HashMap<[u8; 16], PendingFileTransfer>) {
    let now = Instant::now();
    map.retain(|_, v| now.duration_since(v.created_at) < FILE_OFFER_TTL);
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn run_file_listener(
    listener: TcpListener,
    state: Arc<HostState>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let limit = Arc::new(Semaphore::new(MAX_FILE_CONNECTIONS));
    loop {
        tokio::select! {
            _ = state.wait_shutdown() => break,
            accepted = listener.accept() => {
                let (sock, addr) = accepted?;
                let Ok(permit) = limit.clone().try_acquire_owned() else {
                    warn!(%addr, "file listener limit reached");
                    continue;
                };
                let st = state.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let Some(srv_cfg) = st.file_server_config().await else {
                        return;
                    };
                    let acceptor = TlsAcceptor::from(srv_cfg);
                    let Ok(Ok(mut tls)) =
                        tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(sock)).await
                    else {
                        warn!(%addr, "rejected untrusted or timed-out file transfer connection");
                        return;
                    };

                    let uploader_fp = {
                        let (_, conn) = tls.get_ref();
                        let Some(cert) = conn.peer_certificates().and_then(|c| c.first()) else {
                            return;
                        };
                        cert_fingerprint_sha256(cert)
                    };

                    let Ok(Ok((token, total_size))) =
                        tokio::time::timeout(FILE_HEADER_TIMEOUT, read_file_stream_header(&mut tls)).await
                    else {
                        warn!(%addr, "invalid or timed-out file stream header");
                        return;
                    };

                    let pending = {
                        let mut map = st.pending_files.lock().await;
                        cleanup_expired_file_offers(&mut map);
                        if map.get(&token).map(|p| p.peer_fp) == Some(uploader_fp) {
                            map.remove(&token)
                        } else {
                            None
                        }
                    };
                    let Some(pending) = pending else {
                        warn!(%addr, "no matching pending file offer for token/peer");
                        return;
                    };
                    let PendingFileTransfer {
                        offer,
                        token: expected_token,
                        ctl_tx,
                        ..
                    } = pending;

                    let dest_dir = st.config.read().await.downloads_dir.clone();
                    let body_res = tokio::time::timeout(
                        FILE_BODY_TIMEOUT,
                        receive_file_stream_body(
                            &mut tls,
                            &expected_token,
                            total_size,
                            Some(offer.size_bytes),
                            &offer.sha256_hex,
                            &dest_dir,
                            &offer.file_name,
                            |_, _| {},
                        ),
                    )
                    .await;
                    match body_res {
                        Ok(Ok(saved)) => {
                            info!(path = %saved.display(), bytes = offer.size_bytes, "received file");
                            let _ = ctl_tx
                                .send(ControlMessage::FileComplete {
                                    transfer_id: offer.transfer_id,
                                    verified_ok: true,
                                    error: None,
                                })
                                .await;
                        }
                        Ok(Err(err)) => {
                            warn!(error = %err, file = %offer.file_name, "file transfer failed");
                            let _ = ctl_tx
                                .send(ControlMessage::FileComplete {
                                    transfer_id: offer.transfer_id,
                                    verified_ok: false,
                                    error: Some(err.to_string()),
                                })
                                .await;
                        }
                        Err(_) => {
                            warn!(file = %offer.file_name, "file transfer timed out");
                            let _ = ctl_tx
                                .send(ControlMessage::FileComplete {
                                    transfer_id: offer.transfer_id,
                                    verified_ok: false,
                                    error: Some("file transfer timed out".into()),
                                })
                                .await;
                        }
                    }
                });
            }
        }
    }
    Ok(())
}

async fn flush_and_stop_writer(ctl_tx: mpsc::Sender<ControlMessage>, mut write_task: JoinHandle<()>) {
    drop(ctl_tx);
    match tokio::time::timeout(Duration::from_millis(500), &mut write_task).await {
        Ok(_) => {}
        Err(_) => {
            write_task.abort();
            let _ = write_task.await;
        }
    }
}

async fn handle_control_client(
    conn_id: u64,
    sock: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<HostState>,
    udp_sock: Arc<UdpSocket>,
    udp_tx_sock: Arc<std::net::UdpSocket>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _ = sock.set_nodelay(true);
    let srv_cfg = state.pairing_server_config().await?;
    let acceptor = TlsAcceptor::from(srv_cfg);
    let tls = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(sock))
        .await
        .map_err(|_| "TLS handshake timeout")??;

    let (peer_fp, peer_fp_hex, sas_pin) = {
        let (_, conn) = tls.get_ref();
        let peer_cert = conn
            .peer_certificates()
            .and_then(|c| c.first())
            .ok_or("missing client certificate")?;
        let fp = cert_fingerprint_sha256(peer_cert);
        let fp_hex = cert_fingerprint_hex(peer_cert);
        let ekm = export_tls_keying_material_server(conn)?;
        let pin = derive_sas_pin(&ekm);
        (fp, fp_hex, pin)
    };

    let mut is_trusted = state.peers.lock().await.is_trusted_bytes(&peer_fp);
    // Окремий ліміт для неспарених клієнтів, щоб вони не вичерпали всі 16 слотів для довірених ПК.
    let mut unpaired_permit = if !is_trusted {
        match state.unpaired_limit.clone().try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                warn!(%peer_addr, "unpaired connection limit reached");
                return Ok(());
            }
        }
    } else {
        None
    };

    info!(%peer_addr, trusted = is_trusted, fp = %&peer_fp_hex[..12], "control client connected");

    let (mut reader, mut writer) = tokio::io::split(tls);
    let (ctl_tx, mut ctl_rx) = mpsc::channel::<ControlMessage>(128);
    let write_task = tokio::spawn(async move {
        while let Some(msg) = ctl_rx.recv().await {
            if write_control_frame(&mut writer, &msg).await.is_err() {
                break;
            }
        }
    });

    let hello = {
        let cfg = state.config.read().await;
        let caps = tokio::task::block_in_place(|| state.capabilities(&cfg));
        ControlMessage::HostHello(caps)
    };
    let _ = ctl_tx.send(hello).await;

    let mut last_clip_hash = String::new();
    let mut client_decoders: Vec<VideoCodec> = vec![VideoCodec::H264];

    let result = async {
        loop {
            let msg = match tokio::time::timeout(CONTROL_IDLE_TIMEOUT, read_control_frame(&mut reader)).await {
                Ok(Ok(m)) => m,
                Ok(Err(e)) => return Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                Err(_) => return Err("control channel idle timeout".into()),
            };
            match msg {
                ControlMessage::ClientHello(caps) => {
                    if caps.protocol_version != PROTOCOL_VERSION {
                        warn!(
                            %peer_addr,
                            host_version = PROTOCOL_VERSION,
                            client_version = caps.protocol_version,
                            "control client protocol version mismatch"
                        );
                        let _ = ctl_tx
                            .send(ControlMessage::Error {
                                code: "VERSION_MISMATCH".into(),
                                message: format!(
                                    "protocol mismatch: host v{PROTOCOL_VERSION}, client v{}",
                                    caps.protocol_version
                                ),
                            })
                            .await;
                        return Ok(());
                    }
                    client_decoders = caps.hw_decoders;
                    info!(device = %tray::sanitize_pairing_display_name(&caps.device_name), decoders = ?client_decoders, "client hello");
                }
                ControlMessage::PairRequest {
                    device_id,
                    device_name,
                } => {
                    // Завжди проходимо повне двостороннє підтвердження SAS PIN на будь-який PairRequest
                    // (у т.ч. при повторному спарюванні після «Забути ПК» на телефоні).
                    let peer_ip_key = peer_addr.ip().to_canonical();
                    {
                        let mut cd = state.pair_reject_cooldown.lock().await;
                        let now = Instant::now();
                        cd.retain(|_, until| *until > now);
                        if cd.contains_key(&peer_ip_key) {
                            let _ = ctl_tx
                                .send(ControlMessage::PairResult {
                                    paired: false,
                                    reason: Some("pairing rejected recently; retry later".into()),
                                })
                                .await;
                            return Ok(());
                        }
                    }
                    if state
                        .pairing_in_progress
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                    {
                        let _ = ctl_tx
                            .send(ControlMessage::PairResult {
                                paired: false,
                                reason: Some("another pairing prompt is already open".into()),
                            })
                            .await;
                        continue;
                    }

                    let safe_name = tray::sanitize_pairing_display_name(&device_name);
                    let safe_id: String = device_id
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(64)
                        .collect();
                    let pin_clone = sas_pin.clone();
                    let name_clone = safe_name.clone();
                    let pairing_flag = state.pairing_in_progress.clone();
                    struct FlagGuard(Arc<AtomicBool>);
                    impl Drop for FlagGuard {
                        fn drop(&mut self) {
                            self.0.store(false, Ordering::SeqCst);
                        }
                    }
                    // Спільний Arc<FlagGuard> тримає pairing_in_progress=true, доки НЕ завершаться І потік MessageBoxW,
                    // І весь цикл очікування PairSasConfirm/збереження peers.tsv.
                    let flag_guard = Arc::new(FlagGuard(pairing_flag));
                    let flag_for_thread = flag_guard.clone();
                    let prompt_cancel = tray::PairingPromptCancel::new();
                    struct PromptCancelGuard(Arc<tray::PairingPromptCancel>);
                    impl Drop for PromptCancelGuard {
                        fn drop(&mut self) {
                            self.0.cancel();
                        }
                    }
                    let _cancel_guard = PromptCancelGuard(prompt_cancel.clone());
                    let cancel_for_thread = prompt_cancel.clone();
                    #[cfg(test)]
                    let override_fn = state.pairing_prompt_override.clone();
                    let mut prompt_task = tokio::task::spawn_blocking(move || {
                        let _fg = flag_for_thread;
                        #[cfg(test)]
                        if let Some(f) = override_fn {
                            return f(&name_clone, &pin_clone, &cancel_for_thread);
                        }
                        tray::prompt_pairing_pin_cancellable(&name_clone, &pin_clone, &cancel_for_thread)
                    });

                    // Вимагаємо ОБИДВА підтвердження: Yes на ПК ТА PairSasConfirm { accepted: true, exact sas_pin } від клієнта.
                    let mut host_approved: Option<bool> = None;
                    let mut client_approved: Option<bool> = None;
                    let approved = loop {
                        if host_approved == Some(false) || client_approved == Some(false) {
                            break false;
                        }
                        if host_approved == Some(true) && client_approved == Some(true) {
                            break true;
                        }
                        tokio::select! {
                            res = &mut prompt_task, if host_approved.is_none() => {
                                host_approved = Some(res.unwrap_or(false));
                            }
                            next = tokio::time::timeout(CONTROL_IDLE_TIMEOUT, read_control_frame(&mut reader)) => {
                                match next {
                                    Ok(Ok(ControlMessage::PairSasConfirm { sas_pin: got_pin, accepted })) => {
                                        if !accepted {
                                            client_approved = Some(false);
                                        } else if got_pin == sas_pin {
                                            client_approved = Some(true);
                                        } else {
                                            warn!(%peer_addr, "SAS PIN mismatch from client");
                                            client_approved = Some(false);
                                        }
                                    }
                                    Ok(Ok(ControlMessage::KeepAlive { timestamp_us })) => {
                                        let _ = ctl_tx.send(ControlMessage::KeepAliveAck {
                                            echoed_timestamp_us: timestamp_us,
                                        }).await;
                                    }
                                    Ok(Ok(_)) => continue,
                                    _ => break false,
                                }
                            }
                        }
                    };
                    // Негайно закриваємо MessageBoxW, якщо клієнт відключився або відхилив спарювання.
                    prompt_cancel.cancel();

                    if approved {
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let new_peer = TrustedPeer {
                            device_id: safe_id,
                            device_name: safe_name,
                            fingerprint_hex: peer_fp_hex.clone(),
                            paired_at_unix: now,
                        };
                        let path = state.config.read().await.peers_path();
                        let mut snapshot = state.peers.lock().await.clone();
                        snapshot.add_trusted(new_peer.clone())?;
                        // Зберігаємо на диск ПЕРЕД фіксацією у пам'яті, щоб не розсинхронізуватися при I/O-помилці.
                        tokio::task::spawn_blocking(move || snapshot.save(&path)).await??;
                        state.peers.lock().await.add_trusted(new_peer)?;
                        state.peers_version.fetch_add(1, Ordering::SeqCst);
                        is_trusted = true;
                        drop(unpaired_permit.take());
                        let _ = ctl_tx
                            .send(ControlMessage::PairResult {
                                paired: true,
                                reason: None,
                            })
                            .await;
                    } else {
                        state
                            .pair_reject_cooldown
                            .lock()
                            .await
                            .insert(peer_ip_key, Instant::now() + PAIR_REJECT_COOLDOWN);
                        let _ = ctl_tx
                            .send(ControlMessage::PairResult {
                                paired: false,
                                reason: Some("rejected".to_string()),
                            })
                            .await;
                        return Ok(());
                    }
                    drop(flag_guard);
                }
                ControlMessage::PairSasConfirm { accepted, .. } => {
                    if !accepted {
                        return Ok(());
                    }
                }
                _ if !is_trusted => {
                    let _ = ctl_tx
                        .send(ControlMessage::Error {
                            code: "UNPAIRED".into(),
                            message: "pair device before issuing control commands".into(),
                        })
                        .await;
                }
                ControlMessage::KeepAlive { timestamp_us } => {
                    let _ = ctl_tx
                        .send(ControlMessage::KeepAliveAck {
                            echoed_timestamp_us: timestamp_us,
                        })
                        .await;
                }
                ControlMessage::SessionStart {
                    config,
                    session_key,
                } => {
                    let _lifecycle = state.session_lifecycle.lock().await;
                    // Не дозволяємо іншому спареному пристрою мовчки вбити активну сесію.
                    {
                        let guard = state.active_session.lock().await;
                        if let Some(active) = guard.as_ref() {
                            if active.owner_peer_fp != peer_fp {
                                let _ = ctl_tx
                                    .send(ControlMessage::Error {
                                        code: "SESSION_BUSY".into(),
                                        message: "another paired device is currently streaming".into(),
                                    })
                                    .await;
                                continue;
                            }
                        }
                    }
                    stop_active_session_locked(&state).await;

                    let chosen_codec =
                        negotiate_codec(&state.hw_encoders, &client_decoders, Some(config.codec))
                            .unwrap_or(VideoCodec::H264);
                    let mut actual = config;
                    actual.codec = chosen_codec;
                    actual.fps = actual.fps.clamp(15, 240);
                    actual.bitrate_kbps = actual.bitrate_kbps.clamp(1_000, 150_000);
                    actual.initial_fec_percent = actual.initial_fec_percent.clamp(5, 50);
                    if actual.width > 0 {
                        actual.width = actual.width.clamp(320, 7680) & !1;
                    }
                    if actual.height > 0 {
                        actual.height = actual.height.clamp(240, 4320) & !1;
                    }

                    let session_id: u32 = rand::rng().random();
                    let media_port = state.config.read().await.media_port;

                    match start_media_session(
                        conn_id,
                        peer_fp,
                        session_id,
                        session_key,
                        actual.clone(),
                        udp_sock.clone(),
                        udp_tx_sock.clone(),
                        peer_addr,
                    )
                    .await
                    {
                        Ok((handle, actual_w, actual_h)) => {
                            if actual_w > 0 && actual_h > 0 {
                                actual.width = actual_w;
                                actual.height = actual_h;
                            }
                            *state.active_session.lock().await = Some(handle);
                            let _ = ctl_tx
                                .send(ControlMessage::SessionReady {
                                    session_id,
                                    actual_config: actual,
                                    media_port,
                                })
                                .await;
                            info!(session_id, ?chosen_codec, actual_w, actual_h, "media session started");
                        }
                        Err(err) => {
                            error!(error = %err, "failed to initialize media session");
                            let _ = ctl_tx
                                .send(ControlMessage::Error {
                                    code: "STREAM_INIT_FAILED".into(),
                                    message: err,
                                })
                                .await;
                        }
                    }
                }
                ControlMessage::SessionStop => {
                    let _lifecycle = state.session_lifecycle.lock().await;
                    stop_session_if_owner_locked(&state, conn_id).await;
                }
                ControlMessage::UpdateStreamParams {
                    bitrate_kbps,
                    fps,
                    fec_percent,
                } => {
                    if let Some(handle) = state.active_session.lock().await.as_ref() {
                        if handle.owner_conn_id == conn_id {
                            if let Some(b) = bitrate_kbps {
                                handle
                                    .target_bitrate_kbps
                                    .store(b.clamp(1_000, 150_000), Ordering::Relaxed);
                            }
                            if let Some(f_rate) = fps {
                                handle
                                    .target_fps
                                    .store(f_rate.clamp(15, 240), Ordering::Relaxed);
                            }
                            if let Some(f) = fec_percent {
                                handle
                                    .target_fec_pct
                                    .store(f.clamp(5, 50) as u32, Ordering::Relaxed);
                            }
                        }
                    }
                }
                ControlMessage::ForceIdr => {
                    if let Some(handle) = state.active_session.lock().await.as_ref() {
                        if handle.owner_conn_id == conn_id {
                            handle.force_idr.store(true, Ordering::Relaxed);
                        }
                    }
                }
                ControlMessage::ClipboardText { text, sha256_hex } => {
                    if text.len() > MAX_CLIPBOARD_BYTES {
                        warn!(%peer_addr, bytes = text.len(), "clipboard text exceeds 128 KiB limit, ignoring");
                        continue;
                    }
                    let computed = hex::encode(Sha256::digest(text.as_bytes()));
                    if !computed.eq_ignore_ascii_case(&sha256_hex) {
                        warn!(%peer_addr, "clipboard sha256 mismatch, ignoring");
                        continue;
                    }
                    if computed != last_clip_hash {
                        let t = text;
                        let _ = tokio::task::spawn_blocking(move || companion::apply_clipboard_text(&t)).await;
                        last_clip_hash = computed;
                    }
                }
                ControlMessage::MediaCommand(cmd) => {
                    let _ = tokio::task::spawn_blocking(move || companion::handle_media_command(cmd)).await;
                }
                ControlMessage::Notification(ev) => {
                    let _ = tokio::task::spawn_blocking(move || companion::show_notification(&ev)).await;
                }
                ControlMessage::PowerCommand(cmd) => {
                    let enabled = state.config.read().await.power_control_enabled;
                    let res = tokio::task::spawn_blocking(move || companion::handle_power_command(cmd, enabled))
                        .await
                        .unwrap_or(Err("power command worker failed"));
                    if let Err(err) = res {
                        let _ = ctl_tx
                            .send(ControlMessage::Error {
                                code: "POWER_DISABLED".into(),
                                message: err.into(),
                            })
                            .await;
                    }
                }
                ControlMessage::FileOffer(offer) => {
                    let auto_accept = state.config.read().await.auto_accept_files_from_trusted;
                    let tid = offer.transfer_id.clone();
                    if auto_accept
                        && offer.size_bytes <= remo_transport::MAX_FILE_TRANSFER_BYTES
                        && is_valid_sha256_hex(&offer.sha256_hex)
                    {
                        let mut map = state.pending_files.lock().await;
                        cleanup_expired_file_offers(&mut map);
                        let dup = map
                            .values()
                            .any(|p| p.owner_conn_id == conn_id && p.offer.transfer_id == tid);
                        if dup || map.len() >= MAX_PENDING_FILES {
                            let _ = ctl_tx
                                .send(ControlMessage::FileDecision {
                                    transfer_id: tid,
                                    accepted: false,
                                    file_token: None,
                                })
                                .await;
                            continue;
                        }
                        let mut token = [0u8; 16];
                        rand::rng().fill(&mut token);
                        map.insert(
                            token,
                            PendingFileTransfer {
                                owner_conn_id: conn_id,
                                peer_fp,
                                offer,
                                token,
                                created_at: Instant::now(),
                                ctl_tx: ctl_tx.clone(),
                            },
                        );
                        let _ = ctl_tx
                            .send(ControlMessage::FileDecision {
                                transfer_id: tid,
                                accepted: true,
                                file_token: Some(token),
                            })
                            .await;
                    } else {
                        let _ = ctl_tx
                            .send(ControlMessage::FileDecision {
                                transfer_id: tid,
                                accepted: false,
                                file_token: None,
                            })
                            .await;
                    }
                }
                ControlMessage::FileCancel { transfer_id } => {
                    state.pending_files.lock().await.retain(|_, v| {
                        !(v.owner_conn_id == conn_id && v.offer.transfer_id == transfer_id)
                    });
                }
                _ => {}
            }
        }
    }
    .await;

    state
        .pending_files
        .lock()
        .await
        .retain(|_, v| v.owner_conn_id != conn_id);
    flush_and_stop_writer(ctl_tx, write_task).await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn start_media_session(
    owner_conn_id: u64,
    owner_peer_fp: [u8; 32],
    session_id: u32,
    session_key: [u8; 32],
    config: StreamConfig,
    udp_sock: Arc<UdpSocket>,
    udp_tx_sock: Arc<std::net::UdpSocket>,
    initial_peer_tcp: SocketAddr,
) -> Result<(ActiveSessionHandle, u32, u32), String> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (stop_tx, mut stop_rx_watch) = watch::channel(false);
    let force_idr = Arc::new(AtomicBool::new(true));
    let target_bitrate_kbps = Arc::new(AtomicU32::new(config.bitrate_kbps));
    let target_fps = Arc::new(AtomicU32::new(config.fps));
    let target_fec_pct = Arc::new(AtomicU32::new(config.initial_fec_percent as u32));

    let client_udp_addr = Arc::new(StdRwLock::new(SocketAddr::new(
        initial_peer_tcp.ip(),
        initial_peer_tcp.port(),
    )));
    let peer_udp_known = Arc::new(AtomicBool::new(false));

    #[cfg(windows)]
    let display_bounds: Arc<StdRwLock<Option<crate::capture::DisplayBounds>>> =
        Arc::new(StdRwLock::new(None));
    #[cfg(not(windows))]
    let display_bounds: Arc<StdRwLock<Option<()>>> = Arc::new(StdRwLock::new(None));

    #[cfg(windows)]
    let audio_enabled = config.audio_enabled;

    #[cfg(windows)]
    let (actual_w, actual_h, video_thread) = {
        let (init_tx, init_rx) = oneshot::channel::<Result<(u32, u32), String>>();
        let stop_v = stop_flag.clone();
        let idr_v = force_idr.clone();
        let br_v = target_bitrate_kbps.clone();
        let fps_v = target_fps.clone();
        let fec_v = target_fec_pct.clone();
        let sock_v = udp_tx_sock.clone();
        let addr_v = client_udp_addr.clone();
        let known_v = peer_udp_known.clone();
        let bounds_v = display_bounds.clone();
        let vt = std::thread::spawn(move || {
            run_windows_video_thread(
                session_id,
                session_key,
                config,
                stop_v,
                idr_v,
                br_v,
                fps_v,
                fec_v,
                sock_v,
                addr_v,
                known_v,
                bounds_v,
                init_tx,
            );
        });
        match tokio::time::timeout(Duration::from_secs(5), init_rx).await {
            Ok(Ok(Ok((w, h)))) => (w, h, Some(vt)),
            Ok(Ok(Err(e))) => {
                stop_flag.store(true, Ordering::SeqCst);
                let _ = tokio::task::spawn_blocking(move || vt.join()).await;
                return Err(e);
            }
            _ => {
                stop_flag.store(true, Ordering::SeqCst);
                let _ = tokio::task::spawn_blocking(move || vt.join()).await;
                return Err("Video encoder initialization timed out".into());
            }
        }
    };
    #[cfg(not(windows))]
    let (actual_w, actual_h, video_thread): (u32, u32, Option<std::thread::JoinHandle<()>>) = {
        let _ = oneshot::channel::<()>;
        (config.width, config.height, None)
    };

    let (rumble_tx, mut rumble_rx) = mpsc::channel::<vigem::RumbleFeedback>(32);

    let idr_rx = force_idr.clone();
    let fec_rx = target_fec_pct.clone();
    let sock_rx = udp_sock.clone();
    let addr_rx = client_udp_addr.clone();
    let known_rx = peer_udp_known.clone();
    let bounds_rx = display_bounds.clone();
    let udp_rx_task = tokio::spawn(async move {
        let mut cipher = PacketCipher::new(&session_key, session_id, true);
        let mut watchdog = InputWatchdog::default();
        let mut gamepad = vigem::GamepadBackend::new(rumble_tx);
        let mut loss_est = LossEstimator::new(10, 35);
        let mut buf = [0u8; 2048];
        let mut plain = Vec::with_capacity(2048);
        let mut wire = Vec::with_capacity(1200);
        let mut fb_buf = [0u8; 64];
        let mut corrections = Vec::new();
        let mut input_batch = send_input::InputBatch::new();
        let mut fb_seq: u64 = 1;
        let mut decrypt_errs: u64 = 0;
        let mut last_decrypt_warn: Option<Instant> = None;
        // Окремий інтервал гарантує, що InputWatchdog не голодує під час rumble чи стороннього UDP-трафіку.
        let mut wd_interval = tokio::time::interval(Duration::from_millis(100));

        loop {
            tokio::select! {
                _ = stop_rx_watch.changed() => {
                    if *stop_rx_watch.borrow() {
                        break;
                    }
                }
                _ = wd_interval.tick() => {
                    let cur_bounds = bounds_rx.read().ok().and_then(|g| *g);
                    for release in watchdog.poll_timeout(Instant::now()) {
                        match release {
                            InputEvent::Gamepad(gp) => {
                                input_batch.flush();
                                gamepad.update(gp);
                            }
                            other => input_batch.push(other, cur_bounds),
                        }
                    }
                    input_batch.flush();
                }
                rumble = rumble_rx.recv() => {
                    if let Some(r) = rumble {
                        if known_rx.load(Ordering::Relaxed) {
                            let target = addr_rx.read().ok().map(|g| *g);
                            if let Some(target) = target {
                                let fb = FeedbackEvent::Rumble {
                                    slot: r.slot,
                                    large_motor: r.large_motor,
                                    small_motor: r.small_motor,
                                };
                                if let Ok(payload) = postcard::to_slice(&fb, &mut fb_buf) {
                                    let hdr = UdpHeader::new(
                                        ChannelType::Feedback,
                                        0,
                                        session_id,
                                        fb_seq,
                                        0,
                                        0,
                                        1,
                                        0,
                                        payload.len() as u16,
                                    );
                                    fb_seq += 1;
                                    if cipher.seal(&hdr, payload, &mut wire).is_ok() {
                                        let _ = sock_rx.send_to(&wire, target).await;
                                    }
                                }
                            }
                        }
                    }
                }
                recv = sock_rx.recv_from(&mut buf) => {
                    let Ok((n, src)) = recv else { continue };
                    let hdr = match cipher.open(&buf[..n], &mut plain) {
                        Ok(h) => h,
                        Err(e) => {
                            decrypt_errs = decrypt_errs.saturating_add(1);
                            let now = Instant::now();
                            if last_decrypt_warn
                                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2))
                            {
                                last_decrypt_warn = Some(now);
                                warn!(
                                    session_id,
                                    from = %src,
                                    bytes = n,
                                    total_drops = decrypt_errs,
                                    error = %e,
                                    "dropped invalid incoming UDP packet"
                                );
                            }
                            continue;
                        }
                    };
                    let addr_changed = addr_rx.read().ok().is_some_and(|g| *g != src);
                    if addr_changed {
                        if let Ok(mut g) = addr_rx.write() {
                            *g = src;
                        }
                    }
                    if !known_rx.swap(true, Ordering::Relaxed) {
                        // Перезаряджаємо IDR одразу після першого автентифікованого UDP-пакета клієнта.
                        idr_rx.store(true, Ordering::Relaxed);
                        info!(session_id, %src, "first authenticated UDP packet from client; arming IDR");
                    }

                    match hdr.channel {
                        ChannelType::Input => {
                            if let Ok(pkt) = postcard::from_bytes::<InputPacket>(&plain) {
                                if !watchdog.observe_packet_with_seq_into(
                                    hdr.packet_seq,
                                    &pkt,
                                    Instant::now(),
                                    &mut corrections,
                                ) {
                                    // Відкидаємо застарілі / переупорядковані UDP-пакети вводу.
                                    continue;
                                }
                                let cur_bounds = bounds_rx.read().ok().and_then(|g| *g);
                                for ev in pkt.events.into_iter().chain(corrections.drain(..)) {
                                    match ev {
                                        InputEvent::Gamepad(gp) => {
                                            input_batch.flush();
                                            gamepad.update(gp);
                                        }
                                        InputEvent::Heartbeat => {}
                                        other => input_batch.push(other, cur_bounds),
                                    }
                                }
                                input_batch.flush();
                            }
                        }
                        ChannelType::Feedback => {
                            if let Ok(fb) = postcard::from_bytes::<FeedbackEvent>(&plain) {
                                match fb {
                                    FeedbackEvent::RequestIdr { .. } => {
                                        idr_rx.store(true, Ordering::Relaxed);
                                    }
                                    FeedbackEvent::ReceiverStats { loss_permille, .. } => {
                                        loss_est.observe_loss_permille(loss_permille);
                                        fec_rx.store(loss_est.recommended_fec_percent() as u32, Ordering::Relaxed);
                                    }
                                    FeedbackEvent::Ping { timestamp_us } => {
                                        let pong = FeedbackEvent::Pong {
                                            echoed_timestamp_us: timestamp_us,
                                        };
                                        if let Ok(p) = postcard::to_slice(&pong, &mut fb_buf) {
                                            let h = UdpHeader::new(
                                                ChannelType::Feedback,
                                                0,
                                                session_id,
                                                fb_seq,
                                                0,
                                                0,
                                                1,
                                                0,
                                                p.len() as u16,
                                            );
                                            fb_seq += 1;
                                            if cipher.seal(&h, p, &mut wire).is_ok() {
                                                let _ = sock_rx.send_to(&wire, src).await;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // Гарантоване відпускання вводу та відключення віртуальних геймпадів при завершенні сесії.
        let cur_bounds = bounds_rx.read().ok().and_then(|g| *g);
        for release in watchdog.release_all() {
            match release {
                InputEvent::Gamepad(gp) => {
                    input_batch.flush();
                    gamepad.update(gp);
                }
                other => input_batch.push(other, cur_bounds),
            }
        }
        input_batch.flush();
        gamepad.release_all();
    });

    #[cfg(windows)]
    let audio_thread = if audio_enabled {
        let stop_a = stop_flag.clone();
        let sock_a = udp_tx_sock;
        let addr_a = client_udp_addr;
        let known_a = peer_udp_known;
        Some(std::thread::spawn(move || {
            run_windows_audio_thread(
                session_id,
                session_key,
                stop_a,
                sock_a,
                addr_a,
                known_a,
            );
        }))
    } else {
        None
    };
    #[cfg(not(windows))]
    let audio_thread = {
        let _ = udp_tx_sock;
        None
    };

    Ok((
        ActiveSessionHandle {
            owner_conn_id,
            owner_peer_fp,
            stop_flag,
            stop_tx,
            force_idr,
            target_bitrate_kbps,
            target_fps,
            target_fec_pct,
            udp_rx_task: Some(udp_rx_task),
            video_thread,
            audio_thread,
        },
        actual_w,
        actual_h,
    ))
}

#[cfg(windows)]
fn send_udp_fast(sock: &std::net::UdpSocket, buf: &[u8], target: SocketAddr) -> Result<(), std::io::Error> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{select, FD_SET, SOCKET, TIMEVAL};

    for attempt in 0..3 {
        match sock.send_to(buf, target) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && attempt < 2 => {
                // Очікуємо готовність окремого TX-сокета без rt.block_on на відео-/аудіопотоці.
                unsafe {
                    let mut fd_array = [SOCKET(0); 64];
                    fd_array[0] = SOCKET(sock.as_raw_socket() as usize);
                    let mut write_fds = FD_SET {
                        fd_count: 1,
                        fd_array,
                    };
                    let tv = TIMEVAL {
                        tv_sec: 0,
                        tv_usec: 2_000,
                    };
                    let ready = select(0, None, Some(&mut write_fds), None, Some(&tv));
                    if ready <= 0 {
                        return Err(e);
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::WouldBlock,
        "UDP socket remained unwritable",
    ))
}

#[cfg(any(windows, test))]
const MAX_CONSECUTIVE_RECOVERIES: u32 = 5;
#[cfg(any(windows, test))]
const MAX_CONSECUTIVE_CONV_TIMEOUTS: u32 = 40;
#[cfg(any(windows, test))]
const RECOVERY_STABILITY_WINDOW: Duration = Duration::from_secs(5);

#[cfg(any(windows, test))]
fn record_recovery_attempt(
    consecutive_recoveries: &mut u32,
    last_recovery_at: &mut Option<Instant>,
    now: Instant,
) -> bool {
    *consecutive_recoveries = consecutive_recoveries.saturating_add(1);
    *last_recovery_at = Some(now);
    *consecutive_recoveries <= MAX_CONSECUTIVE_RECOVERIES
}

#[cfg(any(windows, test))]
fn record_healthy_output(
    consecutive_recoveries: &mut u32,
    last_recovery_at: &mut Option<Instant>,
    now: Instant,
) {
    if let Some(t) = *last_recovery_at {
        if now.saturating_duration_since(t) >= RECOVERY_STABILITY_WINDOW {
            *consecutive_recoveries = 0;
            *last_recovery_at = None;
        }
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_windows_video_thread(
    session_id: u32,
    session_key: [u8; 32],
    config: StreamConfig,
    stop: Arc<AtomicBool>,
    force_idr: Arc<AtomicBool>,
    target_bitrate_kbps: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    target_fec_pct: Arc<AtomicU32>,
    sock: Arc<std::net::UdpSocket>,
    peer_addr: Arc<StdRwLock<SocketAddr>>,
    peer_known: Arc<AtomicBool>,
    display_bounds: Arc<StdRwLock<Option<crate::capture::DisplayBounds>>>,
    init_tx: oneshot::Sender<Result<(u32, u32), String>>,
) {
    use crate::capture::dxgi::DxgiCapturer;
    use crate::encode::color_convert::D3d11ColorConverter;
    use crate::encode::mft::{has_param_sets, MftHardwareEncoder};
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        DXGI_ERROR_WAIT_TIMEOUT,
    };

    let init_stack = |br: u32, fps: u32| -> Result<(DxgiCapturer, D3d11ColorConverter, MftHardwareEncoder, u32, u32), String> {
        let capturer = DxgiCapturer::new(config.display_index)
            .map_err(|err| format!("failed to initialize DXGI Desktop Duplication: {err}"))?;
        let dst_w = (if config.width > 0 {
            config.width
        } else {
            capturer.width
        })
        .max(2)
            & !1;
        let dst_h = (if config.height > 0 {
            config.height
        } else {
            capturer.height
        })
        .max(2)
            & !1;
        let converter = D3d11ColorConverter::new(
            &capturer.device,
            &capturer.context,
            capturer.width,
            capturer.height,
            capturer.staging_format,
            capturer.color_space,
            dst_w,
            dst_h,
            fps,
        )
        .map_err(|err| format!("failed to create D3D11 Video Processor: {err}"))?;
        let encoder = MftHardwareEncoder::new(
            &capturer.device,
            config.codec,
            dst_w,
            dst_h,
            fps,
            br,
        )
        .map_err(|err| format!("failed to initialize MF HW encoder ({:?}): {err}", config.codec))?;
        Ok((capturer, converter, encoder, dst_w, dst_h))
    };

    let recover_stack = |cap: DxgiCapturer,
                         conv: D3d11ColorConverter,
                         enc: Option<MftHardwareEncoder>,
                         br: u32,
                         fps: u32,
                         reason: &str|
     -> Option<(DxgiCapturer, D3d11ColorConverter, MftHardwareEncoder, u32, u32)> {
        drop(enc);
        drop(conv);
        drop(cap);
        std::thread::sleep(Duration::from_millis(250));
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match init_stack(br, fps) {
            Ok((c, cv, e, w, h)) => {
                if let Ok(mut b) = display_bounds.write() {
                    *b = Some(c.bounds);
                }
                force_idr.store(true, Ordering::Relaxed);
                Some((c, cv, e, w, h))
            }
            Err(e) => {
                error!(error = %e, reason, "failed to recover D3D11 stack");
                std::thread::sleep(Duration::from_millis(500));
                None
            }
        }
    };

    let mut last_fps = config.fps.clamp(15, 240);
    let (mut capturer, mut converter, mut encoder, mut dst_w, mut dst_h) =
        match init_stack(config.bitrate_kbps, last_fps) {
            Ok(stack) => stack,
            Err(msg) => {
                error!("{msg}");
                let _ = init_tx.send(Err(msg));
                return;
            }
        };
    if let Ok(mut b) = display_bounds.write() {
        *b = Some(capturer.bounds);
    }
    let mut last_bounds = capturer.bounds;
    info!(
        session_id,
        codec = ?config.codec,
        mft = %encoder.mft_name,
        src_w = capturer.width,
        src_h = capturer.height,
        src_format = ?capturer.staging_format,
        dst_w,
        dst_h,
        fps = last_fps,
        bitrate_kbps = config.bitrate_kbps,
        "video pipeline initialized"
    );
    let _ = init_tx.send(Ok((dst_w, dst_h)));

    let cipher = PacketCipher::new(&session_key, session_id, true);
    let mut packetizer = VideoPacketizer::new(session_id, config.initial_fec_percent);
    let mut last_bitrate = config.bitrate_kbps;
    let mut wire = Vec::with_capacity(1200);
    // При статичному екрані AcquireNextFrame прокидається рідше, але на новий кадр повертається одразу.
    let frame_wait_ms = 100u32;
    let mut consecutive_encode_errs: u32 = 0;
    let mut consecutive_conv_timeouts: u32 = 0;
    let mut consecutive_recoveries: u32 = 0;
    let mut last_recovery_at: Option<Instant> = None;
    let mut sent_any_frame = false;
    let mut idr_empty_retries: u32 = 0;
    const MAX_IDR_EMPTY_RETRIES: u32 = 8;
    let mut last_repeat_at: Option<Instant> = None;
    let mut frames_sent: u64 = 0;
    let mut keyframes_sent: u64 = 0;
    let mut udp_shards_sent: u64 = 0;
    let mut udp_send_errs: u64 = 0;
    let mut last_send_err_warn: Option<Instant> = None;
    let mut last_stats_log = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        let br = target_bitrate_kbps.load(Ordering::Relaxed);
        if br != last_bitrate {
            encoder.set_bitrate_kbps(br);
            last_bitrate = br;
        }
        let cur_fps = target_fps.load(Ordering::Relaxed).clamp(15, 240);
        if cur_fps != last_fps {
            encoder.set_fps(cur_fps);
            last_fps = cur_fps;
        }
        packetizer.set_fec_percent(target_fec_pct.load(Ordering::Relaxed) as u8);

        let frame = match capturer.acquire_frame(frame_wait_ms) {
            Ok(Some(f)) => f,
            Ok(None) => {
                if !peer_known.load(Ordering::Relaxed) {
                    continue;
                }
                // На статичному екрані перекодуємо останню власну GPU-текстуру, якщо чекаємо на IDR.
                let need_static_idr = force_idr.load(Ordering::Relaxed) || !sent_any_frame;
                if need_static_idr
                    && last_repeat_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(50))
                {
                    if let Some(cached) = capturer.clone_last_frame() {
                        last_repeat_at = Some(Instant::now());
                        cached
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            }
            Err(err)
                if err.code() == DXGI_ERROR_DEVICE_REMOVED
                    || err.code() == DXGI_ERROR_DEVICE_RESET =>
            {
                if !record_recovery_attempt(
                    &mut consecutive_recoveries,
                    &mut last_recovery_at,
                    Instant::now(),
                ) {
                    error!(
                        error = %err,
                        max_recoveries = MAX_CONSECUTIVE_RECOVERIES,
                        "D3D11 device lost repeatedly after max recovery attempts; stopping video thread"
                    );
                    break;
                }
                warn!(
                    error = %err,
                    consecutive_recoveries,
                    "D3D11 device lost; recreating capture/encode stack"
                );
                match recover_stack(capturer, converter, Some(encoder), br, last_fps, "acquire_frame") {
                    Some((c, cv, e, w, h)) => {
                        capturer = c;
                        converter = cv;
                        encoder = e;
                        dst_w = w;
                        dst_h = h;
                        consecutive_encode_errs = 0;
                        continue;
                    }
                    None => break,
                }
            }
            Err(err) => {
                warn!(error = %err, "DXGI acquire_frame failed");
                std::thread::sleep(Duration::from_millis(16));
                continue;
            }
        };

        if capturer.bounds != last_bounds {
            last_bounds = capturer.bounds;
            send_input::invalidate_metrics_cache();
            if let Ok(mut b) = display_bounds.write() {
                *b = Some(last_bounds);
            }
        }

        // Не споживаємо force_idr і не кодуємо/викидаємо Frame 1 до першого UDP-пакета клієнта.
        if !peer_known.load(Ordering::Relaxed) {
            continue;
        }

        // Якщо змінилася роздільність або HDR/SDR формат/колірний простір — атомарно перебудовуємо пару (converter, encoder).
        if !converter.matches(frame.width, frame.height, frame.format, frame.color_space) {
            let new_dst_w = (if config.width > 0 {
                config.width
            } else {
                frame.width
            })
            .max(2)
                & !1;
            let new_dst_h = (if config.height > 0 {
                config.height
            } else {
                frame.height
            })
            .max(2)
                & !1;
            let new_conv = D3d11ColorConverter::new(
                &capturer.device,
                &capturer.context,
                frame.width,
                frame.height,
                frame.format,
                frame.color_space,
                new_dst_w,
                new_dst_h,
                last_fps,
            );
            let Ok(new_conv) = new_conv else {
                warn!("failed to recreate D3D11 VideoProcessor for new frame format/size");
                continue;
            };
            if new_dst_w != dst_w || new_dst_h != dst_h {
                // Спочатку реально звільняємо старий HW-енкодер, щоб не перевищити ліміт сесій NVENC/AMF/QSV.
                let old_conv = std::mem::replace(&mut converter, new_conv);
                drop(old_conv);
                drop(encoder);
                match MftHardwareEncoder::new(
                    &capturer.device,
                    config.codec,
                    new_dst_w,
                    new_dst_h,
                    last_fps,
                    br,
                ) {
                    Ok(new_enc) => {
                        encoder = new_enc;
                        dst_w = new_dst_w;
                        dst_h = new_dst_h;
                        consecutive_encode_errs = 0;
                        force_idr.store(true, Ordering::Relaxed);
                    }
                    Err(err) => {
                        error!(error = %err, "failed to recreate MFT encoder after resize");
                        break;
                    }
                }
            } else {
                converter = new_conv;
            }
        }

        let nv12_tex = match converter.convert_next(&frame.texture) {
            Ok(tex) => {
                consecutive_conv_timeouts = 0;
                tex
            }
            Err(err) => {
                let is_timeout = err.code() == DXGI_ERROR_WAIT_TIMEOUT;
                if is_timeout {
                    consecutive_conv_timeouts = consecutive_conv_timeouts.saturating_add(1);
                    if consecutive_conv_timeouts == 1 || consecutive_conv_timeouts.is_multiple_of(10) {
                        warn!(
                            error = %err,
                            consecutive_conv_timeouts,
                            "D3D11 NV12 pool wait timed out"
                        );
                    }
                } else {
                    consecutive_conv_timeouts = 0;
                }
                let device_lost = err.code() == DXGI_ERROR_DEVICE_REMOVED
                    || err.code() == DXGI_ERROR_DEVICE_RESET
                    || err.code() == DXGI_ERROR_DRIVER_INTERNAL_ERROR;
                let stalled_pool = consecutive_conv_timeouts >= MAX_CONSECUTIVE_CONV_TIMEOUTS;
                if !is_timeout {
                    warn!(error = %err, device_lost, "D3D11 VideoProcessorBlt failed");
                }
                if device_lost || stalled_pool {
                    if !record_recovery_attempt(
                        &mut consecutive_recoveries,
                        &mut last_recovery_at,
                        Instant::now(),
                    ) {
                        error!(
                            error = %err,
                            stalled_pool,
                            max_recoveries = MAX_CONSECUTIVE_RECOVERIES,
                            "D3D11 device lost/stalled during color conversion after max recovery attempts; stopping video thread"
                        );
                        break;
                    }
                    let reason = if stalled_pool {
                        "color_conversion_timeout_stall"
                    } else {
                        "color_conversion"
                    };
                    match recover_stack(capturer, converter, Some(encoder), br, last_fps, reason) {
                        Some((c, cv, e, w, h)) => {
                            capturer = c;
                            converter = cv;
                            encoder = e;
                            dst_w = w;
                            dst_h = h;
                            consecutive_encode_errs = 0;
                            consecutive_conv_timeouts = 0;
                        }
                        None => break,
                    }
                } else if !is_timeout {
                    std::thread::sleep(Duration::from_millis(16));
                }
                continue;
            }
        };

        // Запитуємо IDR безпосередньо перед encode_texture, щоб не втратити прапорець на таймауті/перебудові.
        let want_idr = force_idr.swap(false, Ordering::Relaxed);
        if want_idr {
            encoder.force_keyframe();
        }
        let wait_for_output = want_idr || !sent_any_frame;

        match encoder.encode_texture(&nv12_tex, frame.timestamp_us, wait_for_output, &stop) {
            Ok(packets) => {
                consecutive_encode_errs = 0;
                if !packets.is_empty() {
                    record_healthy_output(
                        &mut consecutive_recoveries,
                        &mut last_recovery_at,
                        Instant::now(),
                    );
                }
                if packets.is_empty() {
                    if want_idr {
                        if idr_empty_retries < MAX_IDR_EMPTY_RETRIES {
                            idr_empty_retries += 1;
                            force_idr.store(true, Ordering::Relaxed);
                        } else {
                            warn!(
                                session_id,
                                retries = idr_empty_retries,
                                sent_any_frame,
                                "encoder returned empty output repeatedly for forced IDR; stopping retry loop"
                            );
                        }
                    }
                    continue;
                }
                idr_empty_retries = 0;
                let Some(target) = peer_addr.read().ok().map(|g| *g) else {
                    if want_idr {
                        force_idr.store(true, Ordering::Relaxed);
                    }
                    continue;
                };
                for encoded in packets {
                    if !sent_any_frame {
                        info!(
                            session_id,
                            codec = ?config.codec,
                            mft = %encoder.mft_name,
                            bytes = encoded.data.len(),
                            keyframe = encoded.keyframe,
                            has_param_sets = has_param_sets(config.codec, &encoded.data),
                            ts_us = encoded.timestamp_us,
                            %target,
                            "first encoded video frame emitted"
                        );
                        sent_any_frame = true;
                    }
                    last_repeat_at = None;
                    frames_sent = frames_sent.saturating_add(1);
                    if encoded.keyframe {
                        keyframes_sent = keyframes_sent.saturating_add(1);
                    }
                    let mut shard_idx = 0usize;
                    let pack_res = packetizer.packetize_frame_with(
                        &encoded.data,
                        encoded.keyframe,
                        |header, payload| {
                            if cipher.seal(header, payload, &mut wire).is_ok() {
                                match send_udp_fast(&sock, &wire, target) {
                                    Ok(()) => {
                                        udp_shards_sent = udp_shards_sent.saturating_add(1);
                                    }
                                    Err(err) => {
                                        udp_send_errs = udp_send_errs.saturating_add(1);
                                        let now = Instant::now();
                                        if last_send_err_warn.is_none_or(|t| {
                                            now.duration_since(t) >= Duration::from_secs(2)
                                        }) {
                                            last_send_err_warn = Some(now);
                                            warn!(
                                                session_id,
                                                %target,
                                                error = %err,
                                                total_send_errs = udp_send_errs,
                                                "UDP video send failed"
                                            );
                                        }
                                    }
                                }
                            }
                            if shard_idx > 0 && shard_idx % 128 == 0 {
                                pace_for(Duration::from_micros(500));
                            }
                            shard_idx += 1;
                        },
                    );
                    if let Err(err) = pack_res {
                        warn!(
                            error = %err,
                            bytes = encoded.data.len(),
                            ts_us = encoded.timestamp_us,
                            keyframe = encoded.keyframe,
                            "failed to packetize encoded video frame"
                        );
                    }
                }
                if last_stats_log.elapsed() >= Duration::from_secs(5) {
                    last_stats_log = Instant::now();
                    info!(
                        session_id,
                        frames_sent,
                        keyframes_sent,
                        udp_shards_sent,
                        udp_send_errs,
                        "video stream tx stats"
                    );
                }
            }
            Err(err) => {
                if want_idr {
                    force_idr.store(true, Ordering::Relaxed);
                }
                consecutive_encode_errs = consecutive_encode_errs.saturating_add(1);
                let device_lost = err.code() == DXGI_ERROR_DEVICE_REMOVED
                    || err.code() == DXGI_ERROR_DEVICE_RESET;
                warn!(
                    error = %err,
                    consecutive_encode_errs,
                    device_lost,
                    "MFT encode_texture error"
                );
                if device_lost || consecutive_encode_errs >= 3 {
                    if !record_recovery_attempt(
                        &mut consecutive_recoveries,
                        &mut last_recovery_at,
                        Instant::now(),
                    ) {
                        error!("MFT encoder failed repeatedly after {MAX_CONSECUTIVE_RECOVERIES} recovery attempts; stopping video thread");
                        break;
                    }
                    if device_lost {
                        match recover_stack(capturer, converter, Some(encoder), br, last_fps, "encode_texture") {
                            Some((c, cv, e, w, h)) => {
                                capturer = c;
                                converter = cv;
                                encoder = e;
                                dst_w = w;
                                dst_h = h;
                                consecutive_encode_errs = 0;
                            }
                            None => break,
                        }
                    } else {
                        drop(encoder);
                        std::thread::sleep(Duration::from_millis(50));
                        match MftHardwareEncoder::new(
                            &capturer.device,
                            config.codec,
                            dst_w,
                            dst_h,
                            last_fps,
                            br,
                        ) {
                            Ok(new_enc) => {
                                encoder = new_enc;
                                consecutive_encode_errs = 0;
                                force_idr.store(true, Ordering::Relaxed);
                            }
                            Err(e) => {
                                error!(error = %e, "failed to recreate MFT encoder; attempting full stack reset");
                                match recover_stack(capturer, converter, None, br, last_fps, "mft_recreate_fallback") {
                                    Some((c, cv, enc, w, h)) => {
                                        capturer = c;
                                        converter = cv;
                                        encoder = enc;
                                        dst_w = w;
                                        dst_h = h;
                                        consecutive_encode_errs = 0;
                                    }
                                    None => break,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
fn run_windows_audio_thread(
    session_id: u32,
    session_key: [u8; 32],
    stop: Arc<AtomicBool>,
    sock: Arc<std::net::UdpSocket>,
    peer_addr: Arc<StdRwLock<SocketAddr>>,
    peer_known: Arc<AtomicBool>,
) {
    use crate::audio::wasapi::WasapiLoopback;
    use remo_proto::adpcm::encode_stereo_block;

    let mut loopback = match WasapiLoopback::start() {
        Ok(l) => {
            info!(
                sample_rate = l.sample_rate,
                channels = l.channels,
                event_driven = l.is_event_driven(),
                "WASAPI loopback started (converting to 48kHz stereo)"
            );
            Some(l)
        }
        Err(err) => {
            warn!(error = %err, "WASAPI loopback init failed");
            return;
        }
    };
    let cipher = PacketCipher::new(&session_key, session_id, true);
    let mut pcm = Vec::with_capacity(4096);
    let mut carry: Vec<i16> = Vec::with_capacity(960);
    let mut adpcm = Vec::with_capacity(2048);
    let mut wire = Vec::with_capacity(1200);
    let mut audio_seq: u64 = 1;
    let mut frame_id: u32 = 1;

    while !stop.load(Ordering::Relaxed) {
        if loopback.is_none() {
            match WasapiLoopback::start() {
                Ok(l) => {
                    info!(
                        sample_rate = l.sample_rate,
                        channels = l.channels,
                        event_driven = l.is_event_driven(),
                        "WASAPI loopback reinitialized"
                    );
                    carry.clear();
                    loopback = Some(l);
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
            }
        }
        let Some(ref mut lb) = loopback else { continue };
        lb.wait_for_data(100);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let n = match lb.read_pcm_i16(&mut pcm) {
            Ok(n) => n,
            Err(err) => {
                warn!(error = %err, "WASAPI read failed; will reinitialize");
                loopback = None;
                continue;
            }
        };
        if !peer_known.load(Ordering::Relaxed) || n < 2 {
            continue;
        }
        let Some(target) = peer_addr.read().ok().map(|g| *g) else {
            continue;
        };
        let chunk = &pcm[..n & !1];
        let using_carry = !carry.is_empty();
        let samples_slice = if using_carry {
            carry.extend_from_slice(chunk);
            carry.as_slice()
        } else {
            chunk
        };
        let mut offset = 0usize;
        while samples_slice.len() - offset >= 4 {
            let take = (samples_slice.len() - offset).min(960);
            encode_stereo_block(&samples_slice[offset..offset + take], &mut adpcm);
            offset += take;
            let hdr = UdpHeader::new(
                ChannelType::Audio,
                0,
                session_id,
                audio_seq,
                frame_id,
                0,
                1,
                0,
                adpcm.len() as u16,
            );
            audio_seq += 1;
            frame_id = frame_id.wrapping_add(1);
            if cipher.seal(&hdr, &adpcm, &mut wire).is_ok() {
                let _ = send_udp_fast(&sock, &wire, target);
            }
        }
        if using_carry {
            carry.drain(..offset);
        } else if offset < chunk.len() {
            carry.extend_from_slice(&chunk[offset..]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remo_crypto::{build_client_config, export_tls_keying_material_client};
    use rustls_pki_types::ServerName;
    use tokio_rustls::TlsConnector;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trusted_client_can_repair_via_dual_sas_confirm() {
        let dir = std::env::temp_dir().join(format!("remo_repair_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = HostConfig::load_or_create(Some(&dir));
        let host_id = DeviceIdentity::generate("Test-Host").unwrap();
        let client_id = DeviceIdentity::generate("Test-Client").unwrap();
        let mut peers = PeerStore::default();
        peers
            .add_trusted(TrustedPeer {
                device_id: "cli1".into(),
                device_name: "Phone".into(),
                fingerprint_hex: client_id.fingerprint_hex(),
                paired_at_unix: 1,
            })
            .unwrap();
        peers.save(&cfg.peers_path()).unwrap();

        let prompt_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let prompt_calls_cb = prompt_calls.clone();
        let mut st = HostState::new(
            cfg,
            host_id,
            peers,
            vec![VideoCodec::H264],
            false,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
        );
        st.pairing_prompt_override = Some(Arc::new(move |_name, _pin, _cancel| {
            prompt_calls_cb.fetch_add(1, Ordering::SeqCst);
            true
        }));
        let state = Arc::new(st);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (udp, udp_tx) = bind_dual_stack_udp_pair(0).unwrap();
        let st_srv = state.clone();
        let srv_task = tokio::spawn(async move {
            let (sock, peer_addr) = listener.accept().await.unwrap();
            handle_control_client(1, sock, peer_addr, st_srv, Arc::new(udp), udp_tx).await
        });

        let cli_cfg = build_client_config(&client_id, TlsTrustMode::PairingTofu).unwrap();
        let sock = TcpStream::connect(addr).await.unwrap();
        let sni = ServerName::try_from("remo.local").unwrap();
        let mut tls = TlsConnector::from(cli_cfg).connect(sni, sock).await.unwrap();
        let sas_pin = {
            let (_, conn) = tls.get_ref();
            derive_sas_pin(&export_tls_keying_material_client(conn).unwrap())
        };

        // Read HostHello.
        let hello = read_control_frame(&mut tls).await.unwrap();
        assert!(matches!(hello, ControlMessage::HostHello(_)));

        // Simulate client that forgot PC: sends PairRequest even though host still trusts client.
        write_control_frame(
            &mut tls,
            &ControlMessage::PairRequest {
                device_id: "cli1".into(),
                device_name: "Phone".into(),
            },
        )
        .await
        .unwrap();

        // Host must NOT send premature PairResult before client sends PairSasConfirm,
        // and pairing_in_progress must remain held even after host prompt already returned true.
        let premature =
            tokio::time::timeout(Duration::from_millis(120), read_control_frame(&mut tls)).await;
        assert!(
            premature.is_err(),
            "host sent premature PairResult before client PairSasConfirm"
        );
        assert!(
            state.pairing_in_progress.load(Ordering::SeqCst),
            "pairing_in_progress cleared before client PairSasConfirm completed"
        );

        // Now client confirms SAS PIN -> host must respond PairResult { paired: true }.
        write_control_frame(
            &mut tls,
            &ControlMessage::PairSasConfirm {
                sas_pin,
                accepted: true,
            },
        )
        .await
        .unwrap();
        let res = read_control_frame(&mut tls).await.unwrap();
        assert!(matches!(res, ControlMessage::PairResult { paired: true, .. }));
        assert_eq!(prompt_calls.load(Ordering::SeqCst), 1);
        assert!(
            !state.pairing_in_progress.load(Ordering::SeqCst),
            "pairing_in_progress leaked after pairing completed"
        );

        drop(tls);
        let _ = srv_task.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_disconnect_cancels_open_pairing_prompt() {
        let dir = std::env::temp_dir().join(format!("remo_cancel_pair_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = HostConfig::load_or_create(Some(&dir));
        let host_id = DeviceIdentity::generate("Test-Host").unwrap();
        let client_id = DeviceIdentity::generate("Test-Client").unwrap();

        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (cancelled_tx, cancelled_rx) = oneshot::channel::<()>();
        let started_tx = Arc::new(std::sync::Mutex::new(Some(started_tx)));
        let cancelled_tx = Arc::new(std::sync::Mutex::new(Some(cancelled_tx)));

        let mut st = HostState::new(
            cfg,
            host_id,
            PeerStore::default(),
            vec![VideoCodec::H264],
            false,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
        );
        st.pairing_prompt_override = Some(Arc::new(move |_name, _pin, cancel| {
            if let Some(tx) = started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            for _ in 0..200 {
                if cancel.is_cancelled() {
                    if let Some(tx) = cancelled_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        }));
        let state = Arc::new(st);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (udp, udp_tx) = bind_dual_stack_udp_pair(0).unwrap();
        let st_srv = state.clone();
        let srv_task = tokio::spawn(async move {
            let (sock, peer_addr) = listener.accept().await.unwrap();
            handle_control_client(1, sock, peer_addr, st_srv, Arc::new(udp), udp_tx).await
        });

        let cli_cfg = build_client_config(&client_id, TlsTrustMode::PairingTofu).unwrap();
        let sock = TcpStream::connect(addr).await.unwrap();
        let sni = ServerName::try_from("remo.local").unwrap();
        let mut tls = TlsConnector::from(cli_cfg).connect(sni, sock).await.unwrap();
        let _ = read_control_frame(&mut tls).await.unwrap();
        write_control_frame(
            &mut tls,
            &ControlMessage::PairRequest {
                device_id: "cli1".into(),
                device_name: "Phone".into(),
            },
        )
        .await
        .unwrap();
        started_rx.await.unwrap();
        drop(tls);

        // Prompt cancellation must be signaled promptly on disconnect, releasing pairing_in_progress.
        tokio::time::timeout(Duration::from_secs(2), cancelled_rx)
            .await
            .expect("prompt cancel signal timed out")
            .unwrap();
        let srv_res = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        assert!(srv_res.is_ok(), "handle_control_client hung after disconnect");
        // The blocking prompt thread drops its Arc<FlagGuard> right after returning from the closure,
        // which can happen slightly after cancelled_tx fires and srv_task exits.
        let deadline = Instant::now() + Duration::from_secs(1);
        while state.pairing_in_progress.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!state.pairing_in_progress.load(Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dual_stack_listeners_accept_ipv4_and_ipv6_loopback() {
        let tcp = bind_dual_stack_tcp(0).unwrap();
        let port = tcp.local_addr().unwrap().port();
        let is_v6 = tcp.local_addr().unwrap().is_ipv6();
        let accept_v4 = tokio::spawn(async move {
            let (s, a) = tcp.accept().await?;
            let extra = if is_v6 { tcp.accept().await.ok() } else { None };
            Ok::<_, std::io::Error>((s.local_addr()?, a, extra.is_some()))
        });
        let cli_v4 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert!(cli_v4.peer_addr().is_ok());
        if is_v6 {
            let cli_v6 = TcpStream::connect(("::1", port)).await.unwrap();
            assert!(cli_v6.peer_addr().is_ok());
        }
        let res = accept_v4.await.unwrap().unwrap();
        if is_v6 {
            assert!(res.2, "dual-stack listener did not accept IPv6 loopback");
        }

        let udp = bind_dual_stack_udp(0).unwrap();
        let uport = udp.local_addr().unwrap().port();
        let udp_is_v6 = udp.local_addr().unwrap().is_ipv6();
        let cli_udp4 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        cli_udp4.send_to(b"hi", ("127.0.0.1", uport)).await.unwrap();
        let mut buf = [0u8; 8];
        let (n, _) = tokio::time::timeout(Duration::from_secs(1), udp.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"hi");
        if udp_is_v6 {
            let cli_udp6 = UdpSocket::bind("[::1]:0").await.unwrap();
            cli_udp6.send_to(b"v6", ("[::1]", uport)).await.unwrap();
            let (n6, _) = tokio::time::timeout(Duration::from_secs(1), udp.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&buf[..n6], b"v6");
        }
    }

    #[test]
    fn recovery_attempt_limit_bounds_repeated_device_lost_loops() {
        let base = Instant::now();
        let mut count = 0u32;
        let mut last = None;
        for expected in 1..=MAX_CONSECUTIVE_RECOVERIES {
            let now = base + Duration::from_millis(expected as u64 * 250);
            assert!(record_recovery_attempt(&mut count, &mut last, now));
            assert_eq!(count, expected);
            // A single encoded packet shortly after recovery must NOT reset the counter.
            record_healthy_output(&mut count, &mut last, now + Duration::from_millis(50));
            assert_eq!(count, expected);
        }
        assert!(!record_recovery_attempt(
            &mut count,
            &mut last,
            base + Duration::from_secs(2)
        ));
        assert_eq!(count, MAX_CONSECUTIVE_RECOVERIES + 1);
        assert!(!record_recovery_attempt(
            &mut count,
            &mut last,
            base + Duration::from_secs(2)
        ));

        // Sustained healthy output past the stability window resets the counter.
        let mut healthy_count = 0u32;
        let mut healthy_last = None;
        assert!(record_recovery_attempt(&mut healthy_count, &mut healthy_last, base));
        record_healthy_output(
            &mut healthy_count,
            &mut healthy_last,
            base + RECOVERY_STABILITY_WINDOW - Duration::from_millis(1),
        );
        assert_eq!(healthy_count, 1);
        record_healthy_output(
            &mut healthy_count,
            &mut healthy_last,
            base + RECOVERY_STABILITY_WINDOW,
        );
        assert_eq!(healthy_count, 0);
        assert!(healthy_last.is_none());

        let mut max_count = u32::MAX;
        let mut max_last = None;
        assert!(!record_recovery_attempt(&mut max_count, &mut max_last, base));
        assert_eq!(max_count, u32::MAX);
    }

    #[tokio::test]
    async fn pairing_tls_config_is_cached_and_udp_pair_sends_and_receives() {
        let dir = std::env::temp_dir().join(format!("remo_cache_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = HostConfig::load_or_create(Some(&dir));
        let host_id = DeviceIdentity::generate("Test-Host").unwrap();
        let state = HostState::new(
            cfg,
            host_id,
            PeerStore::default(),
            vec![VideoCodec::H264],
            false,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
        );
        let c1 = state.pairing_server_config().await.unwrap();
        let c2 = state.pairing_server_config().await.unwrap();
        assert!(Arc::ptr_eq(&c1, &c2));

        let (rx, tx) = bind_dual_stack_udp_pair(0).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows::Win32::Networking::WinSock::{getsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF};
            let s = SOCKET(tx.as_raw_socket() as usize);
            let mut snd_buf = [0u8; 4];
            let mut snd_len = 4i32;
            let mut rcv_buf = [0u8; 4];
            let mut rcv_len = 4i32;
            use windows::core::PSTR;
            unsafe {
                assert_eq!(getsockopt(s, SOL_SOCKET, SO_SNDBUF, PSTR(snd_buf.as_mut_ptr()), &mut snd_len), 0);
                assert_eq!(getsockopt(s, SOL_SOCKET, SO_RCVBUF, PSTR(rcv_buf.as_mut_ptr()), &mut rcv_len), 0);
            }
            assert_eq!(i32::from_ne_bytes(snd_buf), UDP_SOCKET_BUF_BYTES);
            assert_eq!(i32::from_ne_bytes(rcv_buf), UDP_SOCKET_BUF_BYTES);
        }
        let rx_addr = rx.local_addr().unwrap();
        let (peer, peer_tx) = bind_dual_stack_udp_pair(0).unwrap();
        let peer_addr = peer.local_addr().unwrap();

        let to_dual_target = |tx_sock: &std::net::UdpSocket, dst: SocketAddr| -> SocketAddr {
            let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
            if tx_sock.local_addr().unwrap().is_ipv6() {
                SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv4Addr::LOCALHOST.to_ipv6_mapped()), dst.port())
            } else {
                SocketAddr::new(ip, dst.port())
            }
        };
        let peer_target = to_dual_target(&tx, peer_addr);
        let target = to_dual_target(&peer_tx, rx_addr);

        #[cfg(windows)]
        send_udp_fast(&tx, b"ping-tx", peer_target).unwrap();
        #[cfg(not(windows))]
        assert_eq!(tx.send_to(b"ping-tx", peer_target).unwrap(), 7);
        assert_eq!(peer_tx.send_to(b"pong-rx", target).unwrap(), 7);

        let mut buf = [0u8; 16];
        let (n1, _) = tokio::time::timeout(Duration::from_secs(1), peer.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n1], b"ping-tx");
        let (n2, _) = tokio::time::timeout(Duration::from_secs(1), rx.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n2], b"pong-rx");

        // Also test IPv6 loopback directly when dual-stack IPv6 is active.
        if rx_addr.is_ipv6() && peer_addr.is_ipv6() {
            let v6_target = SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), peer_addr.port());
            #[cfg(windows)]
            send_udp_fast(&tx, b"ping-v6", v6_target).unwrap();
            #[cfg(not(windows))]
            assert_eq!(tx.send_to(b"ping-v6", v6_target).unwrap(), 7);
            let (n3, _) = tokio::time::timeout(Duration::from_secs(1), peer.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&buf[..n3], b"ping-v6");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
