//! Plays on a Chromecast or Google TV. The device runs Google's stock media player and fetches
//! each song from a small web server here, so quality and queue are the same as locally.
use crate::audio::Output;
use crate::decode::{self, PART};
use crate::model::*;
use crate::resolve::Stream;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- discovery

/// Ask the local network for Cast devices (mDNS).
pub fn discover(wait: Duration) -> Result<Vec<Device>, String> {
    let s = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in ["_googlecast", "_tcp", "local"] {
        q.push(l.len() as u8);
        q.extend(l.as_bytes());
    }
    q.extend([0, 0, 12, 0x80, 1]); // PTR, answer to us directly
    let end = Instant::now() + wait;
    let mut again = Instant::now();
    let mut found: Vec<Device> = vec![];
    let mut buf = [0u8; 9000];
    while Instant::now() < end {
        if Instant::now() >= again {
            s.send_to(&q, "224.0.0.251:5353").map_err(|e| format!("network: {e}"))?;
            again = Instant::now() + Duration::from_millis(900);
        }
        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
        let Ok((n, from)) = s.recv_from(&mut buf) else { continue };
        for (name, model, port) in answers(&buf[..n]).unwrap_or_default() {
            let addr = SocketAddr::new(from.ip(), port).to_string();
            if found.iter().all(|d| d.addr != addr) {
                found.push(Device { name, model, addr });
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// Name, model and port of each device in a DNS response.
fn answers(d: &[u8]) -> Option<Vec<(String, String, u16)>> {
    let u16_at = |p: usize| Some(u16::from_be_bytes([*d.get(p)?, *d.get(p + 1)?]));
    // Returns the name and where it ends.
    let name = |mut p: usize| -> Option<(String, usize)> {
        let (mut s, mut end) = (String::new(), None);
        for _ in 0..64 {
            let l = *d.get(p)? as usize;
            if l == 0 {
                return Some((s, end.unwrap_or(p + 1)));
            } else if l & 0xc0 == 0xc0 {
                end = end.or(Some(p + 2));
                p = u16_at(p)? as usize & 0x3fff;
            } else {
                s += &String::from_utf8_lossy(d.get(p + 1..p + 1 + l)?);
                s.push('.');
                p += l + 1;
            }
        }
        None
    };
    let mut p = 12;
    for _ in 0..u16_at(4)? {
        p = name(p)?.1 + 4;
    }
    let mut all: HashMap<String, (String, String, u16)> = HashMap::new();
    for _ in 0..u16_at(6)? as u32 + u16_at(8)? as u32 + u16_at(10)? as u32 {
        let (who, q) = name(p)?;
        let (kind, len) = (u16_at(q)?, u16_at(q + 8)? as usize);
        let body = q + 10;
        let data = d.get(body..body + len)?;
        p = body + len;
        if !who.contains("_googlecast") {
            continue;
        }
        match kind {
            33 => all.entry(who).or_default().2 = u16_at(body + 4)?,
            16 => {
                let e = all.entry(who).or_default();
                let mut t = data;
                while let Some((&l, rest)) = t.split_first().filter(|(l, r)| r.len() >= **l as usize) {
                    let (s, rest) = rest.split_at(l as usize);
                    match String::from_utf8_lossy(s).split_once('=') {
                        Some(("fn", v)) => e.0 = v.into(),
                        Some(("md", v)) => e.1 = v.into(),
                        _ => {}
                    }
                    t = rest;
                }
            }
            _ => {}
        }
    }
    Some(all.into_values().filter(|x| !x.0.is_empty() && x.2 != 0).collect())
}

/// Find a device by name, or use an address as it is.
pub fn pick(name: &str) -> Result<Device, String> {
    let addr = if name.contains(':') { name.to_string() } else { format!("{name}:8009") };
    if let Ok(a) = addr.parse::<SocketAddr>() {
        return Ok(Device { name: a.ip().to_string(), addr, ..Default::default() });
    }
    let all = discover(Duration::from_secs(4))?;
    let low = name.to_lowercase();
    if let Some(d) = all.iter().find(|d| d.name.to_lowercase() == low) {
        return Ok(d.clone());
    }
    let some: Vec<&Device> = all.iter().filter(|d| d.name.to_lowercase().contains(&low)).collect();
    match some[..] {
        [d] => Ok(d.clone()),
        [] => Err(format!("no device called '{name}' answered (`musex cast` lists them)")),
        _ => Err(format!("'{name}' matches several devices: {}", some.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

// ---------------------------------------------------------------- web server for the device

struct Server {
    base: String,
    songs: Arc<Mutex<HashMap<String, Stream>>>,
    stop: Arc<AtomicBool>,
    addr: SocketAddr,
}

impl Server {
    /// Only `peer` is served, and only under a random path.
    fn start(ip: IpAddr, peer: IpAddr) -> io::Result<Self> {
        let l = TcpListener::bind((ip, 0))?;
        let addr = l.local_addr()?;
        let token = crate::ytm::nonce();
        let me = Server { base: format!("http://{addr}/{token}/"), songs: Default::default(), stop: Default::default(), addr };
        let (songs, stop) = (me.songs.clone(), me.stop.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                if stop.load(Relaxed) {
                    return;
                }
                if c.peer_addr().is_ok_and(|a| a.ip() == peer) {
                    let (songs, stop, token) = (songs.clone(), stop.clone(), token.clone());
                    std::thread::spawn(move || serve(c, &token, &songs, &stop));
                }
            }
        });
        Ok(me)
    }

    fn offer(&self, id: &str, s: &Stream) -> String {
        let mut m = self.songs.lock().unwrap();
        // The device may still be finishing the previous one.
        if m.len() > 3 {
            m.clear();
        }
        let key = crate::store::safe(id);
        m.insert(key.clone(), s.clone());
        format!("{}{key}", self.base)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
    }
}

/// Method, path, headers and body of a request.
pub fn read_request(c: &TcpStream) -> Option<(String, String, HashMap<String, String>, String)> {
    let _ = c.set_read_timeout(Some(Duration::from_secs(10)));
    let mut r = BufReader::new(c.take(16 << 10));
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut w = line.split_whitespace();
    let (method, path) = (w.next()?.to_string(), w.next()?.to_string());
    let mut head = HashMap::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).ok()? <= 2 {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            head.insert(k.to_lowercase(), v.trim().to_string());
        }
    }
    let len = head.get("content-length").and_then(|l| l.parse().ok()).unwrap_or(0).min(8 << 10);
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some((method, path, head, String::from_utf8_lossy(&body).into()))
}

fn serve(mut c: TcpStream, token: &str, songs: &Mutex<HashMap<String, Stream>>, stop: &AtomicBool) {
    let Some((method, path, head, _)) = read_request(&c) else { return };
    let song = path.strip_prefix('/').and_then(|p| p.strip_prefix(token)?.strip_prefix('/')).and_then(|k| songs.lock().unwrap().get(k).cloned());
    let (Some(s), "GET" | "HEAD") = (song, method.as_str()) else {
        let _ = c.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let range = head.get("range").and_then(|r| r.strip_prefix("bytes=")?.split_once('-').map(|(a, b)| (a.trim().parse::<u64>().ok(), b.trim().parse::<u64>().ok())));
    let from = match range {
        Some((Some(a), _)) => a,
        // The last bytes: the size has to be known first.
        Some((None, Some(n))) => decode::get(&s, 0, 1, stop).map_or(0, |r| r.1.saturating_sub(n)),
        _ => 0,
    };
    let Ok((mut part, total)) = decode::get(&s, from, PART, stop) else {
        let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let end = match range {
        Some((Some(_), Some(b))) => (b + 1).min(total),
        _ => total,
    };
    let kind = if s.native { "audio/mp4" } else { "audio/webm" };
    let first = match range {
        Some(_) => format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{total}", end.saturating_sub(1)),
        None => "200 OK".into(),
    };
    let h = format!(
        "HTTP/1.1 {first}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        end.saturating_sub(from)
    );
    if c.write_all(h.as_bytes()).is_err() || method == "HEAD" {
        return;
    }
    // The device stops reading while its buffer is full or playback is paused.
    let _ = c.set_write_timeout(Some(Duration::from_secs(3600)));
    let mut at = from;
    while at < end && !stop.load(Relaxed) {
        part.truncate((end - at) as usize);
        if c.write_all(&part).is_err() {
            return;
        }
        at += part.len() as u64;
        if at < end {
            match decode::get(&s, at, PART, stop) {
                Ok(p) => part = p.0,
                Err(_) => return,
            }
        }
    }
}

// ---------------------------------------------------------------- connection

/// Cast devices have self-signed certificates, so there is nothing to check them against.
#[derive(Debug)]
struct AnyCert;

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

const NS: &str = "urn:x-cast:com.google.cast.";
const PLAYER: &str = "CC1AD845";

struct Wire {
    tls: StreamOwned<ClientConnection, TcpStream>,
    buf: Vec<u8>,
    id: i64,
}

impl Wire {
    fn open(addr: &str) -> Result<Self, String> {
        let e = |e: &dyn std::fmt::Display| format!("could not connect: {e}");
        let a = addr.to_socket_addrs().map_err(|x| e(&x))?.next().ok_or("bad address")?;
        let tcp = TcpStream::connect_timeout(&a, Duration::from_secs(5)).map_err(|x| e(&x))?;
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(5)));
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
        let cfg = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|x| e(&x))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert))
            .with_no_client_auth();
        let mut conn = ClientConnection::new(Arc::new(cfg), ServerName::from(a.ip())).map_err(|x| e(&x))?;
        let mut tcp = tcp;
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|x| e(&x))?;
        }
        let _ = tcp.set_read_timeout(Some(Duration::from_millis(50)));
        Ok(Wire { tls: StreamOwned::new(conn, tcp), buf: vec![], id: 0 })
    }

    /// Returns the request id.
    fn send(&mut self, to: &str, ns: &str, mut v: Value) -> Result<i64, String> {
        self.id += 1;
        v["requestId"] = self.id.into();
        self.tls.write_all(&pack(to, &format!("{NS}{ns}"), &v.to_string())).and_then(|_| self.tls.flush()).map_err(|e| format!("connection lost: {e}"))?;
        Ok(self.id)
    }

    /// Next message, waiting briefly: sender, namespace, content.
    fn next(&mut self) -> Result<Option<(String, String, Value)>, String> {
        loop {
            if let Some(n) = self.buf.first_chunk::<4>().map(|n| u32::from_be_bytes(*n) as usize) {
                if n > 1 << 20 {
                    return Err("unexpected data".into());
                }
                if self.buf.len() >= n + 4 {
                    let m: Vec<u8> = self.buf.drain(..n + 4).skip(4).collect();
                    return Ok(unpack(&m));
                }
            }
            let mut b = [0; 4096];
            match self.tls.read(&mut b) {
                Ok(0) => return Err("connection closed".into()),
                Ok(n) => self.buf.extend_from_slice(&b[..n]),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(format!("connection lost: {e}")),
            }
        }
    }
}

/// Protocol buffer `CastMessage`, preceded by its length.
fn pack(to: &str, ns: &str, body: &str) -> Vec<u8> {
    let mut m = vec![0x08, 0]; // version
    text(&mut m, 2, "sender-0");
    text(&mut m, 3, to);
    text(&mut m, 4, ns);
    m.extend([0x28, 0]); // the content is text
    text(&mut m, 6, body);
    [&(m.len() as u32).to_be_bytes()[..], &m].concat()
}

fn text(m: &mut Vec<u8>, field: u8, s: &str) {
    m.push(field << 3 | 2);
    let mut l = s.len();
    while l > 127 {
        m.push(l as u8 | 128);
        l >>= 7;
    }
    m.push(l as u8);
    m.extend(s.as_bytes());
}

fn unpack(m: &[u8]) -> Option<(String, String, Value)> {
    let mut p = 0;
    let varint = |p: &mut usize| {
        let (mut v, mut s) = (0u64, 0);
        loop {
            let b = *m.get(*p)?;
            *p += 1;
            v |= ((b & 127) as u64).checked_shl(s)?;
            s += 7;
            if b < 128 {
                return Some(v);
            }
        }
    };
    let mut f: [String; 7] = Default::default();
    while p < m.len() {
        let key = varint(&mut p)?;
        let v = varint(&mut p)? as usize;
        if key & 7 == 2 {
            let s = m.get(p..p.checked_add(v)?)?;
            p += v;
            if let Some(x) = f.get_mut(key as usize >> 3) {
                *x = String::from_utf8_lossy(s).into();
            }
        }
    }
    let [_, _, from, _, ns, _, body] = f;
    Some((from, ns.strip_prefix(NS)?.to_string(), serde_json::from_str(&body).ok()?))
}

// ---------------------------------------------------------------- playback

pub enum Ev {
    Started(u64),
    /// Finished, or failed for the given reason.
    Ended(u64, Option<String>),
    /// Changed with the device's own remote.
    Volume(u8),
    Paused(bool),
    Gone(String),
}

enum Do {
    Load { no: u64, item: Box<Item>, stream: Box<Stream>, at: u64, paused: bool },
    Stop,
    Pause(bool),
    Seek(u64),
    Volume(u8),
    Close,
}

struct Clock {
    ms: u64,
    at: Instant,
    running: bool,
}

/// A connected device. Dropping it stops the device's player.
pub struct Cast {
    pub name: String,
    tx: Sender<Do>,
    clock: Arc<Mutex<Clock>>,
    done: Receiver<()>,
}

impl Cast {
    pub fn connect(d: &Device, out: Arc<Output>, report: impl Fn(Ev) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let (end, done) = channel();
        let clock = Arc::new(Mutex::new(Clock { ms: 0, at: Instant::now(), running: false }));
        let (c, addr) = (clock.clone(), d.addr.clone());
        std::thread::spawn(move || {
            if let Err(e) = (Link { clock: &c, out: &out, report: &report }).run(&addr, rx) {
                report(Ev::Gone(e));
            }
            let _ = end.send(());
        });
        Cast { name: d.name.clone(), tx, clock, done }
    }

    pub fn load(&self, no: u64, item: &Item, stream: &Stream, at: u64, paused: bool) {
        self.set(at);
        let _ = self.tx.send(Do::Load { no, item: Box::new(item.clone()), stream: Box::new(stream.clone()), at, paused });
    }
    pub fn stop(&self) {
        let _ = self.tx.send(Do::Stop);
    }
    pub fn pause(&self, p: bool) {
        let _ = self.tx.send(Do::Pause(p));
    }
    pub fn seek(&self, ms: u64) {
        self.set(ms);
        let _ = self.tx.send(Do::Seek(ms));
    }
    pub fn volume(&self, v: u8) {
        let _ = self.tx.send(Do::Volume(v));
    }
    fn set(&self, ms: u64) {
        *self.clock.lock().unwrap() = Clock { ms, at: Instant::now(), running: false };
    }
    pub fn pos_ms(&self) -> u64 {
        let c = self.clock.lock().unwrap();
        c.ms + if c.running { c.at.elapsed().as_millis() as u64 } else { 0 }
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        let _ = self.tx.send(Do::Close);
        // Long enough to say goodbye, unless the connection is what hangs.
        let _ = self.done.recv_timeout(Duration::from_millis(800));
    }
}

struct Link<'a> {
    clock: &'a Mutex<Clock>,
    out: &'a Output,
    report: &'a dyn Fn(Ev),
}

/// The song the device was last told to play.
struct Song {
    no: u64,
    request: i64,
    media: Option<i64>,
    started: bool,
    dur_ms: u64,
    /// Whether it should be playing, and what the device was told when loading.
    play: bool,
    autoplay: bool,
}

impl Link<'_> {
    fn set(&self, ms: u64, running: bool) {
        *self.clock.lock().unwrap() = Clock { ms, at: Instant::now(), running };
    }

    fn run(&self, addr: &str, rx: Receiver<Do>) -> Result<(), String> {
        let mut w = Wire::open(addr)?;
        let tcp = &w.tls.sock;
        let ip = |a: io::Result<SocketAddr>| a.map(|a| a.ip()).map_err(|e| e.to_string());
        let web = Server::start(ip(tcp.local_addr())?, ip(tcp.peer_addr())?).map_err(|e| format!("could not offer songs to the device: {e}"))?;
        let hello = json!({"type": "CONNECT", "origin": {}});
        w.send("receiver-0", "tp.connection", hello.clone())?;
        w.send("receiver-0", "receiver", json!({"type": "LAUNCH", "appId": PLAYER}))?;

        // Address and session of the player app once it runs.
        let mut app: Option<(String, String)> = None;
        let mut song: Option<Song> = None;
        let mut old_media = None;
        let (launched, mut heard, mut ping, mut poll, mut tick) = (Instant::now(), Instant::now(), Instant::now(), Instant::now(), Instant::now());
        // Status sent before a command took effect must not undo it.
        let past = Instant::now() - Duration::from_secs(9);
        let (mut told, mut told_volume) = (past, past);
        let mut volume = None;
        // Many TVs do not let others change their volume. Then the player's own is used, which
        // starts anew with each song.
        let (mut fixed, mut level) = (false, 100u8);
        let mut state = String::new();
        loop {
            while app.is_some() {
                let d = match rx.try_recv() {
                    Ok(d) => d,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => Do::Close,
                };
                let (to, session) = app.clone().unwrap();
                let media = song.as_ref().and_then(|s| s.media);
                match d {
                    Do::Load { no, item, stream, at, paused } => {
                        let url = web.offer(&item.id, &stream);
                        old_media = media.or(old_media);
                        told = Instant::now();
                        state.clear();
                        // Not before the volume is right.
                        let autoplay = !paused && !fixed;
                        let request = w.send(&to, "media", json!({
                            "type": "LOAD", "sessionId": session, "autoplay": autoplay, "currentTime": at as f64 / 1000.0,
                            "media": {
                                "contentId": url, "streamType": "BUFFERED",
                                "contentType": if stream.native { "audio/mp4" } else { "audio/webm" },
                                "duration": stream.dur.max(item.dur),
                                "metadata": {
                                    "metadataType": 3, "title": item.title, "artist": item.sub, "albumName": item.album,
                                    "images": [{"url": format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", item.id)}],
                                },
                            },
                        }))?;
                        song = Some(Song { no, request, media: None, started: false, dur_ms: stream.dur.max(item.dur) as u64 * 1000, play: !paused, autoplay });
                    }
                    Do::Stop => {
                        if let Some(m) = media {
                            old_media = media;
                            w.send(&to, "media", json!({"type": "STOP", "mediaSessionId": m}))?;
                        }
                        song = None;
                        self.set(0, false);
                    }
                    Do::Pause(p) => {
                        told = Instant::now();
                        if let Some(s) = &mut song {
                            s.play = !p;
                        }
                        if let Some(m) = media {
                            w.send(&to, "media", json!({"type": if p { "PAUSE" } else { "PLAY" }, "mediaSessionId": m}))?;
                        }
                    }
                    Do::Seek(ms) => {
                        told = Instant::now();
                        if let Some(m) = media {
                            w.send(&to, "media", json!({"type": "SEEK", "mediaSessionId": m, "currentTime": ms as f64 / 1000.0}))?;
                        }
                    }
                    Do::Volume(v) if fixed => {
                        level = v;
                        if let Some(m) = media {
                            w.send(&to, "media", stream_volume(m, v))?;
                        }
                    }
                    Do::Volume(v) => {
                        told_volume = Instant::now();
                        volume = Some(v);
                        w.send("receiver-0", "receiver", json!({"type": "SET_VOLUME", "volume": {"level": v as f64 / 100.0}}))?;
                    }
                    Do::Close => {
                        w.send("receiver-0", "receiver", json!({"type": "STOP", "sessionId": session}))?;
                        w.send("receiver-0", "tp.connection", json!({"type": "CLOSE"}))?;
                        w.tls.conn.send_close_notify();
                        let _ = w.tls.flush();
                        return Ok(());
                    }
                }
            }
            if app.is_none() && launched.elapsed() > Duration::from_secs(20) {
                return Err("the device did not start its player".into());
            }
            if ping.elapsed() > Duration::from_secs(5) {
                ping = Instant::now();
                w.send("receiver-0", "tp.heartbeat", json!({"type": "PING"}))?;
            }
            if let (Some((to, _)), Some(_)) = (&app, &song)
                && poll.elapsed() > Duration::from_secs(10)
            {
                poll = Instant::now();
                w.send(&to.clone(), "media", json!({"type": "GET_STATUS"}))?;
            }
            if heard.elapsed() > Duration::from_secs(20) {
                return Err("the device stopped answering".into());
            }
            if self.clock.lock().unwrap().running {
                self.out.heard.fetch_add(tick.elapsed().as_millis() as u64, Relaxed);
            }
            tick = Instant::now();

            let Some((from, ns, v)) = w.next()? else { continue };
            heard = Instant::now();
            match (ns.as_str(), v["type"].as_str().unwrap_or_default()) {
                ("tp.heartbeat", "PING") => _ = w.send(&from, "tp.heartbeat", json!({"type": "PONG"}))?,
                ("tp.connection", "CLOSE") if app.as_ref().is_some_and(|a| a.0 == from) => return Err("playback was ended on the device".into()),
                ("receiver", "LAUNCH_ERROR") => return Err(format!("the device refused: {}", v["reason"].as_str().unwrap_or("unknown reason"))),
                ("receiver", "RECEIVER_STATUS") => {
                    let s = &v["status"];
                    let was = std::mem::replace(&mut fixed, s["volume"]["controlType"] == "fixed");
                    if fixed && !was {
                        (self.report)(Ev::Volume(level));
                    }
                    if let Some(l) = s["volume"]["level"].as_f64().filter(|_| !fixed) {
                        let l = (l * 100.0).round() as u8;
                        if volume != Some(l) && told_volume.elapsed() > Duration::from_secs(1) {
                            volume = Some(l);
                            (self.report)(Ev::Volume(l));
                        }
                    }
                    let ours = s["applications"].as_array().into_iter().flatten().find(|a| a["appId"] == PLAYER);
                    match (&app, ours) {
                        (None, Some(a)) => {
                            if let (Some(t), Some(i)) = (a["transportId"].as_str(), a["sessionId"].as_str()) {
                                w.send(t, "tp.connection", hello.clone())?;
                                app = Some((t.into(), i.into()));
                            }
                        }
                        (Some(x), a) if a.is_none_or(|a| a["sessionId"] != x.1.as_str()) => return Err("the device was taken over or switched off".into()),
                        _ => {}
                    }
                }
                ("media", "MEDIA_STATUS") => {
                    for st in v["status"].as_array().into_iter().flatten() {
                        let Some(s) = &mut song else { continue };
                        let id = st["mediaSessionId"].as_i64();
                        if s.media.is_none() && (v["requestId"].as_i64() == Some(s.request) || id != old_media) {
                            s.media = id;
                            if let (Some(m), Some((to, _))) = (id, &app) {
                                if fixed {
                                    w.send(to, "media", stream_volume(m, level))?;
                                }
                                if s.play != s.autoplay {
                                    told = Instant::now();
                                    w.send(to, "media", json!({"type": if s.play { "PLAY" } else { "PAUSE" }, "mediaSessionId": m}))?;
                                }
                            }
                        }
                        if s.media != id || id.is_none() {
                            continue;
                        }
                        let now = st["playerState"].as_str().unwrap_or_default();
                        if now == "IDLE" {
                            let no = s.no;
                            let failed = match st["idleReason"].as_str() {
                                Some("FINISHED") => None,
                                Some("ERROR") => Some("the device could not play this song".to_string()),
                                _ => continue,
                            };
                            let end = if failed.is_none() { s.dur_ms } else { self.clock.lock().unwrap().ms };
                            self.set(end, false);
                            old_media = id;
                            song = None;
                            (self.report)(Ev::Ended(no, failed));
                            continue;
                        }
                        if let Some(t) = st["currentTime"].as_f64() {
                            self.set((t * 1000.0) as u64, now == "PLAYING");
                        }
                        if !s.started && matches!(now, "PLAYING" | "PAUSED") {
                            s.started = true;
                            (self.report)(Ev::Started(s.no));
                        }
                        if now != state && matches!(now, "PLAYING" | "PAUSED") {
                            state = now.into();
                            if told.elapsed() > Duration::from_millis(1500) {
                                (self.report)(Ev::Paused(now == "PAUSED"));
                            }
                        }
                    }
                }
                ("media", "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST") => {
                    if let Some(s) = song.take_if(|s| Some(s.request) == v["requestId"].as_i64()) {
                        (self.report)(Ev::Ended(s.no, Some("the device could not play this song".into())));
                    }
                }
                _ => {}
            }
        }
    }
}

fn stream_volume(media: i64, v: u8) -> Value {
    // Cubic like the local output, so that a step sounds the same.
    json!({"type": "SET_VOLUME", "mediaSessionId": media, "volume": {"level": (v as f64 / 100.0).powi(3)}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_packing() {
        let body = json!({"type": "LOAD", "title": "夜に駆ける".repeat(60)});
        let m = pack("receiver-0", "urn:x-cast:com.google.cast.media", &body.to_string());
        assert_eq!(u32::from_be_bytes(m[..4].try_into().unwrap()) as usize, m.len() - 4);
        assert_eq!(unpack(&m[4..]).unwrap(), ("sender-0".into(), "media".into(), body));
        assert!(unpack(&m[4..90]).is_none());
    }

    #[test]
    fn device_announcement() {
        let label = |s: &str| [vec![s.len() as u8], s.as_bytes().to_vec()].concat();
        let mut d = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 2];
        d.extend([label("_googlecast"), label("_tcp"), label("local"), vec![0]].concat());
        d.extend([0, 12, 0, 1, 0, 0, 0, 9, 0, 7]);
        let who = d.len() as u8;
        d.extend([label("id-1"), vec![0xc0, 12]].concat());
        d.extend([0xc0, who, 0, 33, 0, 1, 0, 0, 0, 9, 0, 7, 0, 0, 0, 0, 0x1f, 0x49, 0]);
        let txt = [label("md=Chromecast"), label("fn=Someone's TV")].concat();
        d.extend([0xc0, who, 0, 16, 0, 1, 0, 0, 0, 9, 0, txt.len() as u8]);
        d.extend(txt);
        assert_eq!(answers(&d).unwrap(), [("Someone's TV".to_string(), "Chromecast".to_string(), 8009)]);
        assert!(answers(&d[..d.len() - 3]).is_none());
    }
}
