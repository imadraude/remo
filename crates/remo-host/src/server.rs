use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    receive_file_stream, InputWatchdog, LossEstimator, VideoPacketizer,
};
use rand::Rng;
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, Mutex, Notify, RwLock};
use tokio_rustls::TlsAcceptor;
use tracing::{error, info, warn};

use crate::capture::enumerate_displays;
use crate::companion;
use crate::config::HostConfig;
use crate::encode::probe_hw_encoders;
use crate::input::{send_input, vigem};
use crate::tray;

struct PendingFileTransfer {
    offer: FileOffer,
    token: [u8; 16],
}

pub struct HostState {
    pub config: RwLock<HostConfig>,
    pub identity: DeviceIdentity,
    pub peers: Mutex<PeerStore>,
    pub hw_encoders: Vec<VideoCodec>,
    pub has_gamepad_driver: bool,
    pending_files: Mutex<HashMap<String, PendingFileTransfer>>,
    active_session: Mutex<Option<ActiveSessionHandle>>,
    pub shutdown: Arc<Notify>,
}

struct ActiveSessionHandle {
    stop_flag: Arc<AtomicBool>,
    force_idr: Arc<AtomicBool>,
    target_bitrate_kbps: Arc<AtomicU32>,
    target_fec_pct: Arc<AtomicU32>,
}

impl HostState {
    pub fn new(
        config: HostConfig,
        identity: DeviceIdentity,
        peers: PeerStore,
        hw_encoders: Vec<VideoCodec>,
        has_gamepad_driver: bool,
        shutdown: Arc<Notify>,
    ) -> Self {
        Self {
            config: RwLock::new(config),
            identity,
            peers: Mutex::new(peers),
            hw_encoders,
            has_gamepad_driver,
            pending_files: Mutex::new(HashMap::new()),
            active_session: Mutex::new(None),
            shutdown,
        }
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

pub async fn run_server(state: Arc<HostState>) -> Result<(), Box<dyn std::error::Error>> {
    let (ctl_port, file_port, media_port) = {
        let cfg = state.config.read().await;
        (cfg.control_port, cfg.file_port, cfg.media_port)
    };

    let ctl_listener = TcpListener::bind(("0.0.0.0", ctl_port)).await?;
    let file_listener = TcpListener::bind(("0.0.0.0", file_port)).await?;
    let udp_sock = Arc::new(UdpSocket::bind(("0.0.0.0", media_port)).await?);

    info!(ctl_port, media_port, file_port, "Remo Host listeners started");

    let file_state = state.clone();
    let file_task = tokio::spawn(async move {
        if let Err(err) = run_file_listener(file_listener, file_state).await {
            error!(error = %err, "file listener exited");
        }
    });

    loop {
        tokio::select! {
            _ = state.shutdown.notified() => {
                info!("shutdown signal received");
                break;
            }
            accepted = ctl_listener.accept() => {
                let (sock, peer_addr) = accepted?;
                let st = state.clone();
                let udp = udp_sock.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_control_client(sock, peer_addr, st, udp).await {
                        warn!(%peer_addr, error = %err, "control client session ended");
                    }
                });
            }
        }
    }

    stop_active_session(&state).await;
    file_task.abort();
    Ok(())
}

async fn stop_active_session(state: &Arc<HostState>) {
    if let Some(handle) = state.active_session.lock().await.take() {
        handle.stop_flag.store(true, Ordering::Relaxed);
    }
}

async fn run_file_listener(
    listener: TcpListener,
    state: Arc<HostState>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    loop {
        let (sock, addr) = listener.accept().await?;
        let st = state.clone();
        tokio::spawn(async move {
            let trusted = st.peers.lock().await.trusted_fingerprints();
            if trusted.is_empty() {
                return;
            }
            let Ok(srv_cfg) = build_server_config(&st.identity, TlsTrustMode::Pinned(trusted)) else {
                return;
            };
            let acceptor = TlsAcceptor::from(srv_cfg);
            let Ok(mut tls) = acceptor.accept(sock).await else {
                warn!(%addr, "rejected untrusted file transfer connection");
                return;
            };

            let pending = {
                let map = st.pending_files.lock().await;
                map.values()
                    .next()
                    .map(|p| (p.offer.clone(), p.token))
            };
            let Some((offer, token)) = pending else {
                return;
            };
            let dest_dir = st.config.read().await.downloads_dir.clone();
            match receive_file_stream(
                &mut tls,
                &token,
                &offer.sha256_hex,
                &dest_dir,
                &offer.file_name,
                |_, _| {},
            )
            .await
            {
                Ok(saved) => {
                    info!(path = %saved.display(), bytes = offer.size_bytes, "received file");
                    st.pending_files.lock().await.remove(&offer.transfer_id);
                }
                Err(err) => {
                    warn!(error = %err, file = %offer.file_name, "file transfer failed");
                    st.pending_files.lock().await.remove(&offer.transfer_id);
                }
            }
        });
    }
}

async fn handle_control_client(
    sock: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<HostState>,
    udp_sock: Arc<UdpSocket>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // На контрольному каналі допускаємо TLS 1.3 handshake у TOFU,
    // але будь-які команди (крім Pairing) блокуємо доки сертифікат не буде pinned у `peers.tsv`.
    let srv_cfg = build_server_config(&state.identity, TlsTrustMode::PairingTofu)?;
    let acceptor = TlsAcceptor::from(srv_cfg);
    let mut tls = acceptor.accept(sock).await?;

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
    info!(%peer_addr, trusted = is_trusted, fp = %&peer_fp_hex[..12], "control client connected");

    // Надсилаємо можливості хоста.
    let hello = {
        let cfg = state.config.read().await;
        ControlMessage::HostHello(state.capabilities(&cfg))
    };
    write_control_frame(&mut tls, &hello).await?;

    let mut last_clip_hash = String::new();
    let mut client_decoders: Vec<VideoCodec> = vec![VideoCodec::H264];

    loop {
        let msg = read_control_frame(&mut tls).await?;
        match msg {
            ControlMessage::ClientHello(caps) => {
                client_decoders = caps.hw_decoders;
                info!(device = %caps.device_name, decoders = ?client_decoders, "client hello");
            }
            ControlMessage::PairRequest {
                device_id,
                device_name,
            } => {
                if is_trusted {
                    write_control_frame(
                        &mut tls,
                        &ControlMessage::PairResult {
                            paired: true,
                            reason: None,
                        },
                    )
                    .await?;
                    continue;
                }
                let pin_clone = sas_pin.clone();
                let name_clone = device_name.clone();
                let approved = tokio::task::spawn_blocking(move || {
                    tray::prompt_pairing_pin(&name_clone, &pin_clone)
                })
                .await
                .unwrap_or(false);

                if approved {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let mut peers = state.peers.lock().await;
                    peers.add_trusted(TrustedPeer {
                        device_id,
                        device_name,
                        fingerprint_hex: peer_fp_hex.clone(),
                        paired_at_unix: now,
                    })?;
                    let path = state.config.read().await.peers_path();
                    peers.save(&path)?;
                    is_trusted = true;
                    write_control_frame(
                        &mut tls,
                        &ControlMessage::PairResult {
                            paired: true,
                            reason: None,
                        },
                    )
                    .await?;
                } else {
                    write_control_frame(
                        &mut tls,
                        &ControlMessage::PairResult {
                            paired: false,
                            reason: Some("rejected on PC".to_string()),
                        },
                    )
                    .await?;
                    return Ok(());
                }
            }
            ControlMessage::PairSasConfirm { accepted, .. } => {
                if !accepted {
                    return Ok(());
                }
            }
            ControlMessage::KeepAlive { timestamp_us } => {
                write_control_frame(
                    &mut tls,
                    &ControlMessage::KeepAliveAck {
                        echoed_timestamp_us: timestamp_us,
                    },
                )
                .await?;
            }
            _ if !is_trusted => {
                write_control_frame(
                    &mut tls,
                    &ControlMessage::Error {
                        code: "UNPAIRED".into(),
                        message: "pair device before issuing control commands".into(),
                    },
                )
                .await?;
            }
            ControlMessage::SessionStart {
                config,
                session_key,
            } => {
                stop_active_session(&state).await;
                let chosen_codec = negotiate_codec(
                    &state.hw_encoders,
                    &client_decoders,
                    Some(config.codec),
                )
                .unwrap_or(VideoCodec::H264);
                let mut actual = config;
                actual.codec = chosen_codec;
                let session_id: u32 = rand::rng().random();
                let media_port = state.config.read().await.media_port;

                let handle = start_media_session(
                    session_id,
                    session_key,
                    actual.clone(),
                    udp_sock.clone(),
                    peer_addr,
                );
                *state.active_session.lock().await = Some(handle);

                write_control_frame(
                    &mut tls,
                    &ControlMessage::SessionReady {
                        session_id,
                        actual_config: actual,
                        media_port,
                    },
                )
                .await?;
                info!(session_id, ?chosen_codec, "media session started");
            }
            ControlMessage::SessionStop => {
                stop_active_session(&state).await;
            }
            ControlMessage::UpdateStreamParams {
                bitrate_kbps,
                fec_percent,
                ..
            } => {
                if let Some(handle) = state.active_session.lock().await.as_ref() {
                    if let Some(b) = bitrate_kbps {
                        handle.target_bitrate_kbps.store(b, Ordering::Relaxed);
                    }
                    if let Some(f) = fec_percent {
                        handle
                            .target_fec_pct
                            .store(f.clamp(5, 50) as u32, Ordering::Relaxed);
                    }
                }
            }
            ControlMessage::ForceIdr => {
                if let Some(handle) = state.active_session.lock().await.as_ref() {
                    handle.force_idr.store(true, Ordering::Relaxed);
                }
            }
            ControlMessage::ClipboardText { text, sha256_hex } => {
                if sha256_hex != last_clip_hash {
                    let computed = hex::encode(Sha256::digest(text.as_bytes()));
                    if computed != last_clip_hash {
                        companion::apply_clipboard_text(&text);
                        last_clip_hash = computed;
                    }
                }
            }
            ControlMessage::MediaCommand(cmd) => {
                companion::handle_media_command(cmd);
            }
            ControlMessage::Notification(ev) => {
                companion::show_notification(&ev);
            }
            ControlMessage::PowerCommand(cmd) => {
                let enabled = state.config.read().await.power_control_enabled;
                if let Err(err) = companion::handle_power_command(cmd, enabled) {
                    write_control_frame(
                        &mut tls,
                        &ControlMessage::Error {
                            code: "POWER_DISABLED".into(),
                            message: err.into(),
                        },
                    )
                    .await?;
                }
            }
            ControlMessage::FileOffer(offer) => {
                let auto_accept = state.config.read().await.auto_accept_files_from_trusted;
                let mut token = [0u8; 16];
                rand::rng().fill(&mut token);
                let tid = offer.transfer_id.clone();
                if auto_accept {
                    state
                        .pending_files
                        .lock()
                        .await
                        .insert(tid.clone(), PendingFileTransfer { offer, token });
                    write_control_frame(
                        &mut tls,
                        &ControlMessage::FileDecision {
                            transfer_id: tid,
                            accepted: true,
                            file_token: Some(token),
                        },
                    )
                    .await?;
                } else {
                    write_control_frame(
                        &mut tls,
                        &ControlMessage::FileDecision {
                            transfer_id: tid,
                            accepted: false,
                            file_token: None,
                        },
                    )
                    .await?;
                }
            }
            ControlMessage::FileCancel { transfer_id } => {
                state.pending_files.lock().await.remove(&transfer_id);
            }
            _ => {}
        }
    }
}

fn start_media_session(
    session_id: u32,
    session_key: [u8; 32],
    config: StreamConfig,
    udp_sock: Arc<UdpSocket>,
    initial_peer_tcp: SocketAddr,
) -> ActiveSessionHandle {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let force_idr = Arc::new(AtomicBool::new(true));
    let target_bitrate_kbps = Arc::new(AtomicU32::new(config.bitrate_kbps));
    let target_fec_pct = Arc::new(AtomicU32::new(config.initial_fec_percent as u32));

    let client_udp_addr = Arc::new(RwLock::new(SocketAddr::new(
        initial_peer_tcp.ip(),
        initial_peer_tcp.port(),
    )));
    let peer_udp_known = Arc::new(AtomicBool::new(false));

    // Канал rumble зворотного зв'язку з ViGEmBus.
    let (rumble_tx, mut rumble_rx) = mpsc::channel::<vigem::RumbleFeedback>(32);

    // Потік прийому Input / Feedback + Watchdog на UDP.
    let stop_rx = stop_flag.clone();
    let idr_rx = force_idr.clone();
    let fec_rx = target_fec_pct.clone();
    let sock_rx = udp_sock.clone();
    let addr_rx = client_udp_addr.clone();
    let known_rx = peer_udp_known.clone();
    tokio::spawn(async move {
        let mut cipher = PacketCipher::new(&session_key, session_id, true);
        let mut watchdog = InputWatchdog::default();
        let mut gamepad = vigem::GamepadBackend::new(rumble_tx);
        let mut loss_est = LossEstimator::new(10, 35);
        let mut buf = [0u8; 2048];
        let mut plain = Vec::with_capacity(2048);
        let mut wire = Vec::with_capacity(1200);
        let mut fb_seq: u64 = 1;

        while !stop_rx.load(Ordering::Relaxed) {
            tokio::select! {
                rumble = rumble_rx.recv() => {
                    if let Some(r) = rumble {
                        if known_rx.load(Ordering::Relaxed) {
                            let target = *addr_rx.read().await;
                            let fb = FeedbackEvent::Rumble {
                                slot: r.slot,
                                large_motor: r.large_motor,
                                small_motor: r.small_motor,
                            };
                            if let Ok(payload) = postcard::to_stdvec(&fb) {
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
                                if cipher.seal(&hdr, &payload, &mut wire).is_ok() {
                                    let _ = sock_rx.send_to(&wire, target).await;
                                }
                            }
                        }
                    }
                }
                recv = tokio::time::timeout(Duration::from_millis(100), sock_rx.recv_from(&mut buf)) => {
                    match recv {
                        Ok(Ok((n, src))) => {
                            let Ok(hdr) = cipher.open(&buf[..n], &mut plain) else {
                                continue;
                            };
                            *addr_rx.write().await = src;
                            known_rx.store(true, Ordering::Relaxed);

                            match hdr.channel {
                                ChannelType::Input => {
                                    if let Ok(pkt) = postcard::from_bytes::<InputPacket>(&plain) {
                                        let corrections = watchdog.observe_packet(&pkt, Instant::now());
                                        for ev in pkt.events.into_iter().chain(corrections) {
                                            match ev {
                                                InputEvent::Gamepad(gp) => gamepad.update(gp),
                                                InputEvent::Heartbeat => {}
                                                other => send_input::inject_mouse_or_key(other),
                                            }
                                        }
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
                                                if let Ok(p) = postcard::to_stdvec(&FeedbackEvent::Pong {
                                                    echoed_timestamp_us: timestamp_us,
                                                }) {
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
                                                    if cipher.seal(&h, &p, &mut wire).is_ok() {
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
                        _ => {
                            for release in watchdog.poll_timeout(Instant::now()) {
                                match release {
                                    InputEvent::Gamepad(gp) => gamepad.update(gp),
                                    other => send_input::inject_mouse_or_key(other),
                                }
                            }
                        }
                    }
                }
            }
        }
        // Гарантоване відпускання вводу при завершенні сесії.
        for release in watchdog.release_all() {
            match release {
                InputEvent::Gamepad(gp) => gamepad.update(gp),
                other => send_input::inject_mouse_or_key(other),
            }
        }
        gamepad.release_all();
    });

    let audio_enabled = config.audio_enabled;

    // Потік відеозахвату + апаратного кодування (DXGI → D3D11 NV12 → MF Async MFT → FEC → AEAD → UDP).
    #[cfg(windows)]
    {
        let stop_v = stop_flag.clone();
        let idr_v = force_idr.clone();
        let br_v = target_bitrate_kbps.clone();
        let fec_v = target_fec_pct.clone();
        let sock_v = udp_sock.clone();
        let addr_v = client_udp_addr.clone();
        let known_v = peer_udp_known.clone();
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            run_windows_video_thread(
                session_id,
                session_key,
                config,
                stop_v,
                idr_v,
                br_v,
                fec_v,
                sock_v,
                addr_v,
                known_v,
                rt_handle,
            );
        });
    }

    // Потік WASAPI Loopback аудіостріму (IMA-ADPCM 4:1 zero-latency).
    #[cfg(windows)]
    if audio_enabled {
        let stop_a = stop_flag.clone();
        let sock_a = udp_sock;
        let addr_a = client_udp_addr;
        let known_a = peer_udp_known;
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            run_windows_audio_thread(session_id, session_key, stop_a, sock_a, addr_a, known_a, rt_handle);
        });
    }

    ActiveSessionHandle {
        stop_flag,
        force_idr,
        target_bitrate_kbps,
        target_fec_pct,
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
    target_fec_pct: Arc<AtomicU32>,
    sock: Arc<UdpSocket>,
    peer_addr: Arc<RwLock<SocketAddr>>,
    peer_known: Arc<AtomicBool>,
    rt: tokio::runtime::Handle,
) {
    use crate::capture::dxgi::DxgiCapturer;
    use crate::encode::color_convert::D3d11ColorConverter;
    use crate::encode::mft::MftHardwareEncoder;

    let mut capturer = match DxgiCapturer::new(config.display_index) {
        Ok(c) => c,
        Err(err) => {
            error!(error = %err, "failed to initialize DXGI Desktop Duplication");
            return;
        }
    };
    let dst_w = if config.width > 0 { config.width } else { capturer.width };
    let dst_h = if config.height > 0 { config.height } else { capturer.height };

    let converter = match D3d11ColorConverter::new(
        &capturer.device,
        &capturer.context,
        capturer.width,
        capturer.height,
        dst_w,
        dst_h,
        config.fps,
    ) {
        Ok(c) => c,
        Err(err) => {
            error!(error = %err, "failed to create D3D11 Video Processor");
            return;
        }
    };
    let encoder = match MftHardwareEncoder::new(
        &capturer.device,
        config.codec,
        dst_w & !1,
        dst_h & !1,
        config.fps,
        config.bitrate_kbps,
    ) {
        Ok(e) => e,
        Err(err) => {
            error!(error = %err, ?config.codec, "failed to initialize MF HW encoder");
            return;
        }
    };

    let cipher = PacketCipher::new(&session_key, session_id, true);
    let mut packetizer = VideoPacketizer::new(session_id, config.initial_fec_percent);
    let mut last_bitrate = config.bitrate_kbps;
    let mut wire = Vec::with_capacity(1200);
    let frame_wait_ms = (1000 / config.fps.max(1)).clamp(4, 33);

    while !stop.load(Ordering::Relaxed) {
        let br = target_bitrate_kbps.load(Ordering::Relaxed);
        if br != last_bitrate {
            encoder.set_bitrate_kbps(br);
            last_bitrate = br;
        }
        packetizer.set_fec_percent(target_fec_pct.load(Ordering::Relaxed) as u8);

        if force_idr.swap(false, Ordering::Relaxed) {
            encoder.force_keyframe();
        }

        let frame = match capturer.acquire_frame(frame_wait_ms) {
            Ok(Some(f)) => f,
            Ok(None) => continue,
            Err(err) => {
                warn!(error = %err, "DXGI acquire_frame failed");
                std::thread::sleep(Duration::from_millis(16));
                continue;
            }
        };

        if converter.convert(&frame.texture).is_err() {
            continue;
        }

        match encoder.encode_texture(&converter.nv12_texture, frame.timestamp_us) {
            Ok(Some(encoded)) => {
                if !peer_known.load(Ordering::Relaxed) {
                    continue;
                }
                let target = rt.block_on(async { *peer_addr.read().await });
                if let Ok((_, shards)) = packetizer.packetize_frame(&encoded.data, encoded.keyframe) {
                    for shard in shards {
                        if cipher.seal(&shard.header, &shard.payload, &mut wire).is_ok() {
                            let _ = rt.block_on(sock.send_to(&wire, target));
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                warn!(error = %err, "MFT encode_texture error");
            }
        }
    }
}

#[cfg(windows)]
fn run_windows_audio_thread(
    session_id: u32,
    session_key: [u8; 32],
    stop: Arc<AtomicBool>,
    sock: Arc<UdpSocket>,
    peer_addr: Arc<RwLock<SocketAddr>>,
    peer_known: Arc<AtomicBool>,
    rt: tokio::runtime::Handle,
) {
    use crate::audio::wasapi::WasapiLoopback;
    use remo_proto::adpcm::encode_stereo_block;

    let loopback = match WasapiLoopback::start() {
        Ok(l) => l,
        Err(err) => {
            warn!(error = %err, "WASAPI loopback init failed");
            return;
        }
    };
    let cipher = PacketCipher::new(&session_key, session_id, true);
    let mut pcm = Vec::with_capacity(4096);
    let mut adpcm = Vec::with_capacity(2048);
    let mut wire = Vec::with_capacity(1200);
    let mut audio_seq: u64 = 1;
    let mut frame_id: u32 = 1;

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(5));
        if !peer_known.load(Ordering::Relaxed) {
            continue;
        }
        let Ok(n) = loopback.read_pcm_i16(&mut pcm) else {
            continue;
        };
        if n < 2 {
            continue;
        }
        let target = rt.block_on(async { *peer_addr.read().await });
        // Дробимо по 960 семплів (480 стерео-фреймів = 10 мс при 48 кГц => ~488 Б ADPCM < MTU).
        for chunk in pcm.chunks(960) {
            if chunk.len() < 4 {
                continue;
            }
            encode_stereo_block(chunk, &mut adpcm);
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
                let _ = rt.block_on(sock.send_to(&wire, target));
            }
        }
    }
}

#[allow(dead_code)]
fn _keep_probe_used() {
    let _ = probe_hw_encoders;
}
