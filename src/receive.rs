//! Makes MuseX a "TV" for the YouTube and YouTube Music phone apps. Phones find it on the local
//! network (DIAL) or link with a code; after that both sides talk through YouTube's servers.
use crate::cast::read_request;
use crate::model::*;
use crate::ytm::nonce;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const API: &str = "https://www.youtube.com/api/lounge";
const NAME: &str = "MuseX";

/// Name shown on phones; the computer's name tells several MuseX apart.
pub fn title() -> String {
    let mut b = [0u8; 256];
    // The last byte stays zero even if the name had to be cut.
    let ok = unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len() - 1) } == 0;
    let host = String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).into_owned();
    title_for(if ok { &host } else { "" })
}

fn title_for(host: &str) -> String {
    // Without the domain, and safe to put into XML.
    let host: String = host.split('.').next().unwrap_or_default().chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_')).collect();
    if host.is_empty() || host == "localhost" { NAME.into() } else { format!("{NAME} - {host}") }
}
/// YouTube and YouTube Music each get their own connection, as on a real TV.
const THEMES: [&str; 2] = ["cl", "m"];

/// What the phone wants.
#[derive(Debug, PartialEq)]
pub enum Ask {
    Play { ids: Vec<String>, index: usize, at_ms: u64 },
    /// The queue changed around the current song.
    Queue(Vec<String>),
    Pause(bool),
    Next,
    Prev,
    Seek(u64),
    Volume(u8),
    Stop,
    /// Name of the connected phone, empty when it left.
    Phone(String),
    Code(Result<String, String>),
    Trouble(String),
}

/// What phones are told about playback.
#[derive(Clone, Default, PartialEq)]
pub struct Snap {
    pub video: String,
    pub index: usize,
    pub pos_ms: u64,
    pub dur_ms: u64,
    pub playing: bool,
    pub loading: bool,
    pub volume: u8,
    pub prev: bool,
    pub next: bool,
}

type Fields = Vec<(String, String)>;
type Out = Vec<(&'static str, Fields)>;

#[derive(Default)]
struct Shared {
    snap: Snap,
    when: Option<Instant>,
    /// Which of `THEMES` is in control.
    active: Option<usize>,
    list: String,
    /// Songs of the phone's queue; ours may continue beyond it.
    ids: Vec<String>,
    cpn: String,
}

pub struct Receiver {
    stop: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
    links: Vec<Arc<Link>>,
    ask: Arc<dyn Fn(Ask) + Send + Sync>,
    web: Option<SocketAddr>,
}

impl Receiver {
    pub fn start(ask: impl Fn(Ask) + Send + Sync + 'static) -> Result<Self, String> {
        let (stop, shared): (Arc<AtomicBool>, Arc<Mutex<Shared>>) = Default::default();
        let ask: Arc<dyn Fn(Ask) + Send + Sync> = Arc::new(ask);
        let ids = Ids::load();
        let mut links = vec![];
        for (n, theme) in THEMES.into_iter().enumerate() {
            let (tx, rx) = channel::<Out>();
            let link = Arc::new(Link { n, theme, device: ids.device[n].clone(), tx, line: Default::default(), screen: Default::default(), shared: shared.clone(), stop: stop.clone(), ask: ask.clone() });
            links.push(link.clone());
            let l = link.clone();
            std::thread::spawn(move || {
                // Ends when the last sender is gone.
                for m in rx {
                    if m.is_empty() {
                        return;
                    }
                    if let Err(e) = l.post(&m) {
                        eprintln!("phone connection: {e}");
                    }
                }
            });
            std::thread::spawn(move || link.run());
        }
        // Without this, linking by code still works.
        let web = dial(&links, &ids.uuid, &stop).map_err(|e| ask(Ask::Trouble(format!("phones have to link with a code, this network blocks discovery ({e})")))).ok();
        Ok(Receiver { stop, shared, links, ask, web })
    }

    /// Tell the phone if something changed that it cannot work out itself.
    pub fn update(&self, s: Snap) {
        let mut g = self.shared.lock().unwrap();
        let old = std::mem::replace(&mut g.snap, s.clone());
        let ran = g.when.replace(Instant::now()).map_or(0, |t| t.elapsed().as_millis() as u64);
        let expected = old.pos_ms + if old.playing && !old.loading { ran } else { 0 };
        let new_song = old.video != s.video;
        if new_song {
            g.cpn = nonce();
        }
        let Some(link) = g.active.map(|n| &self.links[n]) else { return };
        let mut out: Out = vec![];
        if new_song || (old.playing, old.loading, old.dur_ms) != (s.playing, s.loading, s.dur_ms) || s.pos_ms.abs_diff(expected) > 1500 {
            out.push(("onStateChange", g.state()));
        }
        if new_song || (old.loading && !s.loading) {
            out.push(("nowPlaying", g.now_playing()));
        }
        if new_song || (old.prev, old.next) != (s.prev, s.next) {
            out.push(("onHasPreviousNextChanged", g.around()));
        }
        if old.volume != s.volume {
            out.push(("onVolumeChanged", g.volume()));
        }
        if !out.is_empty() {
            let _ = link.tx.send(out);
        }
    }

    pub fn code(&self) {
        let (l, ask) = (self.links[0].clone(), self.ask.clone());
        std::thread::spawn(move || {
            let r = l.pairing_code();
            ask(Ask::Code(r));
        });
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        for l in &self.links {
            let _ = l.tx.send(vec![("loungeScreenDisconnected", vec![])]);
            let _ = l.tx.send(vec![]);
        }
        if let Some(a) = self.web {
            let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, a.port())), Duration::from_millis(200));
        }
    }
}

fn kv(k: &str, v: impl ToString) -> (String, String) {
    (k.into(), v.to_string())
}

impl Shared {
    fn state(&self) -> Fields {
        let s = &self.snap;
        let code = match (s.video.is_empty(), s.playing, s.loading) {
            (true, ..) => -1,
            (_, true, true) => 3,
            (_, true, false) => 1,
            _ => 2,
        };
        let run = self.when.filter(|_| code == 1).map_or(0, |t| t.elapsed().as_millis() as u64);
        let dur = s.dur_ms as f64 / 1000.0;
        vec![
            kv("state", code),
            kv("currentTime", (s.pos_ms + run) as f64 / 1000.0),
            kv("duration", dur),
            kv("loadedTime", dur),
            kv("seekableStartTime", 0),
            kv("seekableEndTime", dur),
            kv("cpn", &self.cpn),
        ]
    }

    fn now_playing(&self) -> Fields {
        if self.snap.video.is_empty() {
            return vec![];
        }
        let mut f = self.state();
        f.push(kv("videoId", &self.snap.video));
        // A song may occur twice, so prefer the position we are at.
        let here = |i: &usize| self.ids.get(*i) == Some(&self.snap.video);
        if let Some(i) = Some(self.snap.index).filter(here).or_else(|| self.ids.iter().position(|v| *v == self.snap.video)) {
            f.extend([kv("listId", &self.list), kv("currentIndex", i)]);
        }
        f
    }

    fn around(&self) -> Fields {
        vec![kv("hasPrevious", self.snap.prev), kv("hasNext", self.snap.next)]
    }

    fn volume(&self) -> Fields {
        vec![kv("volume", self.snap.volume), kv("muted", false)]
    }
}

/// Identities phones remember us by.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Ids {
    uuid: String,
    device: [String; 2],
    screen: [Screen; 2],
}

/// What YouTube knows us as. The secret proves that a request comes from the screen itself.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Screen {
    #[serde(rename = "screenId")]
    id: String,
    #[serde(rename = "screenIdSecret")]
    secret: String,
    /// Unix time.
    created: u64,
}

impl Screen {
    /// YouTube Music stops honoring secrets after about two weeks, without any error.
    const MAX_AGE: u64 = 7 * 86400;

    fn fresh(&self) -> bool {
        !self.id.is_empty() && !self.secret.is_empty() && unix().saturating_sub(self.created) < Self::MAX_AGE
    }

    /// Fields that authorize pairing requests.
    fn proof(&self) -> [(&str, &str); 3] {
        [("screen_id", &self.id), ("screenIdSecret", &self.secret), ("enforce_screen_id_secret_validation", "true")]
    }
}

fn unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Ids {
    fn load() -> Self {
        let mut s: Ids = std::fs::read(Self::path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        if s.uuid.is_empty() {
            (s.uuid, s.device) = (uuid(), [uuid(), uuid()]);
            s.save();
        }
        s
    }
    fn path() -> std::path::PathBuf {
        state_dir().join("receiver.json")
    }
    fn save(&self) {
        let _ = private_dir(&state_dir()).and_then(|_| private_write(&Self::path(), &serde_json::to_vec(self)?));
    }
}

fn uuid() -> String {
    let h = sha1_smol::Sha1::from(nonce() + &nonce()).digest().to_string();
    format!("{}-{}-4{}-8{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

// ---------------------------------------------------------------- YouTube's side

/// The open channel to YouTube.
#[derive(Default)]
struct Channel {
    token: String,
    sid: String,
    gsession: String,
    /// Number of the last message received.
    aid: u64,
    rid: u32,
    sent: usize,
}

struct Link {
    n: usize,
    theme: &'static str,
    device: String,
    tx: Sender<Out>,
    line: Mutex<Channel>,
    screen: Mutex<Screen>,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    ask: Arc<dyn Fn(Ask) + Send + Sync>,
}

fn agent(body: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(body)))
        .http_status_as_error(false)
        .max_idle_connections(1)
        .build()
        .into()
}

fn read(r: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<String, String> {
    let mut r = r.map_err(|e| format!("network: {e}"))?;
    let s = r.status().as_u16();
    let b = r.body_mut().read_to_string().map_err(|e| format!("network: {e}"))?;
    if s == 200 { Ok(b) } else { Err(format!("YouTube refused (HTTP {s})")) }
}

impl Link {
    fn run(self: Arc<Self>) {
        let mut wait = 2;
        while !self.stop.load(Relaxed) {
            let began = Instant::now();
            let r = self.connect().and_then(|_| {
                loop {
                    self.listen()?;
                    if self.stop.load(Relaxed) {
                        return Ok(());
                    }
                    // Renew between uses, not while a phone is connected.
                    if !self.screen.lock().unwrap().fresh() && self.shared.lock().unwrap().active != Some(self.n) {
                        return Ok(());
                    }
                }
            });
            if let Err(e) = r {
                eprintln!("phone connection ({}): {e}", self.theme);
            }
            wait = if began.elapsed() > Duration::from_secs(60) { 2 } else { (wait * 2).min(120) };
            for _ in 0..wait {
                if self.stop.load(Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn connect(&self) -> Result<(), String> {
        let a = agent(30);
        // One link at a time, since both update the same file.
        static SAVING: Mutex<()> = Mutex::new(());
        let token = {
            let _g = SAVING.lock().unwrap();
            let mut ids = Ids::load();
            let get = |id: &str| -> Result<String, String> {
                let b = read(a.post(&format!("{API}/pairing/get_lounge_token_batch")).send_form([("screen_ids", id)]))?;
                let v: Value = serde_json::from_str(&b).map_err(|e| e.to_string())?;
                v["screens"][0]["loungeToken"].as_str().map(String::from).ok_or_else(|| "no token from YouTube".into())
            };
            let known = &ids.screen[self.n];
            match Some(known).filter(|k| k.fresh()).map(|k| get(&k.id)) {
                Some(Ok(t)) => t,
                Some(Err(e)) if e.starts_with("network") => return Err(e),
                _ => {
                    let b = read(a.get(&format!("{API}/pairing/generate_screen_id?enable_screen_id_secret_generation=true")).call())?;
                    let new: Screen = serde_json::from_str(&b).map_err(|_| "unexpected screen id from YouTube")?;
                    let t = get(&new.id)?;
                    ids.screen[self.n] = Screen { created: unix(), ..new };
                    ids.save();
                    t
                }
            }
        };
        *self.screen.lock().unwrap() = Ids::load().screen[self.n].clone();
        let mut c = Channel { token, rid: 41_000 + std::process::id() % 8000, ..Default::default() };
        let q = [self.query(&c), format!("&RID={}&CVER=1&deviceInfo={}", c.rid, enc(&device_info()))].concat();
        c.rid += 1;
        let b = read(a.post(&format!("{API}/bc/bind?{q}")).send_form([("count", "0")]))?;
        let mut late = vec![];
        let mut p = Chunks::default();
        for l in b.lines() {
            for (aid, name, v) in p.push(l) {
                c.aid = c.aid.max(aid);
                match name.as_str() {
                    "c" => c.sid = v[0].as_str().unwrap_or_default().into(),
                    "S" => c.gsession = v[0].as_str().unwrap_or_default().into(),
                    _ => late.push((name, v)),
                }
            }
        }
        if c.sid.is_empty() || c.gsession.is_empty() {
            return Err("unexpected answer from YouTube".into());
        }
        *self.line.lock().unwrap() = c;
        for (n, v) in late {
            self.message(&n, &v[0]);
        }
        Ok(())
    }

    fn query(&self, c: &Channel) -> String {
        format!(
            "device=LOUNGE_SCREEN&id={}&obfuscatedGaiaId=&name={}&app=musex&theme={}&capabilities=dsp%2Cmic%2Cdpa%2Cntb&cst=m&mdxVersion=2&loungeIdToken={}&VER=8&v=2&t=1&zx={}&screenIdSecret={}&enforce_screen_id_secret_validation=true",
            self.device,
            enc(&title()),
            self.theme,
            enc(&c.token),
            &nonce()[..12],
            enc(&self.screen.lock().unwrap().secret)
        )
    }

    fn session(&self, c: &Channel) -> String {
        format!("{}&SID={}&gsessionid={}&AID={}", self.query(c), enc(&c.sid), enc(&c.gsession), c.aid)
    }

    /// One long request over which YouTube delivers messages; it ends every few minutes.
    fn listen(&self) -> Result<(), String> {
        let url = format!("{API}/bc/bind?{}&RID=rpc&CI=0&TYPE=xmlhttp", self.session(&self.line.lock().unwrap()));
        let mut r = agent(300).get(&url).call().map_err(|e| format!("network: {e}"))?;
        if r.status() != 200 {
            return Err(format!("session ended (HTTP {})", r.status().as_u16()));
        }
        let mut p = Chunks::default();
        let began = Instant::now();
        for l in BufReader::new(r.body_mut().as_reader()).lines() {
            // Reaching the time limit is normal; just ask again.
            let Ok(l) = l else { break };
            for (aid, name, v) in p.push(&l) {
                if self.stop.load(Relaxed) {
                    return Ok(());
                }
                let mut c = self.line.lock().unwrap();
                if aid <= c.aid && aid != 0 {
                    continue;
                }
                c.aid = aid;
                drop(c);
                self.message(&name, &v[0]);
            }
        }
        if began.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_secs(1));
        }
        Ok(())
    }

    fn post(&self, m: &Out) -> Result<(), String> {
        let (q, ofs) = {
            let mut c = self.line.lock().unwrap();
            if c.sid.is_empty() {
                return Ok(());
            }
            let q = format!("{}&RID={}", self.session(&c), c.rid);
            let ofs = c.sent;
            c.rid += 1;
            c.sent += m.len();
            (q, ofs)
        };
        let mut form = vec![kv("count", m.len()), kv("ofs", ofs)];
        for (i, (name, fields)) in m.iter().enumerate() {
            form.push(kv(&format!("req{i}__sc"), name));
            form.extend(fields.iter().map(|(k, v)| (format!("req{i}_{k}"), v.clone())));
        }
        read(agent(20).post(&format!("{API}/bc/bind?{q}")).send_form(form)).map(|_| ())
    }

    fn message(&self, name: &str, v: &Value) {
        if self.stop.load(Relaxed) {
            return;
        }
        // Numbers arrive as text.
        let s = |k: &str| v[k].as_str().map(String::from).unwrap_or_else(|| if v[k].is_null() { String::new() } else { v[k].to_string() });
        let ms = |k: &str| (s(k).parse::<f64>().unwrap_or(0.0).max(0.0) * 1000.0) as u64;
        let mut g = self.shared.lock().unwrap();
        let mine = g.active == Some(self.n);
        let mut asks = vec![];
        let mut out: Out = vec![];
        match name {
            "loungeStatus" => {
                let devices: Vec<Value> = serde_json::from_str(&s("devices")).unwrap_or_default();
                let phone = devices.iter().find(|d| d["type"] == "REMOTE_CONTROL");
                match phone {
                    Some(p) => {
                        g.active = Some(self.n);
                        asks.push(Ask::Phone(p["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("phone").into()));
                        out.extend([("onHasPreviousNextChanged", g.around()), ("nowPlaying", g.now_playing()), ("onStateChange", g.state()), ("onVolumeChanged", g.volume())]);
                    }
                    None if mine => {
                        g.active = None;
                        asks.push(Ask::Phone(String::new()));
                    }
                    None => {}
                }
            }
            "setPlaylist" | "updatePlaylist" => {
                g.active = Some(self.n);
                g.list = s("listId");
                g.ids = s("videoIds").split(',').filter(|i| !i.is_empty()).map(String::from).collect();
                let video = s("videoId");
                if g.ids.is_empty() && !video.is_empty() {
                    g.ids = vec![video.clone()];
                }
                let ids = g.ids.clone();
                asks.push(if ids.is_empty() {
                    Ask::Stop
                } else if name == "updatePlaylist" {
                    Ask::Queue(ids)
                } else {
                    let at = |i: &usize| video.is_empty() || ids.get(*i) == Some(&video);
                    let index = s("currentIndex").parse().ok().filter(at).or_else(|| ids.iter().position(|i| *i == video)).unwrap_or(0);
                    Ask::Play { ids, index, at_ms: ms("currentTime") }
                });
            }
            "getNowPlaying" => out.push(("nowPlaying", if mine { g.now_playing() } else { vec![] })),
            "getVolume" => out.push(("onVolumeChanged", g.volume())),
            "getPlaylist" | "onUserActivity" => {}
            _ if !mine => {}
            "play" => asks.push(Ask::Pause(false)),
            "pause" => asks.push(Ask::Pause(true)),
            "next" => asks.push(Ask::Next),
            "previous" => asks.push(Ask::Prev),
            "stopVideo" => asks.push(Ask::Stop),
            "seekTo" => asks.push(Ask::Seek(ms("newTime"))),
            "setVolume" => {
                if let Ok(n) = s("volume").parse::<f64>() {
                    asks.push(Ask::Volume(if s("muted") == "true" { 0 } else { n.clamp(0.0, 100.0) as u8 }));
                }
            }
            _ => {}
        }
        drop(g);
        if !out.is_empty() {
            let _ = self.tx.send(out);
        }
        asks.into_iter().for_each(|a| (self.ask)(a));
    }

    fn pairing_code(&self) -> Result<String, String> {
        // Just switched on: the connection may still be on its way.
        for _ in 0..60 {
            if !self.line.lock().unwrap().sid.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let (token, screen) = (self.line.lock().unwrap().token.clone(), self.screen.lock().unwrap().clone());
        if token.is_empty() {
            return Err("no connection to YouTube yet, try again in a moment".into());
        }
        let name = title();
        let form = [("access_type", "permanent"), ("app", "musex"), ("lounge_token", &token), ("screenId", &screen.id), ("screen_name", name.as_str()), ("device_id", &self.device)].into_iter().chain(screen.proof());
        let c = read(agent(20).post(&format!("{API}/pairing/get_pairing_code?ctx=pair")).send_form(form))?;
        let c: Vec<char> = c.chars().filter(char::is_ascii_digit).collect();
        if c.len() < 9 {
            return Err("YouTube sent no code".into());
        }
        Ok(c.chunks(3).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" "))
    }

    /// Accept the code of a phone that found us on the network.
    fn register(&self, code: &str) -> Result<(), String> {
        let screen = self.screen.lock().unwrap().clone();
        if screen.id.is_empty() {
            return Err("not connected to YouTube yet".into());
        }
        let name = title();
        let form = [("access_type", "permanent"), ("app", "musex"), ("pairing_code", code), ("screen_name", name.as_str()), ("device_id", &self.device)].into_iter().chain(screen.proof());
        read(agent(20).post(&format!("{API}/pairing/register_pairing_code")).send_form(form)).map(|_| ())
    }
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn device_info() -> String {
    json!({
        "brand": NAME, "model": NAME, "year": 0, "os": "Linux", "osVersion": "", "chipset": "", "clientName": "TVHTML5",
        "dialAdditionalDataSupportLevel": "unsupported", "mdxDialServerType": "MDX_DIAL_SERVER_TYPE_UNKNOWN",
    })
    .to_string()
}

/// Splits the stream into messages: number, name, arguments. Each block is a line with its
/// length followed by JSON that may span lines.
#[derive(Default)]
struct Chunks(String);

impl Chunks {
    fn push(&mut self, line: &str) -> Vec<(u64, String, Vec<Value>)> {
        if self.0.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) {
            return vec![];
        }
        self.0 += line;
        self.0.push('\n');
        let Ok(v) = serde_json::from_str::<Vec<(u64, Vec<Value>)>>(&self.0) else {
            if self.0.len() > 4 << 20 {
                self.0.clear();
            }
            return vec![];
        };
        self.0.clear();
        v.into_iter()
            .filter(|m| !m.1.is_empty())
            .map(|(n, mut a)| {
                let name = a.remove(0).as_str().unwrap_or_default().to_string();
                if a.is_empty() {
                    a.push(Value::Null);
                }
                (n, name, a)
            })
            .collect()
    }
}

// ---------------------------------------------------------------- discovery on the local network

const DIAL: &str = "urn:dial-multiscreen-org:service:dial:1";

fn dial(links: &[Arc<Link>], uuid: &str, stop: &Arc<AtomicBool>) -> std::io::Result<SocketAddr> {
    let udp = shared_udp(1900)?;
    let group = Ipv4Addr::new(239, 255, 255, 250);
    udp.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)?;
    udp.set_read_timeout(Some(Duration::from_secs(5)))?;
    let web = TcpListener::bind("0.0.0.0:0")?;
    let addr = web.local_addr()?;

    let (s, id) = (stop.clone(), uuid.to_string());
    std::thread::spawn(move || {
        let mut buf = [0; 2048];
        let mut joined = Instant::now();
        while !s.load(Relaxed) {
            // The membership is lost when the network changes.
            if joined.elapsed() > Duration::from_secs(60) {
                joined = Instant::now();
                let _ = udp.leave_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED);
                let _ = udp.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED);
            }
            let Ok((n, from)) = udp.recv_from(&mut buf) else { continue };
            let m = String::from_utf8_lossy(&buf[..n]);
            if !m.starts_with("M-SEARCH") || !(m.contains(DIAL) || m.contains("ssdp:all")) {
                continue;
            }
            // Our address as seen from there.
            let me = UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect(from).and_then(|_| u.local_addr()));
            let Ok(me) = me else { continue };
            let r = format!(
                "HTTP/1.1 200 OK\r\nLOCATION: http://{}:{}/dd.xml\r\nCACHE-CONTROL: max-age=1800\r\nEXT:\r\nBOOTID.UPNP.ORG: 1\r\nSERVER: Linux UPnP/1.1 MuseX/{}\r\nUSN: uuid:{id}::{DIAL}\r\nST: {DIAL}\r\n\r\n",
                me.ip(),
                addr.port(),
                env!("CARGO_PKG_VERSION")
            );
            let _ = udp.send_to(r.as_bytes(), from);
        }
    });

    let (s, id, links) = (stop.clone(), uuid.to_string(), links.to_vec());
    std::thread::spawn(move || {
        for c in web.incoming().flatten() {
            if s.load(Relaxed) {
                return;
            }
            let (id, links) = (id.clone(), links.clone());
            std::thread::spawn(move || answer(c, &id, &links));
        }
    });
    Ok(addr)
}

/// Port 1900 is often shared with other programs.
fn shared_udp(port: u16) -> std::io::Result<UdpSocket> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let s = UdpSocket::from_raw_fd(fd);
        let on: libc::c_int = 1;
        for o in [libc::SO_REUSEADDR, libc::SO_REUSEPORT] {
            libc::setsockopt(fd, libc::SOL_SOCKET, o, (&raw const on).cast(), size_of_val(&on) as u32);
        }
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as u16;
        a.sin_port = port.to_be();
        if libc::bind(fd, (&raw const a).cast(), size_of_val(&a) as u32) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(s)
    }
}

fn answer(mut c: TcpStream, uuid: &str, links: &[Arc<Link>]) {
    let Some((method, path, head, body)) = read_request(&c) else { return };
    let host = c.local_addr().map(|a| a.to_string()).unwrap_or_default();
    // Web pages must not be able to start playback; the phone apps send no origin.
    let foreign = head.get("origin").is_some_and(|o| o.starts_with("http") && !o.trim_end_matches('/').ends_with(".youtube.com"));
    let (status, extra, text) = match (method.as_str(), path.split('?').next().unwrap_or_default()) {
        _ if foreign => ("403 Forbidden", String::new(), String::new()),
        ("GET", "/dd.xml") => (
            "200 OK",
            format!("Application-URL: http://{host}/apps\r\nAccess-Control-Expose-Headers: Application-URL\r\n"),
            format!(
                "<?xml version=\"1.0\"?><root xmlns=\"urn:schemas-upnp-org:device-1-0\"><specVersion><major>1</major><minor>0</minor></specVersion><device><deviceType>urn:schemas-upnp-org:device:tvdevice:1</deviceType><friendlyName>{}</friendlyName><manufacturer>{NAME}</manufacturer><modelName>{NAME}</modelName><UDN>uuid:{uuid}</UDN></device></root>",
                title()
            ),
        ),
        ("GET", "/apps/YouTube") => (
            "200 OK",
            String::new(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><service xmlns=\"urn:dial-multiscreen-org:schemas:dial\" dialVer=\"1.7\"><name>YouTube</name><options allowStop=\"false\"/><state>running</state><link rel=\"run\" href=\"run\"/></service>".into(),
        ),
        ("POST", "/apps/YouTube") => {
            let form: HashMap<&str, &str> = body.split('&').filter_map(|p| p.split_once('=')).collect();
            let link = links.iter().find(|l| Some(&l.theme) == form.get("theme")).unwrap_or(&links[0]);
            match form.get("pairingCode").map(|p| link.register(p)) {
                Some(Ok(())) => ("201 Created", format!("LOCATION: http://{host}/apps/YouTube/run\r\n"), String::new()),
                Some(Err(e)) => {
                    eprintln!("phone connection: {e}");
                    ("503 Service Unavailable", String::new(), String::new())
                }
                None => ("400 Bad Request", String::new(), String::new()),
            }
        }
        _ => ("404 Not Found", String::new(), String::new()),
    };
    let r = format!("HTTP/1.1 {status}\r\n{extra}Content-Type: text/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    let _ = c.write_all(r.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(["mypc", "mypc.lan", "", "localhost", "a<b>&"].map(title_for), ["MuseX - mypc", "MuseX - mypc", "MuseX", "MuseX", "MuseX - ab"]);
    }

    #[test]
    fn message_blocks() {
        let mut c = Chunks::default();
        assert!(c.push("52").is_empty() && c.push("[[0,[\"c\",\"sid\",\"\",8]]").is_empty());
        let m = c.push(",[1,[\"S\",\"gs\"]],[2,[\"noop\"]]]");
        assert_eq!(m.iter().map(|m| (m.0, m.1.as_str())).collect::<Vec<_>>(), [(0, "c"), (1, "S"), (2, "noop")]);
        assert_eq!(m[0].2[0], "sid");
        assert_eq!(c.push("[[3,[\"setVolume\",{\"volume\":\"7\"}]]]")[0].2[0]["volume"], "7");
    }

    #[test]
    fn phone_commands() {
        let got: Arc<Mutex<Vec<Ask>>> = Default::default();
        let g = got.clone();
        let (tx, rx) = channel();
        let l = Link { n: 1, theme: "m", device: String::new(), tx, line: Default::default(), screen: Default::default(), shared: Default::default(), stop: Default::default(), ask: Arc::new(move |a| g.lock().unwrap().push(a)) };
        l.message("pause", &Value::Null); // nobody is connected yet
        l.message("loungeStatus", &json!({"devices": "[{\"type\":\"LOUNGE_SCREEN\"},{\"type\":\"REMOTE_CONTROL\",\"name\":\"Pixel\"}]"}));
        l.message("setPlaylist", &json!({"listId": "L", "videoIds": "a,b,a", "videoId": "a", "currentIndex": "2", "currentTime": "12.5"}));
        l.message("setPlaylist", &json!({"videoId": "z"}));
        l.message("seekTo", &json!({"newTime": "61"}));
        l.message("setVolume", &json!({"volume": "40", "muted": "false"}));
        l.message("updatePlaylist", &json!({}));
        let ids = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(
            *got.lock().unwrap(),
            [
                Ask::Phone("Pixel".into()),
                Ask::Play { ids: ids("a b a"), index: 2, at_ms: 12_500 },
                Ask::Play { ids: ids("z"), index: 0, at_ms: 0 },
                Ask::Seek(61_000),
                Ask::Volume(40),
                Ask::Stop
            ]
        );
        assert_eq!(rx.try_recv().unwrap().len(), 4);
    }
}
