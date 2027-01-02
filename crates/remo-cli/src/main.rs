use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use remo_crypto::{
    build_client_config, build_server_config, derive_sas_pin, export_tls_keying_material_client,
    export_tls_keying_material_server, DeviceIdentity, PacketCipher, TlsTrustMode,
};
use remo_proto::codec::{negotiate_codec, VideoCodec};
use remo_transport::{FrameReassembler, LossEstimator, VideoPacketizer};
use rand::Rng;
use rustls_pki_types::ServerName;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[derive(Parser)]
#[command(name = "remo-cli", about = "Remo diagnostics, pairing self-test & UDP/FEC benchmark")]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Запускає loopback UDP бенчмарк (AEAD ChaCha20-Poly1305 + Reed-Solomon FEC) з імітацією втрат.
    Bench {
        #[arg(long, default_value_t = 120)]
        fps: u32,
        #[arg(long, default_value_t = 35)]
        bitrate_mbps: u32,
        #[arg(long, default_value_t = 0.05)]
        loss: f64,
        #[arg(long, default_value_t = 3)]
        duration_sec: u64,
        #[arg(long, default_value_t = 15)]
        fec_percent: u8,
    },
    /// Виконує локальний тест mTLS 1.3 TOFU + 6-значний SAS PIN + pinned mTLS.
    PairDemo,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();

    match cli.cmd {
        Command::Bench {
            fps,
            bitrate_mbps,
            loss,
            duration_sec,
            fec_percent,
        } => run_bench(fps, bitrate_mbps, loss, duration_sec, fec_percent).await?,
        Command::PairDemo => run_pair_demo().await?,
    }
    Ok(())
}

fn bind_udp_with_buffers(
    addr: std::net::SocketAddr,
    recv_buf: usize,
    send_buf: usize,
) -> std::io::Result<UdpSocket> {
    let domain = if addr.is_ipv6() {
        socket2::Domain::IPV6
    } else {
        socket2::Domain::IPV4
    };
    let sock = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(recv_buf);
    let _ = sock.set_send_buffer_size(send_buf);
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_sock)
}

async fn run_bench(
    fps: u32,
    bitrate_mbps: u32,
    loss_rate: f64,
    duration_sec: u64,
    fec_percent: u8,
) -> Result<(), Box<dyn std::error::Error>> {
    let best = negotiate_codec(
        &[VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264],
        &[VideoCodec::Hevc, VideoCodec::H264],
        None,
    );
    println!("Negotiated sample codec (efficiency-first): {best:?}");

    const BENCH_BUF_BYTES: usize = 4 * 1024 * 1024;
    let bind_lo: std::net::SocketAddr = "127.0.0.1:0".parse()?;
    let tx_sock = bind_udp_with_buffers(bind_lo, BENCH_BUF_BYTES, BENCH_BUF_BYTES)?;
    let rx_sock = bind_udp_with_buffers(bind_lo, BENCH_BUF_BYTES, BENCH_BUF_BYTES)?;
    let rx_addr = rx_sock.local_addr()?;

    let mut session_key = [0u8; 32];
    rand::rng().fill(&mut session_key);
    let session_id = 0x4C41_4E4C;

    let tx_cipher = PacketCipher::new(&session_key, session_id, true);
    let mut rx_cipher = PacketCipher::new(&session_key, session_id, false);
    let mut packetizer = VideoPacketizer::new(session_id, fec_percent);
    let mut reassembler = FrameReassembler::new();
    let mut loss_est = LossEstimator::new(10, 35);

    let total_frames = fps as u64 * duration_sec;
    let avg_frame_bytes = ((bitrate_mbps as f64 * 1_000_000.0) / 8.0 / fps as f64)
        .round()
        .clamp(1000.0, 200_000.0) as usize;
    let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);

    let mut latencies_us = Vec::with_capacity(total_frames as usize);
    let mut total_shards_sent: u64 = 0;
    let mut total_shards_dropped: u64 = 0;
    let mut total_bytes_sent: u64 = 0;
    let mut idr_requests: u64 = 0;

    let mut rng = rand::rng();
    let mut wire = Vec::with_capacity(1200);
    let mut recv_buf = [0u8; 2048];
    let mut plain = Vec::with_capacity(1200);
    let start_all = Instant::now();

    let mut sent_frames: std::collections::HashMap<u32, (Vec<u8>, Instant)> =
        std::collections::HashMap::new();

    for f in 0..total_frames {
        let is_key = f % fps as u64 == 0;
        let frame_size = if is_key {
            (avg_frame_bytes * 2).min(200_000)
        } else {
            avg_frame_bytes
        };
        let frame_data: Vec<u8> = (0..frame_size).map(|i| ((i + f as usize) % 251) as u8).collect();

        let t0 = Instant::now();
        let (frame_id, shards) = packetizer.packetize_frame(&frame_data, is_key)?;
        sent_frames.insert(frame_id, (frame_data, t0));
        if sent_frames.len() > 32 {
            let min_keep = frame_id.saturating_sub(32);
            sent_frames.retain(|&id, _| id >= min_keep);
        }
        let mut frame_dropped = 0u64;

        for shard in &shards {
            tx_cipher.seal(&shard.header, &shard.payload, &mut wire)?;
            total_shards_sent += 1;
            total_bytes_sent += wire.len() as u64;
            if rng.random::<f64>() < loss_rate {
                total_shards_dropped += 1;
                frame_dropped += 1;
                continue;
            }
            tx_sock.send_to(&wire, rx_addr).await?;
        }

        // Оновлюємо адаптивний FEC за поточними втратами.
        if !shards.is_empty() {
            let permille = ((frame_dropped * 1000) / shards.len() as u64) as u16;
            loss_est.observe_loss_permille(permille);
            packetizer.set_fec_percent(loss_est.recommended_fec_percent());
        }

        // Читаємо всі доставлені пакети для поточного кадру (з коротким таймаутом).
        let mut frame_ok = false;
        while let Ok(Ok((n, _))) =
            tokio::time::timeout(Duration::from_millis(2), rx_sock.recv_from(&mut recv_buf)).await
        {
            let hdr = rx_cipher.open(&recv_buf[..n], &mut plain)?;
            let (maybe_frame, need_idr) =
                reassembler.push_shard(&hdr, &plain, Instant::now());
            if need_idr {
                idr_requests += 1;
            }
            if let Some(frame) = maybe_frame {
                if let Some((expected, sent_at)) = sent_frames.remove(&frame.frame_id) {
                    assert_eq!(frame.data, expected, "corrupted frame after FEC!");
                    latencies_us.push(sent_at.elapsed().as_micros() as u64);
                }
                frame_ok = true;
            }
        }
        let _ = frame_ok;

        let next_tick = start_all + frame_interval * (f as u32 + 1);
        let now = Instant::now();
        if next_tick > now {
            tokio::time::sleep(next_tick - now).await;
        }
    }

    let elapsed = start_all.elapsed().as_secs_f64();
    latencies_us.sort_unstable();
    let pct = |p: f64| -> f64 {
        if latencies_us.is_empty() {
            return 0.0;
        }
        let idx = ((latencies_us.len() - 1) as f64 * p).round() as usize;
        latencies_us[idx] as f64 / 1000.0
    };
    let mbps = (total_bytes_sent as f64 * 8.0) / elapsed / 1_000_000.0;

    println!("=== Remo UDP+AEAD+FEC Loopback Benchmark ===");
    println!("Target: {fps} FPS, {bitrate_mbps} Mbps, simulated loss={:.1}%", loss_rate * 100.0);
    println!("Duration: {elapsed:.2}s | Throughput sent: {mbps:.2} Mbps");
    println!(
        "Shards: sent={total_shards_sent}, dropped={total_shards_dropped} ({:.2}%)",
        (total_shards_dropped as f64 / total_shards_sent.max(1) as f64) * 100.0
    );
    println!(
        "Frames: total={total_frames}, completed={}, fec_recovered={}, unrecoverable_dropped={}, idr_requests={idr_requests}",
        reassembler.total_completed_frames,
        reassembler.fec_recovered_frames,
        reassembler.dropped_frames
    );
    println!(
        "Pipeline latency (pack+encrypt+UDP+decrypt+FEC): p50={:.3} ms | p95={:.3} ms | p99={:.3} ms",
        pct(0.50),
        pct(0.95),
        pct(0.99)
    );
    println!("Final adaptive FEC parity: {}%", packetizer.fec_percent());
    Ok(())
}

async fn run_pair_demo() -> Result<(), Box<dyn std::error::Error>> {
    let host_id = DeviceIdentity::generate("Demo-Windows-PC")?;
    let client_id = DeviceIdentity::generate("Demo-Android-Phone")?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let acceptor = TlsAcceptor::from(build_server_config(&host_id, TlsTrustMode::PairingTofu)?);
    let srv = tokio::spawn(async move {
        let (sock, _) = listener.accept().await?;
        let tls = acceptor.accept(sock).await?;
        let (_, conn) = tls.get_ref();
        let ekm = export_tls_keying_material_server(conn)?;
        Ok::<String, Box<dyn std::error::Error + Send + Sync>>(derive_sas_pin(&ekm))
    });

    let connector = TlsConnector::from(build_client_config(&client_id, TlsTrustMode::PairingTofu)?);
    let sock = TcpStream::connect(addr).await?;
    let sni = ServerName::try_from("remo.local")?;
    let cli_tls = connector.connect(sni, sock).await?;
    let (_, cli_conn) = cli_tls.get_ref();
    let cli_pin = derive_sas_pin(&export_tls_keying_material_client(cli_conn)?);
    let srv_pin = srv.await?.map_err(|e| format!("{e}"))?;

    println!("Host fingerprint:   {}", host_id.fingerprint_hex());
    println!("Client fingerprint: {}", client_id.fingerprint_hex());
    println!("SAS PIN (Host):     {srv_pin}");
    println!("SAS PIN (Client):   {cli_pin}");
    assert_eq!(cli_pin, srv_pin, "SAS PIN mismatch!");
    println!("Pairing TLS 1.3 TOFU + SAS verified successfully.");
    Ok(())
}
