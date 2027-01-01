use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use remo_crypto::{
    build_client_config, cert_fingerprint_hex, cert_fingerprint_sha256, derive_sas_pin,
    export_tls_keying_material_client, DeviceIdentity, PacketCipher, PeerStore, TlsTrustMode,
    TrustedPeer,
};
use remo_proto::adpcm::decode_stereo_block;
use remo_proto::codec::{ClientCapabilities, StreamConfig, VideoCodec};
use remo_proto::control::{
    read_control_frame, write_control_frame, ControlMessage, FileOffer, MediaCommand,
    NotificationEvent, PowerCommand,
};
use remo_proto::input::{FeedbackEvent, GamepadState, InputEvent, InputPacket};
use remo_proto::udp::{ChannelType, UdpHeader};
use remo_proto::PROTOCOL_VERSION;
use remo_transport::{send_file_stream, FrameReassembler, InputCoalescer};
use rand::Rng;
use rustls_pki_types::ServerName;
use sha2::{Digest, Sha256};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, Mutex};
use tokio_rustls::TlsConnector;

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
    fn on_error(&self, message: String);
    fn on_disconnected(&self, reason: String);
}

pub struct ClientEngine {
    rt: tokio::runtime::Runtime,
    data_dir: PathBuf,
    device_name: String,
    identity: DeviceIdentity,
    peers: Arc<Mutex<PeerStore>>,
    ctl_tx: Option<mpsc::Sender<ControlMessage>>,
    input_tx: Option<mpsc::UnboundedSender<InputEvent>>,
    stream_stop: Option<Arc<AtomicBool>>,
    host_ip: String,
    file_port: u16,
    last_sas_pin: Arc<Mutex<String>>,
    pending_session_key: Arc<Mutex<Option<[u8; 32]>>>,
    pending_file_path: Arc<Mutex<Option<(String, PathBuf)>>>,
    start_instant: Instant,
    _input_seq: Arc<AtomicU64>,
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

        Ok(Self {
            rt,
            data_dir,
            device_name,
            identity,
            peers: Arc::new(Mutex::new(peers)),
            ctl_tx: None,
            input_tx: None,
            stream_stop: None,
            host_ip: String::new(),
            file_port: remo_proto::DEFAULT_FILE_PORT,
            last_sas_pin: Arc::new(Mutex::new(String::new())),
            pending_session_key: Arc::new(Mutex::new(None)),
            pending_file_path: Arc::new(Mutex::new(None)),
            start_instant: Instant::now(),
            _input_seq: Arc::new(AtomicU64::new(1)),
        })
    }

    pub fn fingerprint_hex(&self) -> String {
        self.identity.fingerprint_hex()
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

        let (ctl_tx, mut ctl_rx) = mpsc::channel::<ControlMessage>(64);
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
        let pending_key = self.pending_session_key.clone();
        let pending_file = self.pending_file_path.clone();

        let (input_tx, input_rx) = mpsc::unbounded_channel::<InputEvent>();
        self.input_tx = Some(input_tx);
        let input_rx = Arc::new(Mutex::new(Some(input_rx)));

        let stream_stop = Arc::new(AtomicBool::new(false));
        self.stream_stop = Some(stream_stop.clone());

        let start_inst = self.start_instant;
        let ctl_tx_loop = ctl_tx.clone();
        let host_ip_media = host_ip.clone();

        self.rt.spawn(async move {
            let addr = format!("{host_ip}:{ctl_port}");
            let sock = match TcpStream::connect(&addr).await {
                Ok(s) => s,
                Err(e) => {
                    callbacks.on_error(format!("Connect failed: {e}"));
                    callbacks.on_disconnected(e.to_string());
                    return;
                }
            };
            let _ = sock.set_nodelay(true);

            let Ok(cli_cfg) = build_client_config(&identity, TlsTrustMode::PairingTofu) else {
                callbacks.on_error("TLS config failed".into());
                return;
            };
            let Ok(sni) = ServerName::try_from("remo.local") else {
                return;
            };
            let mut tls = match TlsConnector::from(cli_cfg).connect(sni, sock).await {
                Ok(t) => t,
                Err(e) => {
                    callbacks.on_error(format!("TLS handshake failed: {e}"));
                    callbacks.on_disconnected(e.to_string());
                    return;
                }
            };

            let (host_fp, host_fp_hex, sas_pin) = {
                let (_, conn) = tls.get_ref();
                let Some(cert) = conn.peer_certificates().and_then(|c| c.first()) else {
                    callbacks.on_error("Missing host cert".into());
                    return;
                };
                let fp = cert_fingerprint_sha256(cert);
                let fp_hex = cert_fingerprint_hex(cert);
                let Ok(ekm) = export_tls_keying_material_client(conn) else {
                    callbacks.on_error("TLS exporter failed".into());
                    return;
                };
                (fp, fp_hex, derive_sas_pin(&ekm))
            };
            *sas_store.lock().await = sas_pin.clone();

            let mut paired = peers.lock().await.is_trusted_bytes(&host_fp);
            let mut host_name = host_ip.clone();
            let mut file_port = remo_proto::DEFAULT_FILE_PORT;

            // Відправляємо ClientHello.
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
            let _ = write_control_frame(&mut tls, &hello).await;

            let (mut reader, writer) = tokio::io::split(tls);
            let writer = Arc::new(Mutex::new(writer));

            // Задача відправки вихідних control-повідомлень.
            let writer_tx = writer.clone();
            let send_task = tokio::spawn(async move {
                while let Some(msg) = ctl_rx.recv().await {
                    let mut w = writer_tx.lock().await;
                    if write_control_frame(&mut *w, &msg).await.is_err() {
                        break;
                    }
                }
            });

            loop {
                let msg = match read_control_frame(&mut reader).await {
                    Ok(m) => m,
                    Err(e) => {
                        callbacks.on_disconnected(e.to_string());
                        break;
                    }
                };
                match msg {
                    ControlMessage::HostHello(caps) => {
                        host_name = caps.device_name;
                        file_port = caps.file_port;
                        let host_codecs = caps
                            .hw_encoders
                            .iter()
                            .map(|c| c.as_txt_token())
                            .collect::<Vec<_>>()
                            .join(",");
                        callbacks.on_connected(host_name.clone(), host_codecs.clone(), paired);
                        if !paired {
                            callbacks.on_pairing_pin(sas_pin.clone());
                            let _ = ctl_tx_loop
                                .send(ControlMessage::PairRequest {
                                    device_id: identity.fingerprint_hex().chars().take(16).collect(),
                                    device_name: device_name.clone(),
                                })
                                .await;
                        }
                    }
                    ControlMessage::PairResult {
                        paired: ok,
                        reason,
                    } => {
                        if ok {
                            paired = true;
                            let now = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let mut p = peers.lock().await;
                            let _ = p.add_trusted(TrustedPeer {
                                device_id: host_name.clone(),
                                device_name: host_name.clone(),
                                fingerprint_hex: host_fp_hex.clone(),
                                paired_at_unix: now,
                            });
                            let _ = p.save(&data_dir.join("peers.tsv"));
                        }
                        callbacks.on_paired(ok, reason.unwrap_or_default());
                    }
                    ControlMessage::SessionReady {
                        session_id,
                        actual_config,
                        media_port,
                    } => {
                        callbacks.on_stream_ready(
                            actual_config.codec.as_txt_token().to_string(),
                            actual_config.width,
                            actual_config.height,
                            actual_config.fps,
                        );
                        if let Some(key) = pending_key.lock().await.take() {
                            stream_stop.store(false, Ordering::Relaxed);
                            let stop_c = stream_stop.clone();
                            let cb_c = callbacks.clone();
                            let rx_opt = input_rx.lock().await.take();
                            let ip_c = host_ip_media.clone();
                            tokio::spawn(async move {
                                run_client_media_loop(
                                    ip_c,
                                    media_port,
                                    session_id,
                                    key,
                                    stop_c,
                                    rx_opt,
                                    start_inst,
                                    cb_c,
                                )
                                .await;
                            });
                        } else {
                            callbacks.on_error("Internal: missing ephemeral session key".into());
                        }
                    }
                    ControlMessage::ClipboardText { text, .. } => {
                        callbacks.on_clipboard(text);
                    }
                    ControlMessage::FileDecision {
                        transfer_id,
                        accepted,
                        file_token,
                    } => {
                        if accepted {
                            if let Some(token) = file_token {
                                let maybe_path = {
                                    let mut pf = pending_file.lock().await;
                                    if pf.as_ref().map(|(id, _)| id.as_str()) == Some(&transfer_id) {
                                        pf.take().map(|(_, p)| p)
                                    } else {
                                        None
                                    }
                                };
                                if let Some(path) = maybe_path {
                                    let id_c = identity.clone();
                                    let ip_c = host_ip_media.clone();
                                    let fp_c = host_fp;
                                    let cb_c = callbacks.clone();
                                    tokio::spawn(async move {
                                        let Ok(s) = TcpStream::connect(format!("{ip_c}:{file_port}")).await else {
                                            cb_c.on_error("File socket connect failed".into());
                                            return;
                                        };
                                        let Ok(cfg) = build_client_config(&id_c, TlsTrustMode::Pinned(vec![fp_c])) else {
                                            return;
                                        };
                                        let Ok(sni) = ServerName::try_from("remo.local") else {
                                            return;
                                        };
                                        let Ok(mut ftls) = TlsConnector::from(cfg).connect(sni, s).await else {
                                            cb_c.on_error("File TLS failed".into());
                                            return;
                                        };
                                        if let Err(err) = send_file_stream(&mut ftls, &token, &path, |_, _| {}).await {
                                            cb_c.on_error(format!("File upload failed: {err}"));
                                        }
                                    });
                                }
                            }
                        }
                    }
                    ControlMessage::Error { message, .. } => {
                        callbacks.on_error(message);
                    }
                    _ => {}
                }
            }
            send_task.abort();
        });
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
        let Some(tx) = &self.ctl_tx else {
            return;
        };
        let mut session_key = [0u8; 32];
        rand::rng().fill(&mut session_key);
        let pk = self.pending_session_key.clone();
        self.rt.block_on(async move {
            *pk.lock().await = Some(session_key);
        });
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
        let _ = tx.try_send(ControlMessage::SessionStart {
            config,
            session_key,
        });
    }

    pub fn stop_stream(&mut self) {
        if let Some(flag) = &self.stream_stop {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(tx) = &self.ctl_tx {
            let _ = tx.try_send(ControlMessage::SessionStop);
        }
    }

    pub fn send_input(&self, ev: InputEvent) {
        if let Some(tx) = &self.input_tx {
            let _ = tx.send(ev);
        }
    }

    pub fn send_clipboard(&self, text: String) {
        if let Some(tx) = &self.ctl_tx {
            let sha256_hex = hex::encode(Sha256::digest(text.as_bytes()));
            let _ = tx.try_send(ControlMessage::ClipboardText { text, sha256_hex });
        }
    }

    pub fn send_media(&self, cmd: MediaCommand) {
        if let Some(tx) = &self.ctl_tx {
            let _ = tx.try_send(ControlMessage::MediaCommand(cmd));
        }
    }

    pub fn send_power(&self, cmd: PowerCommand) {
        if let Some(tx) = &self.ctl_tx {
            let _ = tx.try_send(ControlMessage::PowerCommand(cmd));
        }
    }

    pub fn send_notification(&self, ev: NotificationEvent) {
        if let Some(tx) = &self.ctl_tx {
            let _ = tx.try_send(ControlMessage::Notification(ev));
        }
    }

    pub fn offer_file(&self, file_path: PathBuf, transfer_id: String, mime_type: String) -> Result<(), String> {
        use std::io::Read;
        let Some(tx) = &self.ctl_tx else {
            return Err("not connected".into());
        };
        let meta = std::fs::metadata(&file_path).map_err(|e| e.to_string())?;
        let file_name = file_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin")
            .to_string();
        let mut file = std::fs::File::open(&file_path).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let sha256_hex = hex::encode(hasher.finalize());
        let pf = self.pending_file_path.clone();
        let tid_copy = transfer_id.clone();
        self.rt.block_on(async move {
            *pf.lock().await = Some((tid_copy, file_path));
        });
        let _ = tx.try_send(ControlMessage::FileOffer(FileOffer {
            transfer_id,
            file_name,
            size_bytes: meta.len(),
            sha256_hex,
            mime_type,
        }));
        Ok(())
    }

    pub fn send_gamepad(&self, state: GamepadState) {
        self.send_input(InputEvent::Gamepad(state));
    }

    pub fn disconnect(&mut self) {
        self.stop_stream();
        self.ctl_tx = None;
        self.input_tx = None;
    }

    #[allow(dead_code)]
    pub fn file_port(&self) -> u16 {
        self.file_port
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_client_media_loop(
    host_ip: String,
    media_port: u16,
    session_id: u32,
    session_key: [u8; 32],
    stop: Arc<AtomicBool>,
    mut input_rx: Option<mpsc::UnboundedReceiver<InputEvent>>,
    start_inst: Instant,
    callbacks: Arc<dyn ClientCallbacks>,
) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
        callbacks.on_error("Failed to bind UDP socket".into());
        return;
    };
    let Ok(host_addr) = format!("{host_ip}:{media_port}").parse::<SocketAddr>() else {
        callbacks.on_error("Invalid host media address".into());
        return;
    };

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

    let mut hb_interval = tokio::time::interval(Duration::from_millis(120));
    let mut stats_interval = tokio::time::interval(Duration::from_secs(1));

    // Надсилаємо початковий Heartbeat, щоб хост дізнався наш UDP порт.
    let init_hb = coalescer.heartbeat_packet(start_inst.elapsed().as_micros() as u64);
    if let Ok(payload) = postcard::to_stdvec(&init_hb) {
        let h = UdpHeader::new(ChannelType::Input, 0, session_id, input_seq, 0, 0, 1, 0, payload.len() as u16);
        input_seq += 1;
        if cipher.seal(&h, &payload, &mut wire).is_ok() {
            let _ = sock.send_to(&wire, host_addr).await;
        }
    }

    while !stop.load(Ordering::Relaxed) {
        tokio::select! {
            recv = sock.recv_from(&mut recv_buf) => {
                let Ok((n, _)) = recv else { continue };
                let Ok(hdr) = cipher.open(&recv_buf[..n], &mut plain) else { continue };
                match hdr.channel {
                    ChannelType::Video => {
                        let (maybe_frame, need_idr) = reassembler.push_shard(&hdr, &plain, Instant::now());
                        if let Some(frame) = maybe_frame {
                            callbacks.on_video_frame(&frame.data, frame.keyframe);
                        }
                        if need_idr {
                            let fb = FeedbackEvent::RequestIdr {
                                last_good_frame_id: reassembler.last_completed_frame_id(),
                            };
                            if let Ok(p) = postcard::to_stdvec(&fb) {
                                let h = UdpHeader::new(ChannelType::Feedback, 0, session_id, fb_seq, 0, 0, 1, 0, p.len() as u16);
                                fb_seq += 1;
                                if cipher.seal(&h, &p, &mut wire).is_ok() {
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
                                    last_rtt_ms = (now_us.saturating_sub(echoed_timestamp_us) / 1000) as u32;
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            ev = async {
                match input_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(event) = ev {
                    let urgent = coalescer.push(event);
                    // Дренуємо решту подій у черзі без блокування.
                    if let Some(rx) = input_rx.as_mut() {
                        while let Ok(more) = rx.try_recv() {
                            coalescer.push(more);
                        }
                    }
                    let _ = urgent;
                    if let Some(pkt) = coalescer.drain_packet(start_inst.elapsed().as_micros() as u64) {
                        send_input_packet(&sock, host_addr, &cipher, session_id, &mut input_seq, &pkt, &mut wire).await;
                    }
                }
            }
            _ = hb_interval.tick() => {
                let hb = coalescer.heartbeat_packet(start_inst.elapsed().as_micros() as u64);
                send_input_packet(&sock, host_addr, &cipher, session_id, &mut input_seq, &hb, &mut wire).await;
            }
            _ = stats_interval.tick() => {
                let ping = FeedbackEvent::Ping {
                    timestamp_us: start_inst.elapsed().as_micros() as u64,
                };
                if let Ok(p) = postcard::to_stdvec(&ping) {
                    let h = UdpHeader::new(ChannelType::Feedback, 0, session_id, fb_seq, 0, 0, 1, 0, p.len() as u16);
                    fb_seq += 1;
                    if cipher.seal(&h, &p, &mut wire).is_ok() {
                        let _ = sock.send_to(&wire, host_addr).await;
                    }
                }
                callbacks.on_stats(last_rtt_ms, reassembler.fec_recovered_frames, reassembler.dropped_frames);
            }
        }
    }
}

async fn send_input_packet(
    sock: &UdpSocket,
    host_addr: SocketAddr,
    cipher: &PacketCipher,
    session_id: u32,
    seq: &mut u64,
    pkt: &InputPacket,
    wire: &mut Vec<u8>,
) {
    if let Ok(payload) = postcard::to_stdvec(pkt) {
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
