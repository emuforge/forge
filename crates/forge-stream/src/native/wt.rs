//! **Native WebTransport client** over QUIC / HTTP/3 (`quinn` + `web-transport-proto` +
//! `selkies-wt`).
//!
//! Speaks the same wire protocol as Selkies' WebTransport server and `emuserver`'s WebTransport
//! bridge:
//! - One-time ticket + SHA-256 certificate hash pinning (`serverCertificateHashes` equivalent).
//! - Reliable bidirectional control stream for text commands, pings, close, and shard resend
//!   requests (`WT_AGAIN`).
//! - Unreliable QUIC datagrams carrying Reed-Solomon FEC video shards (`selkies_wt::join::Joiner`)
//!   and Opus audio packets, plus unidirectional fallback streams when datagrams are too small.
//! - Lightweight UDP smoke test ([`probe`]) using `0x0B` datagram pings.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::{BufMut, Bytes, BytesMut};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use selkies_wt::frame::{
    AGAIN_MAX, Framed, Kind, LANE_HEADER, LANE_LOOSE, Reader as FrameReader, header,
};
use selkies_wt::join::{Joiner, Whole};
use selkies_wt::order::{Order, Turn};
use selkies_wt::repair::OPCODE_SHARD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc as async_mpsc;
use tokio::task::JoinSet;
use web_transport_proto::{
    Capsule, ConnectRequest, ConnectResponse, Frame, Settings, StreamUni, VarInt, http,
};

/// HTTP/3 ALPN.
const ALPN: &[u8] = b"h3";
/// HTTP/3 `H3_NO_ERROR`.
const NO_ERROR: quinn::VarInt = quinn::VarInt::from_u32(0x100);
/// Datagram ping/pong opcode used for the UDP smoke test and keepalive.
pub const OPCODE_HERE: u8 = 0x0B;
/// Smoke test ping count and minimum required replies.
const TRIAL_PINGS: usize = 8;
const TRIAL_ANSWERS: usize = 5;
/// Overall timeout for handshake + smoke test.
const PROBE_TIMEOUT: Duration = Duration::from_millis(2000);
/// How often missing FEC shards are checked and requested.
const ASK_INTERVAL: Duration = Duration::from_millis(4);
/// Quiet/silent connection watchdog timers.
const QUIET_AFTER: Duration = Duration::from_secs(1);
const PING_EVERY: Duration = Duration::from_millis(250);
const SILENT_AFTER: Duration = Duration::from_secs(4);
/// Maximum reassembled control/stream message size (32 MiB).
const MESSAGE_MAX: usize = 32 * 1024 * 1024;
/// Maximum concurrent incoming unidirectional streams drained at once.
const MAX_UNI_STREAMS: usize = 16;

/// What `POST /api/.../webtransport` (or `/api/webtransport/probe`) returns.
#[derive(Clone, Debug, Deserialize)]
pub struct Offer {
    /// Explicit UDP port if different from the HTTPS/HTTP port the offer came from.
    #[serde(default)]
    pub port: Option<u16>,
    /// Lowercase hex SHA-256 hashes of the server's ephemeral WebTransport certificates.
    #[serde(default)]
    pub hashes: Vec<String>,
    /// One-time ticket embedded in the WebTransport `CONNECT` path.
    pub ticket: String,
}

/// Incoming message from a live WebTransport stream session.
#[derive(Debug)]
pub enum Incoming {
    /// UTF-8 text control message (identical to WebSocket text frames).
    Text(String),
    /// Binary media frame (video or audio, identical to WebSocket binary frames).
    Binary(Vec<u8>),
    /// Connection closed or errored.
    Closed(String),
}

enum Outgoing {
    Text(String),
    Close,
}

/// Trusts only the certificate SHA-256 hashes returned by the authenticated HTTPS offer.
#[derive(Debug)]
struct PinnedHashes {
    hashes: Vec<[u8; 32]>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedHashes {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if self.hashes.contains(&digest) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General("WebTransport certificate hash did not match offer".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("QUIC requires TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn parse_hex_hash(hex: &str) -> Option<[u8; 32]> {
    let clean: String = hex.chars().filter(|c| *c != ':' && !c.is_whitespace()).collect();
    if clean.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn client_config(hashes: &[String]) -> Result<quinn::ClientConfig, String> {
    let parsed: Vec<[u8; 32]> = hashes.iter().filter_map(|h| parse_hex_hash(h)).collect();
    if parsed.is_empty() {
        return Err("WebTransport offer contained no valid certificate hashes".into());
    }
    #[expect(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(PinnedHashes { hashes: parsed, provider: Arc::clone(&provider) });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS 1.3 config failed: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let quic_tls =
        QuicClientConfig::try_from(tls).map_err(|e| format!("QUIC TLS config failed: {e}"))?;
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_uni_streams(128u32.into())
        .stream_receive_window((8u32 * 1024 * 1024).into())
        .receive_window((16u32 * 1024 * 1024).into())
        .datagram_receive_buffer_size(Some(4 * 1024 * 1024))
        .keep_alive_interval(Some(Duration::from_secs(2)))
        .max_idle_timeout(quinn::IdleTimeout::try_from(Duration::from_secs(10)).ok());
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic_tls));
    cfg.transport_config(Arc::new(transport));
    Ok(cfg)
}

struct OpenedSession {
    _endpoint: Endpoint,
    conn: Connection,
    _settings: (SendStream, RecvStream),
    connect_send: SendStream,
    connect_recv: RecvStream,
    session_id: VarInt,
    datagram_prefix: Bytes,
}

async fn open_session(
    host: &str,
    default_port: u16,
    origin: &str,
    offer: &Offer,
) -> Result<OpenedSession, String> {
    let port = offer.port.unwrap_or(default_port);
    let clean_host = host.trim_matches(['[', ']']);
    let addrs: Vec<SocketAddr> = (clean_host, port)
        .to_socket_addrs()
        .map_err(|e| format!("{clean_host}:{port}: {e}"))?
        .take(4)
        .collect();
    if addrs.is_empty() {
        return Err(format!("{clean_host}:{port} resolved to no address"));
    }
    let cfg = client_config(&offer.hashes)?;
    let mut last_err = String::from("no address succeeded");
    let mut connected = None;
    for addr in addrs {
        let bind = if addr.is_ipv4() {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        };
        let Ok(endpoint) = Endpoint::client(bind) else {
            continue;
        };
        match endpoint.connect_with(cfg.clone(), addr, clean_host) {
            Ok(connecting) => match connecting.await {
                Ok(conn) => {
                    connected = Some((endpoint, conn));
                    break;
                }
                Err(e) => last_err = e.to_string(),
            },
            Err(e) => last_err = e.to_string(),
        }
    }
    let (endpoint, conn) = connected.ok_or(last_err)?;

    let mut settings = Settings::default();
    settings.enable_webtransport(1);
    let mut ours = conn.open_uni().await.map_err(|e| e.to_string())?;
    settings.write(&mut ours).await.map_err(|e| e.to_string())?;
    let mut theirs = conn.accept_uni().await.map_err(|e| e.to_string())?;
    let peer_settings = Settings::read(&mut theirs).await.map_err(|e| e.to_string())?;
    if peer_settings.supports_webtransport() == 0 {
        return Err("server HTTP/3 does not advertise WebTransport".into());
    }

    let (mut connect_send, mut connect_recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    let host_part =
        if clean_host.contains(':') { format!("[{clean_host}]") } else { clean_host.to_owned() };
    let url: url::Url = format!("https://{host_part}:{port}/{}", offer.ticket)
        .parse()
        .map_err(|e| format!("invalid WebTransport URL: {e}"))?;
    let origin_val =
        http::HeaderValue::from_str(origin).map_err(|e| format!("invalid origin header: {e}"))?;
    let req = ConnectRequest::new(url).with_header(http::header::ORIGIN, origin_val);
    req.write(&mut connect_send).await.map_err(|e| e.to_string())?;
    let resp = ConnectResponse::read(&mut connect_recv).await.map_err(|e| e.to_string())?;
    if resp.status != http::StatusCode::OK {
        return Err(format!("WebTransport CONNECT refused ({})", resp.status));
    }
    let session_id = VarInt::try_from(quinn::VarInt::from(connect_send.id()).into_inner())
        .map_err(|e| e.to_string())?;
    let mut prefix = BytesMut::new();
    VarInt::try_from(session_id.into_inner() / 4).map_err(|e| e.to_string())?.encode(&mut prefix);
    Ok(OpenedSession {
        _endpoint: endpoint,
        conn,
        _settings: (ours, theirs),
        connect_send,
        connect_recv,
        session_id,
        datagram_prefix: prefix.freeze(),
    })
}

async fn datagram_trial(conn: &Connection, prefix: &[u8]) -> Result<(), String> {
    let mut ping = BytesMut::with_capacity(prefix.len() + 1);
    ping.put_slice(prefix);
    ping.put_u8(OPCODE_HERE);
    let ping = ping.freeze();

    let mut replies = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1400);
    for _ in 0..TRIAL_PINGS {
        if conn.send_datagram(ping.clone()).is_err() {
            return Err("QUIC datagrams not supported on this path".into());
        }
    }
    while replies < TRIAL_ANSWERS {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, conn.read_datagram()).await {
            Ok(Ok(dgram)) => {
                if dgram.starts_with(prefix) && dgram.get(prefix.len()) == Some(&OPCODE_HERE) {
                    replies += 1;
                }
            }
            Ok(Err(e)) => return Err(format!("datagram read failed: {e}")),
            Err(_) => break,
        }
    }
    if replies >= TRIAL_ANSWERS {
        Ok(())
    } else {
        Err(format!("UDP datagram smoke test failed ({replies}/{TRIAL_PINGS} replies)"))
    }
}

fn close_capsule(code: u32) -> Bytes {
    let mut capsule = BytesMut::new();
    Capsule::CloseWebTransportSession { code, reason: String::new() }.encode(&mut capsule);
    let mut framed = BytesMut::from(&[0u8][..]);
    VarInt::from_u32(capsule.len() as u32).encode(&mut framed);
    framed.extend_from_slice(&capsule);
    framed.freeze()
}

/// Runs a full QUIC + UDP datagram smoke test against a server probe offer.
///
/// # Errors
/// Returns an explanation if QUIC handshake, WebTransport CONNECT, or UDP datagram echo fails.
pub fn probe(host: &str, default_port: u16, origin: &str, offer: &Offer) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime failed: {e}"))?;
    rt.block_on(async {
        tokio::time::timeout(PROBE_TIMEOUT, async {
            let mut opened = open_session(host, default_port, origin, offer).await?;
            let result = datagram_trial(&opened.conn, &opened.datagram_prefix).await;
            let _ = opened.connect_send.write_chunk(close_capsule(0)).await;
            let _ = opened.connect_send.finish();
            opened.conn.close(NO_ERROR, b"");
            result
        })
        .await
        .map_err(|_| "WebTransport UDP smoke test timed out".to_owned())?
    })
}

/// A live native WebTransport client wrapping a dedicated single-thread Tokio driver.
pub struct Client {
    inbox: mpsc::Receiver<Incoming>,
    outbox: async_mpsc::UnboundedSender<Outgoing>,
    driver: Option<JoinHandle<()>>,
}

impl Client {
    /// Connects to a server WebTransport stream session and verifies UDP datagrams flow.
    ///
    /// # Errors
    /// Returns an explanation if the QUIC handshake or datagram trial fails.
    pub fn connect(
        host: &str,
        default_port: u16,
        origin: &str,
        offer: &Offer,
    ) -> Result<Self, String> {
        let host = host.to_owned();
        let origin = origin.to_owned();
        let offer = offer.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let (in_tx, in_rx) = mpsc::channel::<Incoming>();
        let (out_tx, out_rx) = async_mpsc::unbounded_channel::<Outgoing>();

        let driver = std::thread::Builder::new()
            .name("stream-wt".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build()
                else {
                    let _ = ready_tx.send(Err("failed to start WebTransport runtime".into()));
                    return;
                };
                rt.block_on(run_driver(host, default_port, origin, offer, ready_tx, in_tx, out_rx));
            })
            .map_err(|e| format!("failed to spawn WebTransport thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { inbox: in_rx, outbox: out_tx, driver: Some(driver) }),
            Ok(Err(e)) => {
                let _ = driver.join();
                Err(e)
            }
            Err(_) => {
                let _ = driver.join();
                Err("WebTransport driver exited before connecting".into())
            }
        }
    }

    /// Reads the next incoming message, waiting up to `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Incoming, RecvTimeoutError> {
        self.inbox.recv_timeout(timeout)
    }

    /// Queues a UTF-8 control text message on the reliable WebTransport control stream.
    ///
    /// # Errors
    /// Returns an error if the session has already closed.
    pub fn send_text(&self, text: String) -> Result<(), String> {
        self.outbox.send(Outgoing::Text(text)).map_err(|_| "WebTransport closed".into())
    }

    /// Closes the WebTransport session cleanly.
    pub fn close(&self) {
        let _ = self.outbox.send(Outgoing::Close);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.outbox.send(Outgoing::Close);
        if let Some(driver) = self.driver.take() {
            let _ = driver.join();
        }
    }
}

async fn write_framed(
    send: &mut SendStream,
    kind: Kind,
    mark: u32,
    payload: &[u8],
) -> Result<(), String> {
    let head = header(kind, payload.len() as u32, mark);
    send.write_all(&head).await.map_err(|e| e.to_string())?;
    if !payload.is_empty() {
        send.write_all(payload).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn read_uni_bulk(mut recv: RecvStream) -> Option<(u8, Whole)> {
    let kind = VarInt::read(&mut recv).await.ok()?;
    if StreamUni(kind) != StreamUni::WEBTRANSPORT {
        return None;
    }
    let _session = VarInt::read(&mut recv).await.ok()?;
    let mut all = Bytes::from(recv.read_to_end(LANE_HEADER + MESSAGE_MAX).await.ok()?);
    let &[lane, a, b, c, d, e, f, g, h] = all.first_chunk::<LANE_HEADER>()?;
    let whole = Whole {
        number: u32::from_be_bytes([a, b, c, d]),
        controls: u32::from_be_bytes([e, f, g, h]),
        data: all.split_off(LANE_HEADER),
    };
    Some((lane, whole))
}

async fn run_driver(
    host: String,
    default_port: u16,
    origin: String,
    offer: Offer,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
    in_tx: mpsc::Sender<Incoming>,
    mut out_rx: async_mpsc::UnboundedReceiver<Outgoing>,
) {
    let opened = match tokio::time::timeout(
        PROBE_TIMEOUT,
        open_session(&host, default_port, &origin, &offer),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
        Err(_) => {
            let _ = ready_tx.send(Err("WebTransport connect timed out".into()));
            return;
        }
    };

    if let Err(e) = datagram_trial(&opened.conn, &opened.datagram_prefix).await {
        opened.conn.close(NO_ERROR, b"");
        let _ = ready_tx.send(Err(e));
        return;
    }

    // Open the bidirectional control stream and write its WebTransport stream header.
    let (mut ctrl_send, mut ctrl_recv) = match opened.conn.open_bi().await {
        Ok(pair) => pair,
        Err(e) => {
            opened.conn.close(NO_ERROR, b"");
            let _ = ready_tx.send(Err(format!("control stream open failed: {e}")));
            return;
        }
    };
    let mut bi_head = BytesMut::new();
    Frame::WEBTRANSPORT.encode(&mut bi_head);
    opened.session_id.encode(&mut bi_head);
    if let Err(e) = ctrl_send.write_all(&bi_head).await {
        opened.conn.close(NO_ERROR, b"");
        let _ = ready_tx.send(Err(format!("control stream header failed: {e}")));
        return;
    }

    let _ = ready_tx.send(Ok(()));

    let OpenedSession {
        _endpoint,
        conn,
        _settings,
        mut connect_send,
        mut connect_recv,
        datagram_prefix,
        ..
    } = opened;

    let taken = Arc::new(AtomicU32::new(0));
    let mut ctrl_reader = FrameReader::new(MESSAGE_MAX);
    let mut ctrl_buf = vec![0u8; 16 * 1024];
    let mut joiner = Joiner::default();
    let mut order = Order::default();
    let mut uni_tasks: JoinSet<Option<(u8, Whole)>> = JoinSet::new();
    let mut ask_tick = tokio::time::interval(ASK_INTERVAL);
    let mut watch_tick = tokio::time::interval(PING_EVERY);
    let mut last_seen = Instant::now();
    let mut connect_buf = [0u8; 256];
    let mut ping_dgram = BytesMut::with_capacity(datagram_prefix.len() + 1);
    ping_dgram.put_slice(&datagram_prefix);
    ping_dgram.put_u8(OPCODE_HERE);
    let ping_dgram = ping_dgram.freeze();

    let close_reason = 'session: loop {
        // Drain any ordered messages ready for delivery.
        while let Some(turn) = order.turn() {
            taken.store(order.taken(), Ordering::Relaxed);
            match turn {
                Turn::Bulk(data) => {
                    if in_tx.send(Incoming::Binary(data.to_vec())).is_err() {
                        break 'session String::from("stream stopped");
                    }
                }
                Turn::Control(Kind::Text, data) => {
                    if let Ok(text) = String::from_utf8(data.to_vec())
                        && in_tx.send(Incoming::Text(text)).is_err()
                    {
                        break 'session String::from("stream stopped");
                    }
                }
                Turn::Control(Kind::Binary, data) => {
                    if in_tx.send(Incoming::Binary(data.to_vec())).is_err() {
                        break 'session String::from("stream stopped");
                    }
                }
                Turn::Control(Kind::Ping, data) => {
                    let mark = taken.load(Ordering::Relaxed);
                    if write_framed(&mut ctrl_send, Kind::Pong, mark, &data).await.is_err() {
                        break 'session String::from("control stream write failed");
                    }
                }
                Turn::Control(Kind::Close, _) => {
                    break 'session String::from("server closed WebTransport session");
                }
                Turn::Control(_, _) => {}
            }
        }

        tokio::select! {
            out = out_rx.recv() => {
                match out {
                    Some(Outgoing::Text(text)) => {
                        let mark = taken.load(Ordering::Relaxed);
                        if let Err(e) = write_framed(&mut ctrl_send, Kind::Text, mark, text.as_bytes()).await {
                            break 'session format!("control write failed: {e}");
                        }
                    }
                    Some(Outgoing::Close) | None => {
                        let mark = taken.load(Ordering::Relaxed);
                        let _ = write_framed(&mut ctrl_send, Kind::Close, mark, &1000u16.to_be_bytes()).await;
                        break 'session String::from("closed by client");
                    }
                }
            }
            read = ctrl_recv.read(&mut ctrl_buf) => {
                match read {
                    Ok(Some(n)) => {
                        last_seen = Instant::now();
                        ctrl_reader.push(&ctrl_buf[..n]);
                        loop {
                            match ctrl_reader.message() {
                                Ok(Some(Framed { kind: Kind::Quiet, mark, .. })) => {
                                    let _ = joiner.sent(mark, Instant::now());
                                }
                                Ok(Some(Framed { kind, mark, data })) => {
                                    if order.control(kind, mark, data).is_err() {
                                        break 'session String::from("control ordering overflow");
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    break 'session format!("control frame error: {e}");
                                }
                            }
                        }
                    }
                    Ok(None) => break 'session String::from("control stream ended"),
                    Err(e) => break 'session format!("control read error: {e}"),
                }
            }
            dgram = conn.read_datagram() => {
                match dgram {
                    Ok(bytes) => {
                        last_seen = Instant::now();
                        if !bytes.starts_with(&datagram_prefix) {
                            continue;
                        }
                        let payload = bytes.slice(datagram_prefix.len()..);
                        let Some(&first) = payload.first() else { continue };
                        if first == OPCODE_HERE {
                            continue;
                        }
                        if first == OPCODE_SHARD {
                            match joiner.push(&payload, Instant::now()) {
                                Ok(Some(whole)) => {
                                    if order.bulk(whole.number, whole.controls, whole.data).is_err() {
                                        break 'session String::from("bulk ordering overflow");
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => break 'session format!("shard join error: {e}"),
                            }
                        } else if in_tx.send(Incoming::Binary(payload.to_vec())).is_err() {
                            break 'session String::from("stream stopped");
                        }
                    }
                    Err(e) => break 'session format!("QUIC connection lost: {e}"),
                }
            }
            uni = conn.accept_uni(), if uni_tasks.len() < MAX_UNI_STREAMS => {
                match uni {
                    Ok(recv) => {
                        last_seen = Instant::now();
                        uni_tasks.spawn(read_uni_bulk(recv));
                    }
                    Err(e) => break 'session format!("QUIC uni accept lost: {e}"),
                }
            }
            Some(done) = uni_tasks.join_next(), if !uni_tasks.is_empty() => {
                if let Ok(Some((lane, whole))) = done {
                    last_seen = Instant::now();
                    if lane == LANE_LOOSE {
                        if in_tx.send(Incoming::Binary(whole.data.to_vec())).is_err() {
                            break 'session String::from("stream stopped");
                        }
                    } else if order.bulk(whole.number, whole.controls, whole.data).is_err() {
                        break 'session String::from("bulk ordering overflow");
                    }
                }
            }
            cap = connect_recv.read(&mut connect_buf) => {
                match cap {
                    Ok(None) | Err(_) => break 'session String::from("WebTransport session ended"),
                    Ok(Some(_)) => {}
                }
            }
            _ = ask_tick.tick(), if joiner.waits() => {
                let missing = joiner.missing(Instant::now());
                if !missing.is_empty() {
                    let mark = taken.load(Ordering::Relaxed);
                    for m in missing {
                        let places = if m.places.len() > AGAIN_MAX { &[][..] } else { &m.places };
                        let mut req = BytesMut::with_capacity(4 + 2 * places.len());
                        req.put_u32(m.number);
                        req.put_slice(places.as_flattened());
                        if write_framed(&mut ctrl_send, Kind::Again, mark, &req).await.is_err() {
                            break 'session String::from("failed sending shard request");
                        }
                    }
                }
            }
            _ = watch_tick.tick() => {
                let idle = last_seen.elapsed();
                if idle >= SILENT_AFTER {
                    break 'session String::from("WebTransport peer timed out");
                }
                if idle >= QUIET_AFTER {
                    let _ = conn.send_datagram(ping_dgram.clone());
                }
            }
        }
    };

    let _ = in_tx.send(Incoming::Closed(close_reason));
    let _ = connect_send.write_chunk(close_capsule(0)).await;
    let _ = connect_send.finish();
    conn.close(NO_ERROR, b"");
}
