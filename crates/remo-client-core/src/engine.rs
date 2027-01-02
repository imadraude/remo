use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::Rng;
use remo_crypto::{
    build_client_config, cert_fingerprint_hex, cert_fingerprint_sha256, derive_sas_pin,
    export_tls_keying_material_client, DeviceIdentity, PacketCipher, PeerStore, TlsTrustMode,
    TrustedPeer,
};
use remo_proto::adpcm::decode_stereo_block;
use remo_proto::codec::{ClientCapabilities, StreamConfig, VideoCodec};
use remo_proto::control::{
    read_control_frame, write_control_frame, ControlCodecError, ControlMessage, FileOffer,
    MediaCommand, NotificationEvent, PowerCommand,
};
use remo_proto::input::{FeedbackEvent, GamepadState, InputEvent, InputPacket};
use remo_proto::udp::{ChannelType, UdpHeader, MAX_SHARD_PAYLOAD_BYTES};
use remo_proto::PROTOCOL_VERSION;
use remo_transport::{send_file_stream, FrameReassembler, InputCoalescer};
use rustls_pki_types::ServerName;
use sha2::{Digest, Sha256};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

const CONTROL_READ_TIMEOUT: Duration = Duration::from_secs(45);
const CONTROL_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const FILE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const FILE_UPLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_CLIPBOARD_BYTES: usize = 128 * 1024;
const INPUT_QUEUE_CAPACITY: usize = 512;

#[cfg(target_os = "android")]
pub(crate) fn log_platform(is_error: bool, tag: &str, message: &str) {
    use std::ffi::{c_char, c_int, CString};
    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    const ANDROID_LOG_WARN: c_int = 5;
    const ANDROID_LOG_ERROR: c_int = 6;
    let prio = if is_error {
        ANDROID_LOG_ERROR
    } else {
        ANDROID_LOG_WARN
    };
    let clean_tag = tag.replace('\0', " ");
    let clean_msg = message.replace('\0', " ");
    if let (Ok(c_tag), Ok(c_msg)) = (CString::new(clean_tag), CString::new(clean_msg)) {
        unsafe {
            let _ = __android_log_write(prio, c_tag.as_ptr(), c_msg.as_ptr());
        }
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn log_platform(is_error: bool, tag: &str, message: &str) {
    let level = if is_error { "ERROR" } else { "WARN" };
    eprintln!("[{tag} {level}] {message}");
}

fn is_session_start_error_code(code: &str) -> bool {
    code.starts_with("STREAM_")
        || code.starts_with("SESSION_")
        || code.starts_with("CODEC_")
        || code.starts_with("ENCODER_")
        || code.starts_with("CAPTURE_")
        || matches!(code, "NO_CODEC" | "UNSUPPORTED_CODEC")
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub trait ClientCallbacks: Send + Sync + 'static {
    fn on_connected(&self, host_name: String, codecs_csv: String, paired: bool);
    fn on_pairing_pin(&self, sas_pin: String);
    fn on_paired(&self, success: bool, reason: String);
    fn on_stream_ready(&self, codec: String, width: u32, height: u32, fps: u32);
    fn on_video_frame(&self, data: &[u8], keyframe: bool);
    fn on_audio_pcm(&self, samples: &[i16]);
    fn on_rumble(&self, slot: u8, large_motor: u8, small_motor: u8);
    fn on_stats(&self, rtt_ms: u32, fec_recovered: u32, dropped: u32);
    fn on_clipboard(&self, text: String);
    fn on_file_done(&self, transfer_id: String, ok: bool, message: String);
    fn on_error(&self, message: String);
    fn on_disconnected(&self, reason: String);
}

fn resolve_zone_id(zone: &str) -> Result<u32, String> {
    if zone.is_empty() {
        return Err("empty IPv6 zone identifier".into());
    }
    if let Ok(num) = zone.parse::<u32>() {
        return Ok(num);
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        extern "C" {
            fn if_nametoindex(ifname: *const std::ffi::c_char) -> u32;
        }
        let c_name =
            CString::new(zone).map_err(|_| format!("invalid IPv6 zone identifier '{zone}'"))?;
        let idx = unsafe { if_nametoindex(c_name.as_ptr()) };
        if idx == 0 {
            return Err(format!("unknown network interface zone '{zone}'"));
        }
        Ok(idx)
    }
    #[cfg(windows)]
    {
        use std::ffi::CString;
        #[link(name = "iphlpapi")]
        extern "system" {
            fn if_nametoindex(ifname: *const std::ffi::c_char) -> u32;
        }
        let c_name =
            CString::new(zone).map_err(|_| format!("invalid IPv6 zone identifier '{zone}'"))?;
        let idx = unsafe { if_nametoindex(c_name.as_ptr()) };
        if idx == 0 {
            return Err(format!("unknown network interface zone '{zone}'"));
        }
        Ok(idx)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(format!("unsupported IPv6 zone identifier '{zone}'"))
    }
}

/// Парсить IPv4 або IPv6 адресу (у квадратних дужках чи без них) разом із `%zone` і портом.
pub fn parse_host_socket_addr(host_ip: &str, port: u16) -> Result<SocketAddr, String> {
    let trimmed = host_ip.trim();
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Some((addr_part, zone)) = stripped.split_once('%') {
        let v6: Ipv6Addr = addr_part
            .parse()
            .map_err(|e| format!("Invalid host IPv6 '{host_ip}': {e}"))?;
        let scope_id = resolve_zone_id(zone)
            .map_err(|e| format!("Invalid host IP '{host_ip}': {e}"))?;
        return Ok(SocketAddr::V6(SocketAddrV6::new(v6, port, 0, scope_id)));
    }
    let ip: IpAddr = stripped
        .parse()
        .map_err(|e| format!("Invalid host IP '{host_ip}': {e}"))?;
    Ok(SocketAddr::new(ip, port))
}

pub struct ClientEngine {
    rt: tokio::runtime::Runtime,
    data_dir: PathBuf,
    device_name: String,
    identity: DeviceIdentity,
    peers: Arc<Mutex<PeerStore>>,
    ctl_tx: Option<mpsc::Sender<ControlMessage>>,
    conn_task: Option<JoinHandle<()>>,
    conn_gen: Arc<AtomicU64>,
    active_callbacks: Arc<StdMutex<Option<Arc<dyn ClientCallbacks>>>>,
    active_host_fp: Arc<StdMutex<Option<String>>>,
    is_paired: Arc<AtomicBool>,
    local_sas_confirmed: Arc<AtomicBool>,
    forget_in_flight_tx: watch::Sender<usize>,
    forget_in_flight_rx: watch::Receiver<usize>,
    active_input_tx: Arc<StdMutex<Option<mpsc::Sender<InputEvent>>>>,
    active_stream_stop: Arc<StdMutex<Option<Arc<AtomicBool>>>>,
    upload_tasks: Arc<StdMutex<Vec<JoinHandle<()>>>>,
    host_ip: String,
    file_port: Arc<AtomicU16>,
    last_sas_pin: Arc<StdMutex<String>>,
    pending_session_keys: Arc<StdMutex<VecDeque<[u8; 32]>>>,
    pending_file_paths: Arc<StdMutex<HashMap<String, PathBuf>>>,
    start_instant: Instant,
}

impl ClientEngine {
    pub fn new(data_dir: PathBuf, device_name: String) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("tokio init failed: {e}"))?;
        let identity = DeviceIdentity::load_or_create(&data_dir, &device_name)
            .map_err(|e| format!("identity error: {e}"))?;
        let peers_path = data_dir.join("peers.tsv");
        let peers = PeerStore::load(&peers_path).unwrap_or_default();
        let (forget_in_flight_tx, forget_in_flight_rx) = watch::channel(0usize);

        Ok(Self {
            rt,
            data_dir,
            device_name,
            identity,
            peers: Arc::new(Mutex::new(peers)),
            ctl_tx: None,
            conn_task: None,
            conn_gen: Arc::new(AtomicU64::new(0)),
            active_callbacks: Arc::new(StdMutex::new(None)),
            active_host_fp: Arc::new(StdMutex::new(None)),
            is_paired: Arc::new(AtomicBool::new(false)),
            local_sas_confirmed: Arc::new(AtomicBool::new(false)),
            forget_in_flight_tx,
            forget_in_flight_rx,
            active_input_tx: Arc::new(StdMutex::new(None)),
            active_stream_stop: Arc::new(StdMutex::new(None)),
            upload_tasks: Arc::new(StdMutex::new(Vec::new())),
            host_ip: String::new(),
            file_port: Arc::new(AtomicU16::new(remo_proto::DEFAULT_FILE_PORT)),
            last_sas_pin: Arc::new(StdMutex::new(String::new())),
            pending_session_keys: Arc::new(StdMutex::new(VecDeque::new())),
            pending_file_paths: Arc::new(StdMutex::new(HashMap::new())),
            start_instant: Instant::now(),
        })
    }

    pub fn fingerprint_hex(&self) -> String {
        self.identity.fingerprint_hex()
    }

    fn emit_error(&self, message: String) {
        if let Ok(cb) = self.active_callbacks.lock() {
            if let Some(c) = cb.as_ref() {
                c.on_error(message);
            }
        }
    }

    fn send_control(&self, msg: ControlMessage) -> bool {
        let Some(tx) = &self.ctl_tx else {
            return false;
        };
        match tx.try_send(msg) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.emit_error("Control channel busy; please retry".into());
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.emit_error("Control channel closed".into());
                false
            }
        }
    }

    pub fn connect(
        &mut self,
        host_ip: String,
        ctl_port: u16,
        decoders_csv: String,
        callbacks: Arc<dyn ClientCallbacks>,
    ) {
        self.disconnect();
        self.host_ip = host_ip.clone();
        let my_gen = self.conn_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.local_sas_confirmed.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = self.active_callbacks.lock() {
            *slot = Some(callbacks.clone());
        }

        let (ctl_tx, mut ctl_rx) = mpsc::channel::<ControlMessage>(256);
        self.ctl_tx = Some(ctl_tx.clone());

        let decoders: Vec<VideoCodec> = decoders_csv
            .split(',')
            .filter_map(VideoCodec::from_txt_token)
            .collect();
        let decoders = if decoders.is_empty() {
            vec![VideoCodec::H264]
        } else {
            decoders
        };

        let identity = self.identity.clone();
        let peers = self.peers.clone();
        let data_dir = self.data_dir.clone();
        let device_name = self.device_name.clone();
        let sas_store = self.last_sas_pin.clone();
        let host_fp_store = self.active_host_fp.clone();
        let is_paired_store = self.is_paired.clone();
        let local_sas_confirmed = self.local_sas_confirmed.clone();
        let mut forget_rx = self.forget_in_flight_rx.clone();
        let pending_keys = self.pending_session_keys.clone();
        let pending_files = self.pending_file_paths.clone();
        let upload_tasks = self.upload_tasks.clone();
        let file_port_store = self.file_port.clone();
        let active_input_tx = self.active_input_tx.clone();
        let active_stream_stop = self.active_stream_stop.clone();
        let conn_gen = self.conn_gen.clone();
        let conn_gen_tx = conn_gen.clone();
        let start_inst = self.start_instant;
        let host_ip_media = host_ip.clone();

        let is_current = move || conn_gen.load(Ordering::SeqCst) == my_gen;

        let handle = self.rt.spawn(async move {
            let fail_disconnect = |reason: String| {
                if is_current() {
                    callbacks.on_error(reason.clone());
                    callbacks.on_disconnected(reason);
                }
            };

            let addr = match parse_host_socket_addr(&host_ip, ctl_port) {
                Ok(a) => a,
                Err(e) => {
                    fail_disconnect(e);
                    return;
                }
            };

            let sock = match tokio::time::timeout(FILE_CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    fail_disconnect(format!("Connect failed: {e}"));
                    return;
                }
                Err(_) => {
                    fail_disconnect("Connect timed out".into());
                    return;
                }
            };
            let _ = sock.set_nodelay(true);

            let Ok(cli_cfg) = build_client_config(&identity, TlsTrustMode::PairingTofu) else {
                fail_disconnect("TLS config failed".into());
                return;
            };
            let Ok(sni) = ServerName::try_from("remo.local") else {
                fail_disconnect("Invalid SNI".into());
                return;
            };
            let mut tls = match tokio::time::timeout(
                FILE_CONNECT_TIMEOUT,
                TlsConnector::from(cli_cfg).connect(sni, sock),
            )
            .await
            {
                Ok(Ok(t)) => t,
                Ok(Err(e)) => {
                    fail_disconnect(format!("TLS handshake failed: {e}"));
                    return;
                }
                Err(_) => {
                    fail_disconnect("TLS handshake timed out".into());
                    return;
                }
            };

            let (host_fp, host_fp_hex, sas_pin) = {
                let (_, conn) = tls.get_ref();
                let Some(cert) = conn.peer_certificates().and_then(|c| c.first()) else {
                    fail_disconnect("Missing host cert".into());
                    return;
                };
                let fp = cert_fingerprint_sha256(cert);
                let fp_hex = cert_fingerprint_hex(cert);
                let Ok(ekm) = export_tls_keying_material_client(conn) else {
                    fail_disconnect("TLS exporter failed".into());
                    return;
                };
                (fp, fp_hex, derive_sas_pin(&ekm))
            };
            if let Ok(mut s) = sas_store.lock() {
                *s = sas_pin.clone();
            }
            if let Ok(mut s) = host_fp_store.lock() {
                *s = Some(host_fp_hex.clone());
            }

            // Чекаємо завершення ВСІХ операцій forget_current_host() (навіть через скасовані проміжні connect()),
            // щоб не прочитати застарілий PeerStore.
            let _ = forget_rx.wait_for(|&n| n == 0).await;
            if !is_current() {
                return;
            }

            let mut paired = peers.lock().await.is_trusted_bytes(&host_fp);
            is_paired_store.store(paired, Ordering::SeqCst);
            let mut host_device_id = host_fp_hex.chars().take(16).collect::<String>();
            let mut host_name = host_ip.clone();
            let mut file_port = remo_proto::DEFAULT_FILE_PORT;

            let hello = ControlMessage::ClientHello(ClientCapabilities {
                device_id: identity.fingerprint_hex().chars().take(16).collect(),
                device_name: device_name.clone(),
                protocol_version: PROTOCOL_VERSION,
                hw_decoders: decoders,
                preferred_codec: None,
                max_width: 2560,
                max_height: 1440,
                max_fps: 120,
            });
            if let Err(e) = write_control_frame(&mut tls, &hello).await {
                fail_disconnect(format!("ClientHello failed: {e}"));
                return;
            }

            let (mut reader, writer) = tokio::io::split(tls);
            let writer = Arc::new(Mutex::new(writer));
            let write_dead = Arc::new(AtomicBool::new(false));

            // Задача відправки: ігнорує FrameTooLarge/Encode без розриву каналу, виходить лише на Io-помилці.
            let writer_tx = writer.clone();
            let write_dead_tx = write_dead.clone();
            let cb_tx = callbacks.clone();
            let send_task = tokio::spawn(async move {
                while let Some(msg) = ctl_rx.recv().await {
                    let mut w = writer_tx.lock().await;
                    match write_control_frame(&mut *w, &msg).await {
                        Ok(()) => {}
                        Err(ControlCodecError::FrameTooLarge(n)) => {
                            if conn_gen_tx.load(Ordering::SeqCst) == my_gen {
                                cb_tx.on_error(format!("Control frame too large ({n} bytes)"));
                            }
                        }
                        Err(ControlCodecError::Encode(e)) => {
                            if conn_gen_tx.load(Ordering::SeqCst) == my_gen {
                                cb_tx.on_error(format!("Control encode error: {e}"));
                            }
                        }
                        Err(ControlCodecError::Io(_)) => {
                            write_dead_tx.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                }
            });
            // Гарантовано скасовує send_task навіть якщо conn_task перервуть через abort().
            let send_task_guard = AbortOnDrop(send_task);

            let mut ka_interval = tokio::time::interval(CONTROL_KEEPALIVE_INTERVAL);
            ka_interval.tick().await;
            let (media_fatal_tx, mut media_fatal_rx) =
                mpsc::channel::<(Arc<AtomicBool>, String)>(4);

            loop {
                if write_dead.load(Ordering::SeqCst) {
                    if is_current() {
                        callbacks.on_disconnected("control write channel closed".into());
                    }
                    break;
                }
                let msg = tokio::select! {
                    Some((failed_stop, reason)) = media_fatal_rx.recv() => {
                        let is_active = active_stream_stop
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|cur| Arc::ptr_eq(cur, &failed_stop)))
                            .unwrap_or(false);
                        if is_active && is_current() {
                            let mut w = writer.lock().await;
                            let _ = tokio::time::timeout(
                                Duration::from_millis(300),
                                write_control_frame(&mut *w, &ControlMessage::SessionStop),
                            )
                            .await;
                            drop(w);
                            fail_disconnect(reason);
                            break;
                        }
                        continue;
                    }
                    _ = ka_interval.tick() => {
                        let ka = ControlMessage::KeepAlive {
                            timestamp_us: start_inst.elapsed().as_micros() as u64,
                        };
                        let mut w = writer.lock().await;
                        if write_control_frame(&mut *w, &ka).await.is_err() {
                            if is_current() {
                                callbacks.on_disconnected("keepalive send failed".into());
                            }
                            break;
                        }
                        continue;
                    }
                    r = tokio::time::timeout(CONTROL_READ_TIMEOUT, read_control_frame(&mut reader)) => {
                        match r {
                            Ok(Ok(m)) => m,
                            Ok(Err(e)) => {
                                if is_current() {
                                    callbacks.on_disconnected(e.to_string());
                                }
                                break;
                            }
                            Err(_) => {
                                if is_current() {
                                    callbacks.on_disconnected("host connection timed out".into());
                                }
                                break;
                            }
                        }
                    }
                };
                if !is_current() {
                    break;
                }
                match msg {
                    ControlMessage::HostHello(caps) => {
                        if caps.protocol_version != PROTOCOL_VERSION {
                            fail_disconnect(format!(
                                "Protocol mismatch (host v{}, client v{}): update Remo Host and Android app to matching versions",
                                caps.protocol_version, PROTOCOL_VERSION
                            ));
                            break;
                        }
                        host_device_id = caps.device_id;
                        host_name = caps.device_name;
                        file_port = caps.file_port;
                        file_port_store.store(file_port, Ordering::Relaxed);
                        let host_codecs = caps
                            .hw_encoders
                            .iter()
                            .map(|c| c.as_txt_token())
                            .collect::<Vec<_>>()
                            .join(",");
                        callbacks.on_connected(host_name.clone(), host_codecs, paired);
                        if !paired {
                            callbacks.on_pairing_pin(sas_pin.clone());
                            let pair_req = ControlMessage::PairRequest {
                                device_id: identity.fingerprint_hex().chars().take(16).collect(),
                                device_name: device_name.clone(),
                            };
                            let mut w = writer.lock().await;
                            if let Err(e) = write_control_frame(&mut *w, &pair_req).await {
                                fail_disconnect(format!("PairRequest failed: {e}"));
                                break;
                            }
                        }
                    }
                    ControlMessage::PairResult {
                        paired: ok,
                        reason,
                    } => {
                        if ok {
                            // Не приймаємо спарювання, поки локальний користувач явно не підтвердив SAS PIN.
                            if !paired && !local_sas_confirmed.load(Ordering::SeqCst) {
                                callbacks.on_error(
                                    "Host sent PairResult before local PIN confirmation".into(),
                                );
                                continue;
                            }
                            let now = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let new_peer = TrustedPeer {
                                device_id: host_device_id.clone(),
                                device_name: host_name.clone(),
                                fingerprint_hex: host_fp_hex.clone(),
                                paired_at_unix: now,
                            };
                            let mut snapshot = peers.lock().await.clone();
                            let path = data_dir.join("peers.tsv");
                            let persist_res = match snapshot.add_trusted(new_peer.clone()) {
                                Ok(()) => tokio::task::spawn_blocking(move || snapshot.save(&path))
                                    .await
                                    .map_err(|e| format!("join error: {e}"))
                                    .and_then(|r| r.map_err(|e| e.to_string())),
                                Err(e) => Err(e.to_string()),
                            };
                            if !is_current() {
                                break;
                            }
                            if let Err(e) = persist_res {
                                let err_msg = format!("Failed to persist pairing: {e}");
                                callbacks.on_error(err_msg.clone());
                                callbacks.on_paired(false, err_msg);
                                continue;
                            }
                            if let Err(e) = peers.lock().await.add_trusted(new_peer) {
                                let err_msg = format!("Failed to persist pairing: {e}");
                                callbacks.on_error(err_msg.clone());
                                callbacks.on_paired(false, err_msg);
                                continue;
                            }
                            paired = true;
                            is_paired_store.store(true, Ordering::SeqCst);
                        }
                        callbacks.on_paired(ok, reason.unwrap_or_default());
                    }
                    ControlMessage::SessionReady {
                        session_id,
                        actual_config,
                        media_port,
                    } => {
                        if let Ok(mut prev_stop) = active_stream_stop.lock() {
                            if let Some(flag) = prev_stop.take() {
                                flag.store(true, Ordering::SeqCst);
                            }
                        }
                        let maybe_key = pending_keys.lock().ok().and_then(|mut q| q.pop_front());
                        let Some(key) = maybe_key else {
                            callbacks.on_error("Internal: missing ephemeral session key".into());
                            continue;
                        };
                        let host_addr = match parse_host_socket_addr(&host_ip_media, media_port) {
                            Ok(a) => a,
                            Err(e) => {
                                callbacks.on_error(e);
                                continue;
                            }
                        };
                        let bind_addr: SocketAddr = if host_addr.is_ipv6() {
                            "[::]:0".parse().unwrap()
                        } else {
                            "0.0.0.0:0".parse().unwrap()
                        };
                        let Ok(udp_sock) =
                            bind_udp_with_buffers(bind_addr, 4 * 1024 * 1024, 1024 * 1024)
                        else {
                            callbacks.on_error("Failed to bind UDP socket".into());
                            continue;
                        };

                        let sess_stop = Arc::new(AtomicBool::new(false));
                        let (sess_input_tx, sess_input_rx) =
                            mpsc::channel::<InputEvent>(INPUT_QUEUE_CAPACITY);
                        if let Ok(mut slot) = active_stream_stop.lock() {
                            *slot = Some(sess_stop.clone());
                        }
                        if let Ok(mut slot) = active_input_tx.lock() {
                            *slot = Some(sess_input_tx);
                        }
                        callbacks.on_stream_ready(
                            actual_config.codec.as_txt_token().to_string(),
                            actual_config.width,
                            actual_config.height,
                            actual_config.fps,
                        );
                        let cb_c = callbacks.clone();
                        let sess_stop_c = sess_stop.clone();
                        let media_fatal_tx_c = media_fatal_tx.clone();
                        tokio::spawn(async move {
                            run_client_media_loop(
                                udp_sock,
                                host_addr,
                                session_id,
                                key,
                                sess_stop_c,
                                sess_input_rx,
                                start_inst,
                                cb_c,
                                media_fatal_tx_c,
                            )
                            .await;
                        });
                    }
                    ControlMessage::SessionStop => {
                        if let Ok(mut prev_stop) = active_stream_stop.lock() {
                            if let Some(flag) = prev_stop.take() {
                                flag.store(true, Ordering::SeqCst);
                            }
                        }
                        if let Ok(mut slot) = active_input_tx.lock() {
                            *slot = None;
                        }
                    }
                    ControlMessage::ClipboardText { text, sha256_hex } => {
                        if text.len() > MAX_CLIPBOARD_BYTES {
                            callbacks.on_error("Clipboard text exceeds 128 KiB limit".into());
                            continue;
                        }
                        let computed = hex::encode(Sha256::digest(text.as_bytes()));
                        if !computed.eq_ignore_ascii_case(&sha256_hex) {
                            callbacks.on_error("Clipboard SHA-256 mismatch".into());
                            continue;
                        }
                        callbacks.on_clipboard(text);
                    }
                    ControlMessage::FileDecision {
                        transfer_id,
                        accepted,
                        file_token,
                    } => {
                        let maybe_path = pending_files
                            .lock()
                            .ok()
                            .and_then(|mut pf| pf.remove(&transfer_id));
                        if accepted {
                            if let (Some(token), Some(path)) = (file_token, maybe_path) {
                                let id_c = identity.clone();
                                let ip_c = host_ip_media.clone();
                                let fp_c = host_fp;
                                let cb_c = callbacks.clone();
                                let tid_c = transfer_id.clone();
                                let target_port = file_port;
                                let ut = tokio::spawn(async move {
                                    let res = async {
                                        let faddr = parse_host_socket_addr(&ip_c, target_port)?;
                                        let s = tokio::time::timeout(
                                            FILE_CONNECT_TIMEOUT,
                                            TcpStream::connect(faddr),
                                        )
                                        .await
                                        .map_err(|_| "File connect timed out".to_string())?
                                        .map_err(|e| format!("File socket connect failed: {e}"))?;
                                        let cfg = build_client_config(
                                            &id_c,
                                            TlsTrustMode::Pinned(vec![fp_c]),
                                        )
                                        .map_err(|e| format!("File TLS config failed: {e}"))?;
                                        let sni = ServerName::try_from("remo.local")
                                            .map_err(|_| "Invalid SNI".to_string())?;
                                        let mut ftls = tokio::time::timeout(
                                            FILE_CONNECT_TIMEOUT,
                                            TlsConnector::from(cfg).connect(sni, s),
                                        )
                                        .await
                                        .map_err(|_| "File TLS handshake timed out".to_string())?
                                        .map_err(|e| format!("File TLS handshake failed: {e}"))?;
                                        tokio::time::timeout(
                                            FILE_UPLOAD_TIMEOUT,
                                            send_file_stream(&mut ftls, &token, &path, |_, _| {}),
                                        )
                                        .await
                                        .map_err(|_| "File upload timed out".to_string())?
                                        .map_err(|e| format!("File upload failed: {e}"))?;
                                        Ok::<(), String>(())
                                    }
                                    .await;
                                    if let Err(err) = res {
                                        cb_c.on_file_done(tid_c, false, err);
                                    }
                                });
                                if let Ok(mut list) = upload_tasks.lock() {
                                    list.retain(|h| !h.is_finished());
                                    list.push(ut);
                                }
                            }
                        } else {
                            callbacks.on_file_done(
                                transfer_id,
                                false,
                                "File transfer rejected by host".into(),
                            );
                        }
                    }
                    ControlMessage::FileComplete {
                        transfer_id,
                        verified_ok,
                        error,
                    } => {
                        if let Ok(mut pf) = pending_files.lock() {
                            pf.remove(&transfer_id);
                        }
                        callbacks.on_file_done(
                            transfer_id,
                            verified_ok,
                            error.unwrap_or_else(|| {
                                if verified_ok {
                                    "ok".into()
                                } else {
                                    "verification failed".into()
                                }
                            }),
                        );
                    }
                    ControlMessage::FileCancel { transfer_id } => {
                        if let Ok(mut pf) = pending_files.lock() {
                            pf.remove(&transfer_id);
                        }
                        callbacks.on_file_done(transfer_id, false, "cancelled".into());
                    }
                    ControlMessage::Error { code, message } => {
                        if code == "UNPAIRED" {
                            if let Ok(mut q) = pending_keys.lock() {
                                q.clear();
                            }
                            let store_was_paired = is_paired_store.swap(false, Ordering::SeqCst);
                            let was_paired = paired || store_was_paired;
                            paired = false;
                            if was_paired {
                                local_sas_confirmed.store(false, Ordering::SeqCst);
                                let path = data_dir.join("peers.tsv");
                                let snapshot = {
                                    let mut p = peers.lock().await;
                                    if p.remove_by_fingerprint(&host_fp_hex) {
                                        Some(p.clone())
                                    } else {
                                        None
                                    }
                                };
                                if let Some(snap) = snapshot {
                                    match tokio::task::spawn_blocking(move || snap.save(&path)).await
                                    {
                                        Ok(Ok(())) => {}
                                        Ok(Err(e)) => {
                                            callbacks.on_error(format!(
                                                "Failed to persist unpairing: {e}"
                                            ));
                                        }
                                        Err(e) => {
                                            callbacks.on_error(format!(
                                                "Failed to persist unpairing: {e}"
                                            ));
                                        }
                                    }
                                }
                                if !is_current() {
                                    break;
                                }
                                callbacks.on_paired(false, message.clone());
                            }
                        } else if code == "VERSION_MISMATCH" {
                            fail_disconnect(format!(
                                "Protocol mismatch — update Remo Host and Android app to matching versions ({message})"
                            ));
                            break;
                        } else if is_session_start_error_code(&code) {
                            if let Ok(mut q) = pending_keys.lock() {
                                q.pop_front();
                            }
                        }
                        callbacks.on_error(message);
                    }
                    _ => {}
                }
            }

            if let Ok(mut prev_stop) = active_stream_stop.lock() {
                if let Some(flag) = prev_stop.take() {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            if let Ok(mut slot) = active_input_tx.lock() {
                *slot = None;
            }
            drop(send_task_guard);
        });

        self.conn_task = Some(handle);
    }

    pub fn confirm_pairing(&mut self, accepted: bool) {
        let sas_pin = self
            .last_sas_pin
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        if accepted {
            self.local_sas_confirmed.store(true, Ordering::SeqCst);
            if !self.send_control(ControlMessage::PairSasConfirm { sas_pin, accepted: true }) {
                self.local_sas_confirmed.store(false, Ordering::SeqCst);
            }
        } else {
            self.local_sas_confirmed.store(false, Ordering::SeqCst);
            let tx_opt = self.ctl_tx.take();
            let old_conn_task = self.conn_task.take();
            let cb = self.active_callbacks.lock().ok().and_then(|g| g.clone());
            self.disconnect();
            if let Some(tx) = tx_opt {
                self.rt.spawn(async move {
                    let sent = matches!(
                        tokio::time::timeout(
                            Duration::from_millis(300),
                            tx.send(ControlMessage::PairSasConfirm {
                                sas_pin,
                                accepted: false,
                            }),
                        )
                        .await,
                        Ok(Ok(()))
                    );
                    drop(tx);
                    if sent {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    if let Some(handle) = old_conn_task {
                        handle.abort();
                    }
                });
            } else if let Some(handle) = old_conn_task {
                handle.abort();
            }
            if let Some(c) = cb {
                c.on_disconnected("pairing rejected".into());
            }
        }
    }

    pub fn forget_current_host(&mut self) {
        let fp = self.active_host_fp.lock().ok().and_then(|g| g.clone());
        if let Some(fp_hex) = fp {
            let peers = self.peers.clone();
            let path = self.data_dir.join("peers.tsv");
            let tx = self.forget_in_flight_tx.clone();
            tx.send_modify(|n| *n += 1);
            self.rt.spawn(async move {
                struct InFlightGuard(watch::Sender<usize>);
                impl Drop for InFlightGuard {
                    fn drop(&mut self) {
                        self.0.send_modify(|n| *n = n.saturating_sub(1));
                    }
                }
                let _guard = InFlightGuard(tx);
                let snapshot = {
                    let mut p = peers.lock().await;
                    if p.remove_by_fingerprint(&fp_hex) {
                        Some(p.clone())
                    } else {
                        None
                    }
                };
                if let Some(snap) = snapshot {
                    let _ = tokio::task::spawn_blocking(move || snap.save(&path)).await;
                }
            });
        }
        let cb = self.active_callbacks.lock().ok().and_then(|g| g.clone());
        self.disconnect();
        if let Some(c) = cb {
            c.on_disconnected("host forgotten — reconnect to pair again".into());
        }
    }

    pub fn force_idr(&self) {
        self.send_control(ControlMessage::ForceIdr);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_stream(
        &mut self,
        display_index: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        codec: VideoCodec,
        audio_enabled: bool,
        fec_percent: u8,
    ) {
        let Some(tx) = self.ctl_tx.as_ref() else {
            return;
        };
        if !self.is_paired.load(Ordering::SeqCst) {
            self.emit_error("Pair device before starting stream".into());
            return;
        }
        let mut session_key = [0u8; 32];
        rand::rng().fill(&mut session_key);
        let config = StreamConfig {
            codec,
            display_index,
            width,
            height,
            fps,
            bitrate_kbps,
            audio_enabled,
            audio_bitrate_kbps: 384,
            initial_fec_percent: fec_percent,
            capture_cursor: true,
        };
        let msg = ControlMessage::SessionStart {
            config,
            session_key,
        };
        let send_err = match self.pending_session_keys.lock() {
            Ok(mut pk) => {
                pk.push_back(session_key);
                match tx.try_send(msg) {
                    Ok(()) => None,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        pk.pop_back();
                        Some("Control channel busy; could not start stream")
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        pk.pop_back();
                        Some("Control channel closed; could not start stream")
                    }
                }
            }
            Err(_) => Some("Internal session key lock error"),
        };
        if let Some(err) = send_err {
            self.emit_error(err.into());
        }
    }

    pub fn stop_stream(&mut self) {
        if let Ok(mut slot) = self.active_stream_stop.lock() {
            if let Some(flag) = slot.take() {
                flag.store(true, Ordering::SeqCst);
            }
        }
        if let Ok(mut slot) = self.active_input_tx.lock() {
            *slot = None;
        }
        self.send_control(ControlMessage::SessionStop);
    }

    pub fn send_input(&self, ev: InputEvent) {
        if let Ok(slot) = self.active_input_tx.lock() {
            if let Some(tx) = slot.as_ref() {
                let _ = tx.try_send(ev);
            }
        }
    }

    pub fn send_clipboard(&self, text: String) {
        if text.len() > MAX_CLIPBOARD_BYTES {
            self.emit_error("Clipboard text exceeds 128 KiB limit".into());
            return;
        }
        let sha256_hex = hex::encode(Sha256::digest(text.as_bytes()));
        self.send_control(ControlMessage::ClipboardText { text, sha256_hex });
    }

    pub fn send_media(&self, cmd: MediaCommand) {
        self.send_control(ControlMessage::MediaCommand(cmd));
    }

    pub fn send_power(&self, cmd: PowerCommand) {
        self.send_control(ControlMessage::PowerCommand(cmd));
    }

    pub fn send_notification(&self, ev: NotificationEvent) {
        self.send_control(ControlMessage::Notification(ev));
    }

    /// Асинхронно обчислює SHA-256 на blocking-пулі та надсилає FileOffer із перевіркою `conn_gen`.
    pub fn offer_file(
        &self,
        file_path: PathBuf,
        transfer_id: String,
        mime_type: String,
    ) -> Result<(), String> {
        let Some(tx) = self.ctl_tx.clone() else {
            return Err("not connected".into());
        };
        if !file_path.is_file() {
            return Err("path is not a regular file".into());
        }
        let my_gen = self.conn_gen.load(Ordering::SeqCst);
        let gen_ref = self.conn_gen.clone();
        let pf = self.pending_file_paths.clone();
        let cb = self.active_callbacks.lock().ok().and_then(|g| g.clone());
        self.rt.spawn_blocking(move || {
            use std::io::Read;
            let fail = |msg: String| {
                if gen_ref.load(Ordering::SeqCst) == my_gen {
                    if let Some(c) = cb.as_ref() {
                        c.on_file_done(transfer_id.clone(), false, msg);
                    }
                }
            };
            let meta = match std::fs::metadata(&file_path) {
                Ok(m) => m,
                Err(e) => return fail(format!("File metadata error: {e}")),
            };
            if !meta.is_file() {
                return fail("Path is not a regular file".into());
            }
            if meta.len() > remo_transport::MAX_FILE_TRANSFER_BYTES {
                return fail(format!(
                    "File exceeds maximum allowed size ({} bytes)",
                    remo_transport::MAX_FILE_TRANSFER_BYTES
                ));
            }
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin")
                .to_string();
            let mut file = match std::fs::File::open(&file_path) {
                Ok(f) => f,
                Err(e) => return fail(format!("File open error: {e}")),
            };
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if gen_ref.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => hasher.update(&buf[..n]),
                    Err(e) => return fail(format!("File read error: {e}")),
                }
            }
            if gen_ref.load(Ordering::SeqCst) != my_gen {
                return;
            }
            let sha256_hex = hex::encode(hasher.finalize());
            let inserted = match pf.lock() {
                Ok(mut map) => {
                    if gen_ref.load(Ordering::SeqCst) == my_gen {
                        map.insert(transfer_id.clone(), file_path);
                        true
                    } else {
                        false
                    }
                }
                Err(_) => return fail("Internal file map lock error".into()),
            };
            if !inserted {
                return;
            }
            if tx
                .blocking_send(ControlMessage::FileOffer(FileOffer {
                    transfer_id: transfer_id.clone(),
                    file_name,
                    size_bytes: meta.len(),
                    sha256_hex,
                    mime_type,
                }))
                .is_err()
            {
                if let Ok(mut map) = pf.lock() {
                    map.remove(&transfer_id);
                }
                fail("Control channel closed".into());
            }
        });
        Ok(())
    }

    pub fn send_gamepad(&self, state: GamepadState) {
        self.send_input(InputEvent::Gamepad(state));
    }

    pub fn disconnect(&mut self) {
        self.conn_gen.fetch_add(1, Ordering::SeqCst);
        self.is_paired.store(false, Ordering::SeqCst);
        self.local_sas_confirmed.store(false, Ordering::SeqCst);
        // Clear ctl_tx before stop_stream so disconnect doesn't queue a doomed SessionStop
        // or emit a spurious "Control channel busy/closed" error before aborting conn_task.
        self.ctl_tx = None;
        self.stop_stream();
        if let Some(handle) = self.conn_task.take() {
            handle.abort();
        }
        if let Ok(mut uploads) = self.upload_tasks.lock() {
            for h in uploads.drain(..) {
                h.abort();
            }
        }
        if let Ok(mut pk) = self.pending_session_keys.lock() {
            pk.clear();
        }
        if let Ok(mut pf) = self.pending_file_paths.lock() {
            pf.clear();
        }
        if let Ok(mut sas) = self.last_sas_pin.lock() {
            sas.clear();
        }
        if let Ok(mut fp) = self.active_host_fp.lock() {
            *fp = None;
        }
        if let Ok(mut cb) = self.active_callbacks.lock() {
            *cb = None;
        }
    }

    #[allow(dead_code)]
    pub fn file_port(&self) -> u16 {
        self.file_port.load(Ordering::Relaxed)
    }
}

fn bind_udp_with_buffers(
    addr: SocketAddr,
    recv_buf: usize,
    send_buf: usize,
) -> std::io::Result<UdpSocket> {
    let domain = if addr.is_ipv6() {
        socket2::Domain::IPV6
    } else {
        socket2::Domain::IPV4
    };
    let sock = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // Best-effort: на Android/Linux kernel може обмежити розмір через rmem_max/wmem_max.
    let _ = sock.set_recv_buffer_size(recv_buf);
    let _ = sock.set_send_buffer_size(send_buf);
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_sock)
}

#[allow(clippy::too_many_arguments)]
async fn run_client_media_loop(
    sock: UdpSocket,
    host_addr: SocketAddr,
    session_id: u32,
    session_key: [u8; 32],
    stop: Arc<AtomicBool>,
    mut input_rx: mpsc::Receiver<InputEvent>,
    start_inst: Instant,
    callbacks: Arc<dyn ClientCallbacks>,
    media_fatal_tx: mpsc::Sender<(Arc<AtomicBool>, String)>,
) {
    let mut cipher = PacketCipher::new(&session_key, session_id, false);
    let mut reassembler = FrameReassembler::new();
    let mut coalescer = InputCoalescer::new();
    let mut input_seq: u64 = 1;
    let mut fb_seq: u64 = 1;
    let mut recv_buf = [0u8; 2048];
    let mut plain = Vec::with_capacity(2048);
    let mut pcm = Vec::with_capacity(2048);
    let mut wire = Vec::with_capacity(1200);
    let mut last_rtt_ms: u32 = 0;
    let mut prev_rtt_us: Option<u64> = None;
    let mut jitter_us: f64 = 0.0;
    let mut prev_completed: u64 = 0;
    let mut prev_dropped: u32 = 0;
    let mut consecutive_recv_errs: u32 = 0;
    let mut decrypt_err_count: u64 = 0;
    let mut last_decrypt_warn: Option<Instant> = None;
    let mut logged_first_frame = false;

    let mut hb_interval = tokio::time::interval(Duration::from_millis(120));
    let mut stats_interval = tokio::time::interval(Duration::from_secs(1));
    let mut fb_buf = [0u8; 64];

    let init_hb = coalescer.heartbeat_packet(start_inst.elapsed().as_micros() as u64);
    send_input_packet(
        &sock,
        host_addr,
        &cipher,
        session_id,
        &mut input_seq,
        init_hb.pressed_mouse_mask,
        &init_hb,
        &mut wire,
    )
    .await;
    let mut last_input_sent = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        tokio::select! {
            recv = sock.recv_from(&mut recv_buf) => {
                let (n, _) = match recv {
                    Ok(pair) => {
                        consecutive_recv_errs = 0;
                        pair
                    }
                    Err(e) => {
                        consecutive_recv_errs += 1;
                        if consecutive_recv_errs >= 20 {
                            let msg = format!("UDP media socket failed repeatedly: {e}");
                            log_platform(true, "RemoClient", &msg);
                            let _ = media_fatal_tx.try_send((stop.clone(), msg));
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue;
                    }
                };
                let hdr = match cipher.open(&recv_buf[..n], &mut plain) {
                    Ok(h) => h,
                    Err(err) => {
                        decrypt_err_count = decrypt_err_count.saturating_add(1);
                        let should_log = last_decrypt_warn
                            .map(|t| t.elapsed() >= Duration::from_secs(2))
                            .unwrap_or(true);
                        if should_log {
                            last_decrypt_warn = Some(Instant::now());
                            let msg = format!(
                                "UDP packet decrypt/header failed ({decrypt_err_count} total, len={n}): {err}"
                            );
                            log_platform(false, "RemoClient", &msg);
                            if decrypt_err_count >= 10 && reassembler.total_completed_frames == 0 {
                                callbacks.on_error(msg);
                            }
                        }
                        continue;
                    }
                };
                match hdr.channel {
                    ChannelType::Video => {
                        let (maybe_frame, need_idr) = reassembler.push_shard(&hdr, &plain, Instant::now());
                        if let Some(frame) = maybe_frame {
                            if !logged_first_frame {
                                logged_first_frame = true;
                                log_platform(
                                    false,
                                    "RemoClient",
                                    &format!(
                                        "First video frame reassembled: id={} keyframe={} bytes={}",
                                        frame.frame_id,
                                        frame.keyframe,
                                        frame.data.len()
                                    ),
                                );
                            }
                            callbacks.on_video_frame(&frame.data, frame.keyframe);
                        }
                        if need_idr {
                            let fb = FeedbackEvent::RequestIdr {
                                last_good_frame_id: reassembler.last_completed_frame_id(),
                            };
                            if let Ok(p) = postcard::to_slice(&fb, &mut fb_buf) {
                                let h = UdpHeader::new(ChannelType::Feedback, 0, session_id, fb_seq, 0, 0, 1, 0, p.len() as u16);
                                fb_seq += 1;
                                if cipher.seal(&h, p, &mut wire).is_ok() {
                                    let _ = sock.send_to(&wire, host_addr).await;
                                }
                            }
                        }
                    }
                    ChannelType::Audio => {
                        decode_stereo_block(&plain, &mut pcm);
                        if !pcm.is_empty() {
                            callbacks.on_audio_pcm(&pcm);
                        }
                    }
                    ChannelType::Feedback => {
                        if let Ok(fb) = postcard::from_bytes::<FeedbackEvent>(&plain) {
                            match fb {
                                FeedbackEvent::Rumble { slot, large_motor, small_motor } => {
                                    callbacks.on_rumble(slot, large_motor, small_motor);
                                }
                                FeedbackEvent::Pong { echoed_timestamp_us } => {
                                    let now_us = start_inst.elapsed().as_micros() as u64;
                                    let rtt_us = now_us.saturating_sub(echoed_timestamp_us);
                                    if let Some(prev) = prev_rtt_us {
                                        let diff = rtt_us.abs_diff(prev) as f64;
                                        jitter_us += (diff - jitter_us) / 16.0;
                                    }
                                    prev_rtt_us = Some(rtt_us);
                                    last_rtt_ms = (rtt_us / 1000) as u32;
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            ev = input_rx.recv() => {
                match ev {
                    Some(event) => {
                        let _urgent = coalescer.push(event);
                        while let Ok(more) = input_rx.try_recv() {
                            coalescer.push(more);
                        }
                        if let Some((start_mask, pkt)) = coalescer.drain_packet_with_start_mask(start_inst.elapsed().as_micros() as u64) {
                            send_input_packet(&sock, host_addr, &cipher, session_id, &mut input_seq, start_mask, &pkt, &mut wire).await;
                            last_input_sent = Instant::now();
                        }
                    }
                    None => break,
                }
            }
            _ = hb_interval.tick() => {
                if last_input_sent.elapsed() >= Duration::from_millis(100) {
                    let hb = coalescer.heartbeat_packet(start_inst.elapsed().as_micros() as u64);
                    send_input_packet(&sock, host_addr, &cipher, session_id, &mut input_seq, hb.pressed_mouse_mask, &hb, &mut wire).await;
                    last_input_sent = Instant::now();
                }
            }
            _ = stats_interval.tick() => {
                let ping = FeedbackEvent::Ping {
                    timestamp_us: start_inst.elapsed().as_micros() as u64,
                };
                if let Ok(p) = postcard::to_slice(&ping, &mut fb_buf) {
                    let h = UdpHeader::new(ChannelType::Feedback, 0, session_id, fb_seq, 0, 0, 1, 0, p.len() as u16);
                    fb_seq += 1;
                    if cipher.seal(&h, p, &mut wire).is_ok() {
                        let _ = sock.send_to(&wire, host_addr).await;
                    }
                }
                let d_ok = reassembler.total_completed_frames.saturating_sub(prev_completed);
                let d_drop = reassembler.dropped_frames.saturating_sub(prev_dropped) as u64;
                prev_completed = reassembler.total_completed_frames;
                prev_dropped = reassembler.dropped_frames;
                let total = d_ok + d_drop;
                let loss_permille = (d_drop * 1000)
                    .checked_div(total)
                    .unwrap_or(0)
                    .min(1000) as u16;
                let stats_fb = FeedbackEvent::ReceiverStats {
                    last_frame_id: reassembler.last_completed_frame_id(),
                    loss_permille,
                    fec_recovered_frames: reassembler.fec_recovered_frames,
                    dropped_frames: reassembler.dropped_frames,
                    jitter_us: jitter_us.round().clamp(0.0, u32::MAX as f64) as u32,
                };
                if let Ok(p) = postcard::to_slice(&stats_fb, &mut fb_buf) {
                    let h = UdpHeader::new(ChannelType::Feedback, 0, session_id, fb_seq, 0, 0, 1, 0, p.len() as u16);
                    fb_seq += 1;
                    if cipher.seal(&h, p, &mut wire).is_ok() {
                        let _ = sock.send_to(&wire, host_addr).await;
                    }
                }
                callbacks.on_stats(last_rtt_ms, reassembler.fec_recovered_frames, reassembler.dropped_frames);
            }
        }
    }
}

fn mask_after_events(mut mask: u8, events: &[InputEvent]) -> u8 {
    for ev in events {
        if let InputEvent::MouseButton { button, down } = *ev {
            if down {
                mask |= button;
            } else {
                mask &= !button;
            }
        }
    }
    mask
}

/// Розбиває переповнений `InputPacket` на чанки з точним `pressed_mouse_mask` від `start_mask`.
fn split_input_packet_with_masks(start_mask: u8, pkt: &InputPacket) -> Vec<InputPacket> {
    let mut out = Vec::new();
    let mut stack = vec![(start_mask, pkt.events.clone())];
    while let Some((chunk_start_mask, events)) = stack.pop() {
        let end_mask = mask_after_events(chunk_start_mask, &events);
        let chunk = InputPacket {
            client_timestamp_us: pkt.client_timestamp_us,
            pressed_mouse_mask: end_mask,
            events,
        };
        let Ok(payload) = postcard::to_stdvec(&chunk) else {
            continue;
        };
        if payload.len() > MAX_SHARD_PAYLOAD_BYTES && chunk.events.len() > 1 {
            let mid = chunk.events.len() / 2;
            let right = chunk.events[mid..].to_vec();
            let left = chunk.events[..mid].to_vec();
            let mid_mask = mask_after_events(chunk_start_mask, &left);
            stack.push((mid_mask, right));
            stack.push((chunk_start_mask, left));
            continue;
        }
        if payload.len() > MAX_SHARD_PAYLOAD_BYTES {
            continue;
        }
        out.push(chunk);
    }
    out
}

/// Відправляє `InputPacket`, розбиваючи переповнений пакет із точним перерахунком `pressed_mouse_mask`.
#[allow(clippy::too_many_arguments)]
async fn send_input_packet(
    sock: &UdpSocket,
    host_addr: SocketAddr,
    cipher: &PacketCipher,
    session_id: u32,
    seq: &mut u64,
    start_mask: u8,
    pkt: &InputPacket,
    wire: &mut Vec<u8>,
) {
    for chunk in split_input_packet_with_masks(start_mask, pkt) {
        let Ok(payload) = postcard::to_stdvec(&chunk) else {
            continue;
        };
        let h = UdpHeader::new(
            ChannelType::Input,
            0,
            session_id,
            *seq,
            0,
            0,
            1,
            0,
            payload.len() as u16,
        );
        *seq += 1;
        if cipher.seal(&h, &payload, wire).is_ok() {
            let _ = sock.send_to(wire, host_addr).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remo_proto::input::mouse_btn;

    #[test]
    fn parses_ipv4_and_ipv6_with_zone() {
        assert_eq!(
            parse_host_socket_addr("192.168.1.50", 48900).unwrap(),
            "192.168.1.50:48900".parse().unwrap()
        );
        assert_eq!(
            parse_host_socket_addr("[::1]", 48900).unwrap(),
            "[::1]:48900".parse().unwrap()
        );
        let numeric = parse_host_socket_addr("fe80::1%12", 48901).unwrap();
        match numeric {
            SocketAddr::V6(v6) => {
                assert_eq!(*v6.ip(), "fe80::1".parse::<Ipv6Addr>().unwrap());
                assert_eq!(v6.port(), 48901);
                assert_eq!(v6.scope_id(), 12);
            }
            _ => panic!("expected IPv6"),
        }
        let bracketed = parse_host_socket_addr("[fe80::2%7]", 48902).unwrap();
        match bracketed {
            SocketAddr::V6(v6) => assert_eq!(v6.scope_id(), 7),
            _ => panic!("expected IPv6"),
        }
        assert!(parse_host_socket_addr("fe80::1%", 48901).is_err());
        assert!(parse_host_socket_addr("fe80::1%definitely_no_such_if_999", 48901).is_err());
    }

    #[test]
    fn split_input_packet_preserves_mouse_mask_with_duplicate_events() {
        let mut events = vec![
            InputEvent::MouseButton {
                button: mouse_btn::LEFT,
                down: true,
            },
            InputEvent::MouseButton {
                button: mouse_btn::LEFT,
                down: false,
            },
        ];
        // Pad enough events to force splitting over MAX_SHARD_PAYLOAD_BYTES.
        for i in 0..400 {
            events.push(InputEvent::MouseMoveRelative {
                dx: (i % 7) as i16,
                dy: 1,
            });
        }
        let pkt = InputPacket {
            client_timestamp_us: 99,
            pressed_mouse_mask: 0,
            events,
        };
        // Initial mask was LEFT, followed by redundant DOWN then UP -> first chunk end must be 0,
        // NOT computed via broken reverse-fold which wrongly assumes start_mask=0.
        let chunks = split_input_packet_with_masks(mouse_btn::LEFT, &pkt);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks.last().unwrap().pressed_mouse_mask, 0);

        let mut events2 = vec![InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: false,
        }];
        for _ in 0..400 {
            events2.push(InputEvent::MouseMoveRelative { dx: 1, dy: 0 });
        }
        let pkt2 = InputPacket {
            client_timestamp_us: 100,
            pressed_mouse_mask: 0,
            events: events2,
        };
        // Initial mask was 0, redundant UP -> every chunk must keep mask 0 (no phantom LEFT press).
        let chunks2 = split_input_packet_with_masks(0, &pkt2);
        assert!(chunks2.len() >= 2);
        for ch in chunks2 {
            assert_eq!(ch.pressed_mouse_mask, 0);
        }
    }

    #[test]
    fn start_stream_unpaired_or_closed_does_not_leak_session_key() {
        let dir = std::env::temp_dir().join(format!("remo_eng_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut eng = ClientEngine::new(dir.clone(), "Test".into()).unwrap();
        let (tx, _rx) = mpsc::channel(1);
        eng.ctl_tx = Some(tx);

        // Unpaired -> must refuse without pushing key.
        eng.start_stream(0, 1280, 720, 60, 10_000, VideoCodec::H264, false, 15);
        assert!(eng.pending_session_keys.lock().unwrap().is_empty());

        // Paired but closed receiver -> must roll back key.
        let (tx2, rx2) = mpsc::channel(1);
        drop(rx2);
        eng.ctl_tx = Some(tx2);
        eng.is_paired.store(true, Ordering::SeqCst);
        eng.start_stream(0, 1280, 720, 60, 10_000, VideoCodec::H264, false, 15);
        assert!(eng.pending_session_keys.lock().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_clipboard_rejects_oversized_payload() {
        use std::sync::atomic::AtomicUsize;
        struct ErrCounter(Arc<AtomicUsize>);
        impl ClientCallbacks for ErrCounter {
            fn on_connected(&self, _: String, _: String, _: bool) {}
            fn on_pairing_pin(&self, _: String) {}
            fn on_paired(&self, _: bool, _: String) {}
            fn on_stream_ready(&self, _: String, _: u32, _: u32, _: u32) {}
            fn on_video_frame(&self, _: &[u8], _: bool) {}
            fn on_audio_pcm(&self, _: &[i16]) {}
            fn on_rumble(&self, _: u8, _: u8, _: u8) {}
            fn on_stats(&self, _: u32, _: u32, _: u32) {}
            fn on_clipboard(&self, _: String) {}
            fn on_file_done(&self, _: String, _: bool, _: String) {}
            fn on_error(&self, _: String) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn on_disconnected(&self, _: String) {}
        }

        let dir = std::env::temp_dir().join(format!("remo_clip_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut eng = ClientEngine::new(dir.clone(), "Test".into()).unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        eng.ctl_tx = Some(tx);
        let errs = Arc::new(AtomicUsize::new(0));
        *eng.active_callbacks.lock().unwrap() = Some(Arc::new(ErrCounter(errs.clone())));

        eng.send_clipboard("a".repeat(MAX_CLIPBOARD_BYTES + 1));
        assert_eq!(errs.load(Ordering::SeqCst), 1);
        assert!(rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirm_pairing_rolls_back_flag_when_control_channel_closed() {
        let dir = std::env::temp_dir().join(format!("remo_confirm_rb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut eng = ClientEngine::new(dir.clone(), "Test".into()).unwrap();
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        eng.ctl_tx = Some(tx);

        eng.confirm_pairing(true);
        assert!(!eng.local_sas_confirmed.load(Ordering::SeqCst));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forget_in_flight_waits_even_after_aborted_intermediate_connect() {
        let dir = std::env::temp_dir().join(format!("remo_forget_race_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut eng = ClientEngine::new(dir.clone(), "Test".into()).unwrap();
        let fp = "ab".repeat(32);
        let peer = TrustedPeer {
            device_id: "h1".into(),
            device_name: "Host".into(),
            fingerprint_hex: fp.clone(),
            paired_at_unix: 1,
        };
        eng.rt.block_on(async {
            eng.peers.lock().await.add_trusted(peer).unwrap();
        });
        *eng.active_host_fp.lock().unwrap() = Some(fp.clone());

        // Hold peers mutex so forget task stays in-flight.
        let guard = eng.rt.block_on(eng.peers.clone().lock_owned());
        eng.forget_current_host();
        assert_eq!(*eng.forget_in_flight_rx.borrow(), 1);

        // Simulate an intermediate aborted connect() -> must NOT drop tracking of in-flight forget.
        let mut rx_waiter = eng.forget_in_flight_rx.clone();
        let waiter = eng.rt.spawn(async move {
            let _ = rx_waiter.wait_for(|&n| n == 0).await;
        });
        eng.disconnect();
        assert_eq!(*eng.forget_in_flight_rx.borrow(), 1);

        drop(guard);
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .unwrap()
                .unwrap();
            assert!(!eng.peers.lock().await.is_trusted_bytes(&[0xAB; 32]));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abort_on_drop_aborts_inner_task_when_outer_aborted() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
            let (inner_started_tx, inner_started_rx) = tokio::sync::oneshot::channel::<()>();
            let (outer_ready_tx, outer_ready_rx) = tokio::sync::oneshot::channel::<()>();
            let outer = tokio::spawn(async move {
                struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
                impl Drop for DropSignal {
                    fn drop(&mut self) {
                        if let Some(tx) = self.0.take() {
                            let _ = tx.send(());
                        }
                    }
                }
                let inner = tokio::spawn(async move {
                    let _sig = DropSignal(Some(dropped_tx));
                    let _ = inner_started_tx.send(());
                    std::future::pending::<()>().await;
                });
                let _guard = AbortOnDrop(inner);
                let _ = outer_ready_tx.send(());
                std::future::pending::<()>().await;
            });

            outer_ready_rx.await.unwrap();
            inner_started_rx.await.unwrap();
            outer.abort();
            let _ = outer.await;
            tokio::time::timeout(Duration::from_secs(2), dropped_rx)
                .await
                .expect("inner task was not aborted when outer task aborted")
                .unwrap();
        });
    }

    #[test]
    fn unpaired_error_calls_on_paired_false_and_resets_pairing_state() {
        use remo_crypto::build_server_config;
        use remo_proto::codec::HostCapabilities;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        #[derive(Default)]
        struct RecordedEvents {
            paired: StdMutex<Vec<(bool, String)>>,
            errors: StdMutex<Vec<String>>,
            connected: tokio::sync::Notify,
            got_paired: tokio::sync::Notify,
        }
        struct RecordingCallbacks(Arc<RecordedEvents>);
        impl ClientCallbacks for RecordingCallbacks {
            fn on_connected(&self, _: String, _: String, _: bool) {
                self.0.connected.notify_one();
            }
            fn on_pairing_pin(&self, _: String) {}
            fn on_paired(&self, success: bool, reason: String) {
                self.0.paired.lock().unwrap().push((success, reason));
                self.0.got_paired.notify_one();
            }
            fn on_stream_ready(&self, _: String, _: u32, _: u32, _: u32) {}
            fn on_video_frame(&self, _: &[u8], _: bool) {}
            fn on_audio_pcm(&self, _: &[i16]) {}
            fn on_rumble(&self, _: u8, _: u8, _: u8) {}
            fn on_stats(&self, _: u32, _: u32, _: u32) {}
            fn on_clipboard(&self, _: String) {}
            fn on_file_done(&self, _: String, _: bool, _: String) {}
            fn on_error(&self, msg: String) {
                self.0.errors.lock().unwrap().push(msg);
            }
            fn on_disconnected(&self, _: String) {}
        }

        let base = std::env::temp_dir().join(format!("remo_unpaired_cb_{}", std::process::id()));
        let host_dir = base.join("host");
        let cli_dir = base.join("cli");
        let _ = std::fs::remove_dir_all(&base);

        let host_id = DeviceIdentity::load_or_create(&host_dir, "TestHost").unwrap();
        let host_fp = host_id.fingerprint_hex();
        let mut eng = ClientEngine::new(cli_dir.clone(), "TestClient".into()).unwrap();
        eng.rt.block_on(async {
            let mut p = eng.peers.lock().await;
            p.add_trusted(TrustedPeer {
                device_id: "host1".into(),
                device_name: "TestHost".into(),
                fingerprint_hex: host_fp.clone(),
                paired_at_unix: 1,
            })
            .unwrap();
            p.save(&cli_dir.join("peers.tsv")).unwrap();
        });

        let (listener, port) = eng.rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            (l, port)
        });
        let send_unpaired = Arc::new(tokio::sync::Notify::new());
        let send_unpaired_srv = send_unpaired.clone();
        let srv_cfg = build_server_config(&host_id, TlsTrustMode::PairingTofu).unwrap();
        let srv_task = eng.rt.spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut tls = TlsAcceptor::from(srv_cfg).accept(sock).await.unwrap();
            let _hello = read_control_frame(&mut tls).await.unwrap();
            write_control_frame(
                &mut tls,
                &ControlMessage::HostHello(HostCapabilities {
                    device_id: "host1".into(),
                    device_name: "TestHost".into(),
                    protocol_version: PROTOCOL_VERSION,
                    hw_encoders: vec![VideoCodec::H264],
                    has_audio: false,
                    has_gamepad_driver: false,
                    power_control_enabled: false,
                    media_port: 48901,
                    file_port: 48902,
                    displays: vec![],
                }),
            )
            .await
            .unwrap();
            send_unpaired_srv.notified().await;
            write_control_frame(
                &mut tls,
                &ControlMessage::Error {
                    code: "UNPAIRED".into(),
                    message: "revoked by host".into(),
                },
            )
            .await
            .unwrap();
            // Send a spoofed PairResult right after UNPAIRED; client must reject it because
            // local `paired` and `local_sas_confirmed` must both have been reset.
            write_control_frame(
                &mut tls,
                &ControlMessage::PairResult {
                    paired: true,
                    reason: None,
                },
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let events = Arc::new(RecordedEvents::default());
        eng.connect(
            "127.0.0.1".into(),
            port,
            "h264".into(),
            Arc::new(RecordingCallbacks(events.clone())),
        );
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), events.connected.notified())
                .await
                .expect("timed out waiting for on_connected");
        });
        // Set local_sas_confirmed after connect() cleared it, to verify UNPAIRED clears it too.
        eng.local_sas_confirmed.store(true, Ordering::SeqCst);
        send_unpaired.notify_one();
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), events.got_paired.notified())
                .await
                .expect("timed out waiting for on_paired(false, ...)");
            tokio::time::sleep(Duration::from_millis(100)).await;
        });

        assert!(!eng.is_paired.load(Ordering::SeqCst));
        assert!(!eng.local_sas_confirmed.load(Ordering::SeqCst));
        let persisted = PeerStore::load(&cli_dir.join("peers.tsv")).unwrap();
        let host_fp_bytes: [u8; 32] = hex::decode(&host_fp).unwrap().try_into().unwrap();
        assert!(
            !persisted.is_trusted_bytes(&host_fp_bytes),
            "revoked host fingerprint must be removed from peers.tsv"
        );
        let paired_calls = events.paired.lock().unwrap().clone();
        assert_eq!(paired_calls, vec![(false, "revoked by host".to_string())]);
        let errors = events.errors.lock().unwrap().clone();
        assert!(errors.iter().any(|e| e == "revoked by host"));
        assert!(errors
            .iter()
            .any(|e| e.contains("before local PIN confirmation")));

        eng.disconnect();
        let _ = eng.rt.block_on(srv_task);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn confirm_pairing_false_sends_rejection_and_aborts_connection() {
        use remo_crypto::build_server_config;
        use remo_proto::codec::HostCapabilities;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        #[derive(Default)]
        struct PairEvents {
            pin_ready: tokio::sync::Notify,
            disconnected: StdMutex<Option<String>>,
        }
        struct PairCallbacks(Arc<PairEvents>);
        impl ClientCallbacks for PairCallbacks {
            fn on_connected(&self, _: String, _: String, _: bool) {}
            fn on_pairing_pin(&self, _: String) {
                self.0.pin_ready.notify_one();
            }
            fn on_paired(&self, _: bool, _: String) {}
            fn on_stream_ready(&self, _: String, _: u32, _: u32, _: u32) {}
            fn on_video_frame(&self, _: &[u8], _: bool) {}
            fn on_audio_pcm(&self, _: &[i16]) {}
            fn on_rumble(&self, _: u8, _: u8, _: u8) {}
            fn on_stats(&self, _: u32, _: u32, _: u32) {}
            fn on_clipboard(&self, _: String) {}
            fn on_file_done(&self, _: String, _: bool, _: String) {}
            fn on_error(&self, _: String) {}
            fn on_disconnected(&self, reason: String) {
                *self.0.disconnected.lock().unwrap() = Some(reason);
            }
        }

        let base = std::env::temp_dir().join(format!("remo_reject_abort_{}", std::process::id()));
        let host_dir = base.join("host");
        let cli_dir = base.join("cli");
        let _ = std::fs::remove_dir_all(&base);

        let host_id = DeviceIdentity::load_or_create(&host_dir, "TestHost").unwrap();
        let mut eng = ClientEngine::new(cli_dir, "TestClient".into()).unwrap();
        let (listener, port) = eng.rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            (l, port)
        });
        let srv_cfg = build_server_config(&host_id, TlsTrustMode::PairingTofu).unwrap();
        let srv_task = eng.rt.spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut tls = TlsAcceptor::from(srv_cfg).accept(sock).await.unwrap();
            let _hello = read_control_frame(&mut tls).await.unwrap();
            write_control_frame(
                &mut tls,
                &ControlMessage::HostHello(HostCapabilities {
                    device_id: "host1".into(),
                    device_name: "TestHost".into(),
                    protocol_version: PROTOCOL_VERSION,
                    hw_encoders: vec![VideoCodec::H264],
                    has_audio: false,
                    has_gamepad_driver: false,
                    power_control_enabled: false,
                    media_port: 48901,
                    file_port: 48902,
                    displays: vec![],
                }),
            )
            .await
            .unwrap();
            let pair_req = read_control_frame(&mut tls).await.unwrap();
            assert!(matches!(pair_req, ControlMessage::PairRequest { .. }));
            let confirm = tokio::time::timeout(Duration::from_secs(2), read_control_frame(&mut tls))
                .await
                .expect("timed out waiting for PairSasConfirm")
                .unwrap();
            match confirm {
                ControlMessage::PairSasConfirm { accepted, .. } => assert!(!accepted),
                other => panic!("expected PairSasConfirm, got {other:?}"),
            }
            // Wait for EOF as conn_task and send_task abort and release the TLS write half.
            let eof = tokio::time::timeout(Duration::from_secs(2), read_control_frame(&mut tls))
                .await
                .expect("timed out waiting for socket close after confirm_pairing(false)");
            assert!(eof.is_err());
        });

        let events = Arc::new(PairEvents::default());
        eng.connect(
            "127.0.0.1".into(),
            port,
            "h264".into(),
            Arc::new(PairCallbacks(events.clone())),
        );
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), events.pin_ready.notified())
                .await
                .expect("timed out waiting for pairing pin");
        });
        eng.confirm_pairing(false);
        eng.rt.block_on(async {
            srv_task.await.unwrap();
        });
        assert_eq!(
            events.disconnected.lock().unwrap().as_deref(),
            Some("pairing rejected")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unpaired_error_while_unpaired_does_not_dismiss_pairing_pin() {
        use remo_crypto::build_server_config;
        use remo_proto::codec::HostCapabilities;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        #[derive(Default)]
        struct RecordedEvents {
            paired: StdMutex<Vec<(bool, String)>>,
            errors: StdMutex<Vec<String>>,
            pin_ready: tokio::sync::Notify,
            got_error: tokio::sync::Notify,
        }
        struct RecordingCallbacks(Arc<RecordedEvents>);
        impl ClientCallbacks for RecordingCallbacks {
            fn on_connected(&self, _: String, _: String, _: bool) {}
            fn on_pairing_pin(&self, _: String) {
                self.0.pin_ready.notify_one();
            }
            fn on_paired(&self, success: bool, reason: String) {
                self.0.paired.lock().unwrap().push((success, reason));
            }
            fn on_stream_ready(&self, _: String, _: u32, _: u32, _: u32) {}
            fn on_video_frame(&self, _: &[u8], _: bool) {}
            fn on_audio_pcm(&self, _: &[i16]) {}
            fn on_rumble(&self, _: u8, _: u8, _: u8) {}
            fn on_stats(&self, _: u32, _: u32, _: u32) {}
            fn on_clipboard(&self, _: String) {}
            fn on_file_done(&self, _: String, _: bool, _: String) {}
            fn on_error(&self, msg: String) {
                self.0.errors.lock().unwrap().push(msg);
                self.0.got_error.notify_one();
            }
            fn on_disconnected(&self, _: String) {}
        }

        let base = std::env::temp_dir().join(format!("remo_unpaired_pin_{}", std::process::id()));
        let host_dir = base.join("host");
        let cli_dir = base.join("cli");
        let _ = std::fs::remove_dir_all(&base);

        let host_id = DeviceIdentity::load_or_create(&host_dir, "TestHost").unwrap();
        let mut eng = ClientEngine::new(cli_dir, "TestClient".into()).unwrap();
        let (listener, port) = eng.rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            (l, port)
        });
        let send_err = Arc::new(tokio::sync::Notify::new());
        let send_err_srv = send_err.clone();
        let srv_cfg = build_server_config(&host_id, TlsTrustMode::PairingTofu).unwrap();
        let srv_task = eng.rt.spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut tls = TlsAcceptor::from(srv_cfg).accept(sock).await.unwrap();
            let _hello = read_control_frame(&mut tls).await.unwrap();
            write_control_frame(
                &mut tls,
                &ControlMessage::HostHello(HostCapabilities {
                    device_id: "host1".into(),
                    device_name: "TestHost".into(),
                    protocol_version: PROTOCOL_VERSION,
                    hw_encoders: vec![VideoCodec::H264],
                    has_audio: false,
                    has_gamepad_driver: false,
                    power_control_enabled: false,
                    media_port: 48901,
                    file_port: 48902,
                    displays: vec![],
                }),
            )
            .await
            .unwrap();
            let pair_req = read_control_frame(&mut tls).await.unwrap();
            assert!(matches!(pair_req, ControlMessage::PairRequest { .. }));
            send_err_srv.notified().await;
            write_control_frame(
                &mut tls,
                &ControlMessage::Error {
                    code: "UNPAIRED".into(),
                    message: "pair device before issuing control commands".into(),
                },
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
        });

        let events = Arc::new(RecordedEvents::default());
        eng.connect(
            "127.0.0.1".into(),
            port,
            "h264".into(),
            Arc::new(RecordingCallbacks(events.clone())),
        );
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), events.pin_ready.notified())
                .await
                .expect("timed out waiting for on_pairing_pin");
        });
        eng.local_sas_confirmed.store(true, Ordering::SeqCst);
        send_err.notify_one();
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), events.got_error.notified())
                .await
                .expect("timed out waiting for on_error");
        });

        assert!(events.paired.lock().unwrap().is_empty());
        assert!(!eng.is_paired.load(Ordering::SeqCst));
        assert!(eng.local_sas_confirmed.load(Ordering::SeqCst));
        assert!(events
            .errors
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "pair device before issuing control commands"));

        eng.disconnect();
        let _ = eng.rt.block_on(srv_task);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn confirm_pairing_false_with_full_channel_aborts_stalled_writer() {
        use remo_crypto::build_server_config;
        use remo_proto::codec::HostCapabilities;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        #[derive(Default)]
        struct PairEvents {
            pin_ready: tokio::sync::Notify,
            disconnected: StdMutex<Option<String>>,
        }
        struct PairCallbacks(Arc<PairEvents>);
        impl ClientCallbacks for PairCallbacks {
            fn on_connected(&self, _: String, _: String, _: bool) {}
            fn on_pairing_pin(&self, _: String) {
                self.0.pin_ready.notify_one();
            }
            fn on_paired(&self, _: bool, _: String) {}
            fn on_stream_ready(&self, _: String, _: u32, _: u32, _: u32) {}
            fn on_video_frame(&self, _: &[u8], _: bool) {}
            fn on_audio_pcm(&self, _: &[i16]) {}
            fn on_rumble(&self, _: u8, _: u8, _: u8) {}
            fn on_stats(&self, _: u32, _: u32, _: u32) {}
            fn on_clipboard(&self, _: String) {}
            fn on_file_done(&self, _: String, _: bool, _: String) {}
            fn on_error(&self, _: String) {}
            fn on_disconnected(&self, reason: String) {
                *self.0.disconnected.lock().unwrap() = Some(reason);
            }
        }

        let base = std::env::temp_dir().join(format!("remo_full_reject_{}", std::process::id()));
        let host_dir = base.join("host");
        let cli_dir = base.join("cli");
        let _ = std::fs::remove_dir_all(&base);

        let host_id = DeviceIdentity::load_or_create(&host_dir, "TestHost").unwrap();
        let mut eng = ClientEngine::new(cli_dir, "TestClient".into()).unwrap();
        let (listener, port) = eng.rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            (l, port)
        });
        let (stop_read_tx, stop_read_rx) = tokio::sync::oneshot::channel::<()>();
        let (eof_tx, eof_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_cfg = build_server_config(&host_id, TlsTrustMode::PairingTofu).unwrap();
        let srv_task = eng.rt.spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut tls = TlsAcceptor::from(srv_cfg).accept(sock).await.unwrap();
            let _hello = read_control_frame(&mut tls).await.unwrap();
            write_control_frame(
                &mut tls,
                &ControlMessage::HostHello(HostCapabilities {
                    device_id: "host1".into(),
                    device_name: "TestHost".into(),
                    protocol_version: PROTOCOL_VERSION,
                    hw_encoders: vec![VideoCodec::H264],
                    has_audio: false,
                    has_gamepad_driver: false,
                    power_control_enabled: false,
                    media_port: 48901,
                    file_port: 48902,
                    displays: vec![],
                }),
            )
            .await
            .unwrap();
            let pair_req = read_control_frame(&mut tls).await.unwrap();
            assert!(matches!(pair_req, ControlMessage::PairRequest { .. }));
            // Stop reading so TCP send buffer fills and stalls send_task.
            let _ = stop_read_rx.await;
            let mut saw_eof = false;
            for _ in 0..512 {
                match read_control_frame(&mut tls).await {
                    Ok(_) => continue,
                    Err(_) => {
                        saw_eof = true;
                        break;
                    }
                }
            }
            assert!(saw_eof, "connection did not close after confirm_pairing(false)");
            let _ = eof_tx.send(());
        });

        let events = Arc::new(PairEvents::default());
        eng.connect(
            "127.0.0.1".into(),
            port,
            "h264".into(),
            Arc::new(PairCallbacks(events.clone())),
        );
        eng.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), events.pin_ready.notified())
                .await
                .expect("timed out waiting for pairing pin");
        });

        // Saturate ctl_tx with large ClipboardText frames until try_send reports Full.
        let payload = "x".repeat(MAX_CLIPBOARD_BYTES);
        let sha = hex::encode(Sha256::digest(payload.as_bytes()));
        let mut filled_full = false;
        if let Some(tx) = eng.ctl_tx.as_ref() {
            for _ in 0..1024 {
                let msg = ControlMessage::ClipboardText {
                    text: payload.clone(),
                    sha256_hex: sha.clone(),
                };
                if matches!(tx.try_send(msg), Err(mpsc::error::TrySendError::Full(_))) {
                    filled_full = true;
                    break;
                }
            }
        }
        assert!(filled_full, "failed to saturate ctl_tx before confirm_pairing(false)");

        let start = Instant::now();
        eng.confirm_pairing(false);
        assert_eq!(
            events.disconnected.lock().unwrap().as_deref(),
            Some("pairing rejected")
        );
        // Wait past the 300ms send timeout so AbortOnDrop closes the socket, then drain server side.
        eng.rt.block_on(async {
            tokio::time::sleep(Duration::from_millis(450)).await;
            let _ = stop_read_tx.send(());
            tokio::time::timeout(Duration::from_secs(3), eof_rx)
                .await
                .expect("timed out waiting for socket EOF after stalled confirm_pairing(false)")
                .unwrap();
            srv_task.await.unwrap();
        });
        assert!(start.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&base);
    }
}
