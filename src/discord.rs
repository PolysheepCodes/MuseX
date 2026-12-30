//! Shows the current song on the user's Discord profile, through the socket of the Discord app
//! on this computer. A thread of its own does this, so that Discord cannot hold up the music.
use crate::model::{Item, config_dir, private_dir, private_write};
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// Discord allows 5 updates in 20 seconds.
const GAP: Duration = Duration::from_secs(4);
const RETRY: Duration = Duration::from_secs(15);
/// Names the application "MuseX" to Discord. Public, not a secret.
const APP_ID: &str = "";

pub const CONNECTED: &str = "connected";

fn id_file() -> PathBuf {
    config_dir().join("discord_id")
}

/// The user's own application id, or the built-in one. May be empty.
pub fn app_id() -> String {
    let own = std::fs::read_to_string(id_file()).unwrap_or_default().trim().to_string();
    if own.is_empty() { APP_ID.into() } else { own }
}

pub fn set_app_id(id: &str) -> Result<(), String> {
    if !(17..=20).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("an application id is a number with 17 to 20 digits".into());
    }
    private_dir(&config_dir()).and_then(|_| private_write(&id_file(), id.as_bytes())).map_err(|e| e.to_string())
}

#[derive(Clone, Debug)]
pub struct Playing {
    pub song: Item,
    /// Unix time in milliseconds at which the song would have started without pauses.
    pub start: u64,
}

impl Playing {
    pub fn new(song: Item, pos_ms: u64) -> Self {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        Playing { song, start: now.saturating_sub(pos_ms) }
    }

    /// The start is recalculated all the time and never quite the same.
    fn same(&self, o: &Self) -> bool {
        self.song == o.song && self.start.abs_diff(o.start) < 2000
    }

    fn activity(&self) -> Value {
        let s = &self.song;
        let link = format!("https://music.youtube.com/watch?v={}", s.id);
        let mut a = json!({
            "type": 2, // "Listening to"
            "status_display_type": 2, // the member list shows the song instead of "MuseX"
            "details": text(&s.title),
            "timestamps": { "start": self.start },
            "assets": { "large_image": format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", s.id) },
            "buttons": [{ "label": "Listen on YouTube Music", "url": link }],
        });
        if s.dur > 0 {
            a["timestamps"]["end"] = json!(self.start + s.dur as u64 * 1000);
        }
        if !s.sub.is_empty() {
            a["state"] = json!(text(&s.sub));
        }
        if !s.album.is_empty() {
            a["assets"]["large_text"] = json!(text(&s.album));
        }
        a
    }
}

/// Discord refuses texts shorter than 2 or longer than 128.
fn text(s: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    for c in s.trim().chars() {
        n += c.len_utf16();
        if n > 127 {
            out.push('…');
            break;
        }
        out.push(c);
    }
    while out.chars().count() < 2 {
        out.push('\u{200b}');
    }
    out
}

/// Dropping it removes the song from the profile.
pub struct Discord {
    tx: Sender<Option<Playing>>,
    last: Option<Playing>,
}

impl Discord {
    /// `tell` gets `CONNECTED` or what is wrong.
    pub fn new(tell: impl Fn(String) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || match app_id() {
            id if id.is_empty() => tell("it needs an application id; see `musex discord`".into()),
            id => run(&id, &places(), rx, tell),
        });
        Discord { tx, last: None }
    }

    /// Show this song, or nothing.
    pub fn show(&mut self, p: Option<Playing>) {
        if !same(&p, &self.last) {
            self.last = p.clone();
            let _ = self.tx.send(p);
        }
    }
}

fn same(a: &Option<Playing>, b: &Option<Playing>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// Where Discord and its alternatives put their socket, also from Flatpak and Snap.
fn places() -> Vec<PathBuf> {
    let base = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"].iter().filter_map(std::env::var_os).map(PathBuf::from).chain([PathBuf::from("/tmp")]);
    let inside = ["", "app/com.discordapp.Discord", "app/dev.vencord.Vesktop", "snap.discord"];
    base.flat_map(|b| inside.map(|i| b.join(i))).flat_map(|d| (0..10).map(move |n| d.join(format!("discord-ipc-{n}")))).collect()
}

fn run(id: &str, places: &[PathBuf], rx: Receiver<Option<Playing>>, tell: impl Fn(String)) {
    let mut want: Option<Playing> = None;
    let mut shown: Option<Playing> = None;
    let mut conn: Option<Conn> = None;
    let mut sent: Option<Instant> = None;
    // The first attempt is made at once, so that the user learns whether it works.
    let mut next_try = Some(Instant::now());
    let mut told = String::new();
    let mut say = |s: String| {
        if s != told {
            told.clone_from(&s);
            tell(s);
        }
    };
    loop {
        if conn.is_none() && next_try.is_some_and(|t| t <= Instant::now()) {
            match Conn::open(id, places) {
                Ok(c) => {
                    (conn, shown) = (Some(c), None);
                    say(CONNECTED.into());
                }
                Err((why, fatal)) => {
                    say(why);
                    if fatal {
                        return;
                    }
                }
            }
            next_try = Some(Instant::now() + RETRY);
        }
        let due = sent.map_or(Duration::ZERO, |t| GAP.saturating_sub(t.elapsed()));
        if let Some(c) = &mut conn {
            let r = if same(&want, &shown) {
                // Notices a Discord that was closed, to show the song again once it is back.
                c.listen(Duration::from_millis(1))
            } else if due.is_zero() {
                sent = Some(Instant::now());
                shown = want.clone();
                c.show(want.as_ref())
            } else {
                Ok(())
            };
            if let Err(e) = r {
                (conn, shown) = (None, None);
                // It may just be restarting, for an update for example.
                next_try = Some(Instant::now() + Duration::from_secs(2));
                say(e);
            }
        }
        // Without a song there is nothing to do until the next one.
        let wait = if conn.is_some() && !same(&want, &shown) {
            due
        } else if want.is_none() {
            Duration::MAX
        } else if conn.is_some() {
            RETRY
        } else {
            next_try.map_or(RETRY, |t| t.saturating_duration_since(Instant::now()))
        };
        let got = if wait == Duration::MAX { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(wait) };
        match got {
            // Only the latest one matters.
            Ok(p) => want = rx.try_iter().last().unwrap_or(p),
            Err(RecvTimeoutError::Timeout) => {}
            // Closing the socket clears the profile; asking first is faster in some clients.
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(c) = conn.as_mut().filter(|_| shown.is_some()) {
                    let _ = c.show(None);
                }
                return;
            }
        }
    }
}

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

struct Conn {
    s: UnixStream,
    buf: Vec<u8>,
    nonce: u64,
}

impl Conn {
    /// The error says whether trying again is pointless.
    fn open(id: &str, places: &[PathBuf]) -> Result<Self, (String, bool)> {
        let mut why = ("Discord is not running on this computer".to_string(), false);
        for p in places {
            let Some(s) = connect(p) else { continue };
            let mut c = Conn { s, buf: vec![], nonce: 0 };
            let hello = json!({ "v": 1, "client_id": id }).to_string();
            let _ = c.s.set_write_timeout(Some(Duration::from_secs(5)));
            let end = Instant::now() + Duration::from_secs(5);
            let mut r = c.send(HANDSHAKE, hello.as_bytes()).and_then(|_| c.next(end));
            loop {
                match r {
                    Ok(Some(v)) if v["evt"] == "READY" => return Ok(c),
                    Ok(Some(_)) => r = c.next(end),
                    Ok(None) => {
                        why = ("Discord does not answer".into(), false);
                        break;
                    }
                    Err(e) => {
                        why = (e.clone(), e.contains("lient ID"));
                        break;
                    }
                }
            }
        }
        Err(why)
    }

    fn send(&mut self, op: u32, data: &[u8]) -> Result<(), String> {
        let mut m = Vec::with_capacity(8 + data.len());
        m.extend(op.to_le_bytes());
        m.extend((data.len() as u32).to_le_bytes());
        m.extend(data);
        self.s.write_all(&m).map_err(|_| "Discord was closed".into())
    }

    /// The next message, or `None` if there is none in time.
    fn next(&mut self, end: Instant) -> Result<Option<Value>, String> {
        loop {
            while self.buf.len() >= 8 {
                let n = |i: usize| u32::from_le_bytes(self.buf[i..i + 4].try_into().unwrap_or_default());
                let (op, len) = (n(0), n(4) as usize);
                if len > 1 << 20 {
                    return Err("Discord sent something unexpected".into());
                }
                if self.buf.len() < 8 + len {
                    break;
                }
                let data: Vec<u8> = self.buf.drain(..8 + len).skip(8).collect();
                match op {
                    PING => self.send(PONG, &data)?,
                    FRAME => return Ok(Some(serde_json::from_slice(&data).unwrap_or_default())),
                    CLOSE => {
                        let v: Value = serde_json::from_slice(&data).unwrap_or_default();
                        return Err(format!("Discord refused: {}", v["message"].as_str().unwrap_or("no reason given")));
                    }
                    _ => {}
                }
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let _ = self.s.set_read_timeout(Some(left));
            let mut b = [0; 4096];
            match self.s.read(&mut b) {
                Ok(0) => return Err("Discord was closed".into()),
                Ok(n) => self.buf.extend(&b[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(_) => return Err("Discord was closed".into()),
            }
        }
    }

    fn listen(&mut self, time: Duration) -> Result<(), String> {
        let end = Instant::now() + time;
        while self.next(end)?.is_some() {}
        Ok(())
    }

    fn show(&mut self, p: Option<&Playing>) -> Result<(), String> {
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        let m = json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": std::process::id(), "activity": p.map(Playing::activity) },
            "nonce": nonce,
        });
        self.send(FRAME, m.to_string().as_bytes())?;
        let end = Instant::now() + Duration::from_secs(2);
        while let Some(v) = self.next(end)? {
            if v["nonce"] == nonce.as_str() {
                if v["evt"] == "ERROR" {
                    // Only this song is affected, so stay connected.
                    eprintln!("Discord: {}", v["data"]["message"]);
                }
                break;
            }
        }
        Ok(())
    }
}

/// Others may create files in /tmp; what we play is only for the user's own Discord.
fn connect(p: &Path) -> Option<UnixStream> {
    let own = std::fs::metadata(p).is_ok_and(|m| m.uid() == unsafe { libc::getuid() });
    UnixStream::connect(p).ok().filter(|_| own)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn song(id: &str) -> Item {
        Item { id: id.into(), title: "Song".into(), sub: "Artist".into(), album: "Album".into(), dur: 200, ..Default::default() }
    }

    #[test]
    fn texts_fit() {
        assert_eq!(text("ab"), "ab");
        assert_eq!(text("a").chars().count(), 2);
        assert!(text(&"あ".repeat(300)).chars().count() == 128 && text(&"🎵".repeat(300)).encode_utf16().count() <= 128);
    }

    #[test]
    fn activity() {
        let a = Playing { song: song("x"), start: 1000 }.activity();
        assert_eq!((a["type"].as_u64(), a["details"].as_str(), a["state"].as_str()), (Some(2), Some("Song"), Some("Artist")));
        assert_eq!((a["assets"]["large_text"].as_str(), a["timestamps"]["end"].as_u64()), (Some("Album"), Some(201_000)));
        let a = Playing { song: Item { id: "x".into(), title: "T".into(), ..Default::default() }, start: 1 }.activity();
        assert!(a.get("state").is_none() && a["timestamps"].get("end").is_none() && a["assets"].get("large_text").is_none());
    }

    /// Reads one message like Discord would.
    fn read(s: &mut UnixStream) -> Option<(u32, Value)> {
        let mut h = [0; 8];
        s.read_exact(&mut h).ok()?;
        let mut d = vec![0; u32::from_le_bytes(h[4..].try_into().unwrap()) as usize];
        s.read_exact(&mut d).ok()?;
        Some((u32::from_le_bytes(h[..4].try_into().unwrap()), serde_json::from_slice(&d).unwrap()))
    }

    fn write(s: &mut UnixStream, op: u32, v: Value) {
        let d = v.to_string();
        s.write_all(&[&op.to_le_bytes()[..], &(d.len() as u32).to_le_bytes(), d.as_bytes()].concat()).unwrap();
    }

    #[test]
    fn shows_only_the_latest_song_and_clears_it() {
        let p = std::env::temp_dir().join(format!("musex-discord-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let l = UnixListener::bind(&p).unwrap();
        let (tx, rx) = mpsc::channel();
        let (told, says) = mpsc::channel();
        let places = [p.with_extension("none"), p.clone()];
        let t = std::thread::spawn(move || run("123", &places, rx, move |s| told.send(s).unwrap()));
        let (mut s, _) = l.accept().unwrap();
        assert_eq!(read(&mut s).unwrap(), (HANDSHAKE, json!({ "v": 1, "client_id": "123" })));
        write(&mut s, FRAME, json!({ "cmd": "DISPATCH", "evt": "READY" }));
        assert_eq!(says.recv().unwrap(), CONNECTED);
        let next = |s: &mut UnixStream| {
            let (op, m) = read(s).unwrap();
            assert_eq!((op, m["cmd"].as_str()), (FRAME, Some("SET_ACTIVITY")));
            write(s, FRAME, json!({ "cmd": "SET_ACTIVITY", "nonce": m["nonce"] }));
            m["args"]["activity"].clone()
        };
        let at = Instant::now();
        tx.send(Some(Playing::new(song("a"), 0))).unwrap();
        assert!(next(&mut s)["buttons"][0]["url"].as_str().unwrap().ends_with("=a"));
        // Skipping quickly must not exceed the limit.
        for id in ["b", "c", "d"] {
            tx.send(Some(Playing::new(song(id), 0))).unwrap();
        }
        assert!(next(&mut s)["buttons"][0]["url"].as_str().unwrap().ends_with("=d"));
        assert!(at.elapsed() >= GAP - Duration::from_millis(100));
        drop(tx);
        assert!(next(&mut s).is_null());
        t.join().unwrap();
        assert!(read(&mut s).is_none());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn wrong_id_is_reported_once() {
        let p = std::env::temp_dir().join(format!("musex-discord-id-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let l = UnixListener::bind(&p).unwrap();
        let (_tx, rx) = mpsc::channel();
        let (told, says) = mpsc::channel();
        let places = [p.clone()];
        let t = std::thread::spawn(move || run("1", &places, rx, move |s| told.send(s).unwrap()));
        let (mut s, _) = l.accept().unwrap();
        read(&mut s).unwrap();
        write(&mut s, CLOSE, json!({ "code": 4000, "message": "Invalid Client ID" }));
        assert_eq!(says.recv().unwrap(), "Discord refused: Invalid Client ID");
        t.join().unwrap();
        std::fs::remove_file(&p).unwrap();
    }
}
