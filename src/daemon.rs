//! Background player. A single thread owns all state and reacts to events; blocking work
//! (network, yt-dlp, audio) happens on short-lived threads that report back.
use crate::audio::{Ended, Meter, Output, Session};
use crate::cast::{self, Cast};
use crate::client;
use crate::discord::{Discord, Playing};
use crate::model::*;
use crate::receive::{Ask, Receiver as Phones, Snap};
use crate::resolve::{Job, Stream};
use crate::store::{self, Index};
use crate::ytm::{Tracking, Ytm};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Line = Arc<[u8]>;
/// Paused with no window open for this long: save and exit. Any command restarts it in place.
const IDLE_EXIT: Duration = Duration::from_secs(30 * 60);
/// Listening this long (or to half of a shorter song) counts as a play. Skipped songs do not,
/// so that they cannot influence recommendations.
const PLAY_MS: u64 = 30_000;
const MAX_FAILURES: u32 = 3;
/// Songs downloaded at the same time. More would look like abuse to YouTube.
const DOWNLOADERS: usize = 2;

enum Ev {
    Conn(u64, SyncSender<Line>),
    Gone(u64),
    Cmd(u64, Cmd),
    Resolved(String, Result<Stream, String>),
    Started(u64),
    Ended(u64, Ended),
    LikeStatus(String, Like),
    Radio(String, Result<Vec<Item>, String>),
    /// A play was accepted; the tracking is used to add the listening time later.
    Reported(u64, Result<Tracking, String>),
    Toast(String),
    /// From the Cast connection with this number.
    Cast(u64, cast::Ev),
    /// From the phone receiver with this number.
    Phone(u64, Ask),
    /// Song details for a queue sent by the phone: request number, songs, what to do.
    Handoff(u64, Vec<Item>, Option<(usize, u64)>),
    /// `None` if it was cancelled.
    Downloaded(Item, Option<Result<(), String>>),
    /// Details of a song that was listed without its album; `None` if that failed.
    Album(String, Option<Item>),
    /// From the Discord connection with this number.
    Discord(u64, String),
    Signal,
}

/// Queue entry; `seq` remembers the unshuffled order.
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    seq: u32,
    item: Item,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    queue: Vec<Entry>,
    index: usize,
    pos_ms: u64,
    volume: Option<u8>,
    shuffle: bool,
    repeat: Repeat,
    autoplay: Option<bool>,
    history: Option<bool>,
    receive: bool,
    theme: String,
    cover_colors: bool,
    discord: bool,
}

struct Client {
    tx: SyncSender<Line>,
    queue: bool,
}

type VizSubs = Arc<Mutex<Vec<(u64, SyncSender<Line>)>>>;

struct Player {
    tx: Sender<Ev>,
    yt: Ytm,
    out: Arc<Output>,
    clients: HashMap<u64, Client>,
    viz: VizSubs,
    queue: Vec<Entry>,
    index: usize,
    volume: u8,
    shuffle: bool,
    repeat: Repeat,
    autoplay: bool,
    history: bool,
    /// Numbers each start of a song, to match reports to it.
    play_no: u64,
    reported: bool,
    tracking: Option<Tracking>,
    history_failed: bool,
    paused: bool,
    like: Like,
    session: Option<Session>,
    /// Sessions are numbered so events from replaced ones can be ignored.
    gen_id: u64,
    audible: bool,
    /// Position to start from when no session exists.
    resume_ms: u64,
    streams: HashMap<String, Stream>,
    job: Option<(String, Job)>,
    /// Current track is waiting for `job`.
    waiting: bool,
    failures: u32,
    retries: u32,
    radio_for: String,
    rng: u64,
    sent: Option<State>,
    /// Numbered like sessions.
    cast: Option<Cast>,
    cast_no: u64,
    cast_volume: u8,
    /// The device has (or is getting) the current song, as `session` does locally.
    on_cast: bool,
    phones: Option<Phones>,
    phones_no: u64,
    handoff: u64,
    code: String,
    phone: String,
    index_file: Index,
    pending: VecDeque<Item>,
    active: HashMap<String, (Job, Arc<AtomicBool>)>,
    downloads: u64,
    /// Finished and failed since the last time nothing was left to do.
    tally: (usize, usize),
    /// Songs whose local copy turned out to be unusable.
    damaged: HashSet<String>,
    /// Kept here so that all windows look the same.
    theme: String,
    cover_colors: bool,
    discord: Option<Discord>,
    discord_no: u64,
    discord_status: String,
    /// Song whose album was looked up last, and whether the answer is still to come.
    album_for: (String, bool),
}

pub fn run() -> Result<(), String> {
    let dir = runtime_dir();
    private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock = std::fs::File::create(dir.join("lock")).map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("the player daemon is already running".into());
    }
    // Holding the lock proves any existing socket is stale.
    let _ = std::fs::remove_file(client::socket());
    let listener = UnixListener::bind(client::socket()).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    on_terminate(tx.clone());
    accept(listener, tx.clone());

    let s: Saved = std::fs::read(state_dir().join("state.json")).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
    let volume = s.volume.unwrap_or(70).min(100);
    let mut p = Player {
        tx,
        yt: Ytm::new(),
        out: Output::new(volume),
        clients: HashMap::new(),
        viz: Default::default(),
        index: s.index.min(s.queue.len().saturating_sub(1)),
        queue: s.queue,
        volume,
        shuffle: s.shuffle,
        repeat: s.repeat,
        autoplay: s.autoplay.unwrap_or(true),
        history: s.history.unwrap_or(true),
        play_no: 0,
        reported: false,
        tracking: None,
        history_failed: false,
        paused: true,
        like: Like::None,
        session: None,
        gen_id: 0,
        audible: false,
        resume_ms: s.pos_ms,
        streams: HashMap::new(),
        job: None,
        waiting: false,
        failures: 0,
        retries: 0,
        radio_for: String::new(),
        rng: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1,
        sent: None,
        cast: None,
        cast_no: 0,
        cast_volume: 0,
        on_cast: false,
        phones: None,
        phones_no: 0,
        handoff: 0,
        code: String::new(),
        phone: String::new(),
        index_file: Index::load(),
        pending: VecDeque::new(),
        active: HashMap::new(),
        downloads: 0,
        tally: (0, 0),
        damaged: HashSet::new(),
        theme: s.theme,
        cover_colors: s.cover_colors,
        discord: None,
        discord_no: 0,
        discord_status: String::new(),
        album_for: Default::default(),
    };
    p.out.set_paused(true);
    store::clean_up();
    p.pending = p.index_file.missing().into();
    p.download_more();
    if s.receive {
        p.receive(true);
    }
    if s.discord {
        p.discord(true);
    }
    p.fetch_like();
    p.serve(rx);
    p.save();
    // Dropping these stops the decoder, the device and unfinished downloads before we go.
    p.session = None;
    p.cast = None;
    p.phones = None;
    for (job, stop) in p.active.values() {
        stop.store(true, Relaxed);
        job.cancel();
    }
    if let Some((_, job)) = &p.job {
        job.cancel();
    }
    crate::resolve::remove_jars();
    let _ = std::fs::remove_file(client::socket());
    Ok(())
}

/// Turn SIGTERM/SIGINT/SIGHUP into an event so state is saved on logout.
fn on_terminate(tx: Sender<Ev>) {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        // Blocked before any other thread exists, so all of them inherit the mask.
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            let mut sig = 0;
            libc::sigwait(&set, &mut sig);
            let _ = tx.send(Ev::Signal);
        });
    }
}

fn accept(l: UnixListener, tx: Sender<Ev>) {
    std::thread::spawn(move || {
        for (id, conn) in l.incoming().enumerate() {
            let Ok(conn) = conn else { continue };
            let id = id as u64;
            let (ltx, lrx) = mpsc::sync_channel::<Line>(256);
            let Ok(w) = conn.try_clone() else { continue };
            std::thread::spawn(move || write_loop(w, lrx));
            if tx.send(Ev::Conn(id, ltx)).is_err() {
                return;
            }
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(conn).lines() {
                    let Ok(line) = line else { break };
                    match serde_json::from_str(&line) {
                        Ok(c) => _ = tx.send(Ev::Cmd(id, c)),
                        Err(e) => eprintln!("bad command: {e}"),
                    }
                }
                let _ = tx.send(Ev::Gone(id));
            });
        }
    });
}

fn write_loop(mut w: UnixStream, rx: Receiver<Line>) {
    for l in rx {
        if w.write_all(&l).is_err() {
            break;
        }
    }
    let _ = w.shutdown(std::net::Shutdown::Both);
}

fn encode(m: &Msg) -> Line {
    let mut v = serde_json::to_vec(m).unwrap_or_default();
    v.push(b'\n');
    v.into()
}

impl Player {
    fn serve(&mut self, rx: Receiver<Ev>) {
        let mut idle = Instant::now();
        loop {
            match rx.recv_timeout(self.until_play().unwrap_or(Duration::from_secs(60))) {
                Ok(Ev::Signal) | Ok(Ev::Cmd(_, Cmd::Quit)) => {
                    self.sync();
                    return;
                }
                Ok(e) => {
                    self.handle(e);
                    self.sync();
                }
                Err(_) => {}
            }
            if self.until_play().is_some_and(|d| d.is_zero()) {
                self.report_play();
            }
            // Downloads and phones need us as well.
            if !self.paused || !self.clients.is_empty() || !self.active.is_empty() || self.phones.is_some() {
                idle = Instant::now();
            } else if idle.elapsed() > IDLE_EXIT {
                return;
            }
        }
    }

    fn handle(&mut self, e: Ev) {
        match e {
            Ev::Conn(id, tx) => {
                let _ = tx.try_send(encode(&Msg::State(self.state())));
                self.clients.insert(id, Client { tx, queue: false });
            }
            Ev::Gone(id) => {
                // One-shot clients read the state after their commands were applied.
                self.sync();
                if let Some(c) = self.clients.remove(&id) {
                    let _ = c.tx.try_send(encode(&Msg::State(self.state())));
                }
                self.unwatch(id);
            }
            Ev::Cmd(id, c) => self.command(id, c),
            Ev::Resolved(id, r) => self.resolved(id, r),
            Ev::Started(g) if g == self.gen_id => {
                self.audible = true;
                self.failures = 0;
                self.prefetch();
                self.extend_radio();
            }
            Ev::Ended(g, why) if g == self.gen_id => self.ended(why),
            Ev::Started(_) | Ev::Ended(..) | Ev::Signal => {}
            Ev::LikeStatus(id, l) => {
                if self.current().is_some_and(|t| t.id == id) {
                    self.like = l;
                }
            }
            Ev::Reported(n, r) => match r {
                Ok(t) => {
                    self.history_failed = false;
                    if n == self.play_no {
                        self.tracking = Some(t);
                    }
                }
                // Once is enough; it would otherwise repeat for every song.
                Err(e) if !self.history_failed => {
                    self.history_failed = true;
                    self.toast(format!("could not add to history: {e}"));
                }
                Err(_) => {}
            },
            Ev::Radio(seed, r) => self.radio(seed, r),
            Ev::Toast(t) => self.toast(t),
            Ev::Cast(n, e) if n == self.cast_no => self.cast_event(e),
            Ev::Phone(n, a) if n == self.phones_no => self.ask(a),
            Ev::Cast(..) | Ev::Phone(..) => {}
            Ev::Discord(n, s) if n == self.discord_no => self.discord_status = s,
            Ev::Discord(..) => {}
            Ev::Album(id, found) => {
                if let Some(f) = found.filter(|f| !f.album.is_empty()) {
                    for e in self.queue.iter_mut().filter(|e| e.item.id == id) {
                        (e.item.album, e.item.album_id) = (f.album.clone(), f.album_id.clone());
                    }
                }
                if self.album_for.0 == id {
                    self.album_for.1 = false;
                }
            }
            Ev::Handoff(n, items, start) if n == self.handoff => self.take_over(items, start),
            Ev::Handoff(..) => {}
            Ev::Downloaded(t, r) => self.downloaded(t, r),
        }
    }

    fn command(&mut self, id: u64, c: Cmd) {
        match c {
            Cmd::Play { items, index } => {
                let items: Vec<Item> = items.into_iter().filter(|i| i.kind == Kind::Song).collect();
                if items.is_empty() {
                    return;
                }
                self.queue = items.into_iter().enumerate().map(|(i, item)| Entry { seq: i as u32, item }).collect();
                self.index = index.min(self.queue.len() - 1);
                if self.shuffle {
                    self.queue.swap(0, self.index);
                    self.index = 0;
                    self.shuffle_rest();
                }
                self.radio_for.clear();
                self.queue_changed();
                self.failures = 0;
                self.play_current(0);
            }
            Cmd::Enqueue { items, next } => {
                let items: Vec<Item> = items.into_iter().filter(|i| i.kind == Kind::Song).collect();
                let was_empty = self.queue.is_empty();
                self.insert(items, next);
                if was_empty && !self.queue.is_empty() {
                    self.index = 0;
                    self.play_current(0);
                }
            }
            Cmd::Jump(i) if i < self.queue.len() => {
                self.index = i;
                self.failures = 0;
                self.play_current(0);
            }
            Cmd::Jump(_) => {}
            Cmd::Remove(i) => self.remove(i),
            Cmd::Clear => {
                self.queue.clear();
                self.index = 0;
                self.stop();
                self.resume_ms = 0;
                self.queue_changed();
            }
            Cmd::Toggle => {
                if self.queue.is_empty() {
                    return;
                }
                self.set_paused(!self.paused);
                self.failures = 0;
                if !self.paused && self.session.is_none() && !self.on_cast && !self.waiting {
                    self.play_current(self.resume_ms);
                }
            }
            Cmd::Next => {
                self.failures = 0;
                self.advance(true);
            }
            Cmd::Prev => {
                self.failures = 0;
                // Like every player: restart the song first, go back on the second press.
                if self.pos() > 4000 || (self.index == 0 && self.repeat != Repeat::All) {
                    self.seek(0);
                } else if !self.queue.is_empty() {
                    self.index = self.index.checked_sub(1).unwrap_or(self.queue.len() - 1);
                    self.play_current(0);
                }
            }
            Cmd::SeekBy(d) => self.seek(self.pos().saturating_add_signed(d)),
            Cmd::SeekTo(ms) => self.seek(ms),
            Cmd::VolumeBy(d) => self.set_volume((self.volume() as i32).saturating_add(d).clamp(0, 100) as u8),
            Cmd::Volume(v) => self.set_volume(v.min(100)),
            Cmd::Shuffle => {
                self.shuffle = !self.shuffle;
                if self.shuffle {
                    self.shuffle_rest();
                } else if !self.queue.is_empty() {
                    let cur = self.queue[self.index].seq;
                    self.queue.sort_by_key(|e| e.seq);
                    self.index = self.queue.iter().position(|e| e.seq == cur).unwrap_or(0);
                }
                self.queue_changed();
            }
            Cmd::Repeat => {
                self.repeat = match self.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                }
            }
            Cmd::Autoplay => {
                self.autoplay = !self.autoplay;
                self.extend_radio();
            }
            Cmd::History(on) => {
                self.history = on.unwrap_or(!self.history);
                self.history_failed = false;
                self.toast(format!("history reporting is {}", if self.history { "on" } else { "off" }));
                self.save();
            }
            Cmd::Rate(want) => self.rate(want),
            Cmd::Viz(on) => {
                self.unwatch(id);
                if on && let Some(c) = self.clients.get(&id) {
                    let mut v = self.viz.lock().unwrap();
                    v.push((id, c.tx.clone()));
                    if v.len() == 1 {
                        spawn_viz(self.viz.clone(), self.out.clone());
                    }
                }
            }
            Cmd::WatchQueue => {
                if let Some(c) = self.clients.get_mut(&id) {
                    c.queue = true;
                    let _ = c.tx.try_send(encode(&Msg::Queue(self.queue.iter().map(|e| e.item.clone()).collect())));
                }
            }
            Cmd::ReloadAuth => {
                // Finish under the account that was listening.
                self.finish_play();
                self.history_failed = false;
                self.yt = Ytm::new();
                self.streams.clear();
                self.fetch_like();
            }
            Cmd::Download { list, songs } => {
                let songs: Vec<Item> = songs.into_iter().filter(|i| i.kind == Kind::Song && !i.id.is_empty()).collect();
                self.index_file.add(list, songs);
                self.downloads_changed();
                self.pending = self.index_file.missing().into();
                self.pending.retain(|s| !self.active.contains_key(&s.id));
                match self.pending.len() + self.active.len() {
                    0 => self.toast("already downloaded".into()),
                    1 => self.toast("downloading 1 song".into()),
                    n => self.toast(format!("downloading {n} songs")),
                }
                self.download_more();
            }
            Cmd::Undownload(id) => {
                let known = self.index_file.remove(&id);
                self.pending.retain(|s| self.index_file.wants(&s.id));
                for (s, (job, stop)) in &self.active {
                    if !self.index_file.wants(s) {
                        stop.store(true, Relaxed);
                        job.cancel();
                    }
                }
                self.downloads_changed();
                self.toast(match (known, self.index_file.wants(&id)) {
                    (true, false) => "download removed".into(),
                    (true, true) => "removed, but a downloaded playlist or album still has it".into(),
                    _ => "it belongs to a downloaded playlist or album; remove that instead".into(),
                });
            }
            Cmd::Cast(d) => self.cast_to(d),
            Cmd::Receive(on) => {
                let on = on.unwrap_or(self.phones.is_none());
                if on != self.phones.is_some() {
                    self.receive(on);
                    self.save();
                }
            }
            Cmd::Theme(name) => {
                self.theme = name;
                self.save();
            }
            Cmd::CoverColors(on) => {
                self.cover_colors = on.unwrap_or(!self.cover_colors);
                self.save();
            }
            Cmd::Discord(on) => {
                self.discord(on);
                self.save();
            }
            Cmd::PairCode => {
                self.code.clear();
                match &self.phones {
                    Some(p) => p.code(),
                    None => self.toast("phones are not allowed to play here yet".into()),
                }
            }
            Cmd::Quit => {}
        }
    }

    // ---- playback

    fn current(&self) -> Option<&Item> {
        self.queue.get(self.index).map(|e| &e.item)
    }

    fn pos(&self) -> u64 {
        match (&self.cast, &self.session) {
            (Some(c), _) if self.on_cast => c.pos_ms(),
            (_, Some(s)) => s.pos_ms(),
            _ => self.resume_ms,
        }
    }

    fn stop(&mut self) {
        self.session = None;
        if std::mem::take(&mut self.on_cast)
            && let Some(c) = &self.cast
        {
            c.stop();
        }
        self.gen_id += 1;
        self.audible = false;
        self.waiting = false;
    }

    fn set_paused(&mut self, p: bool) {
        self.paused = p;
        self.out.set_paused(p);
        if let Some(c) = self.cast.as_ref().filter(|_| self.on_cast) {
            c.pause(p);
        }
        if p {
            self.save();
        }
    }

    fn volume(&self) -> u8 {
        if self.cast.is_some() { self.cast_volume } else { self.volume }
    }

    fn set_volume(&mut self, v: u8) {
        if let Some(c) = &self.cast {
            self.cast_volume = v;
            return c.volume(v);
        }
        self.volume = v;
        self.out.set_volume(v);
    }

    /// Start the track at `index` from scratch.
    fn play_current(&mut self, at: u64) {
        self.finish_play();
        self.retries = 0;
        self.like = Like::None;
        std::thread::spawn(store::prune);
        self.set_paused(false);
        self.load(at);
        self.fetch_like();
        self.save();
    }

    fn load(&mut self, at: u64) {
        self.stop();
        self.out.silence();
        self.resume_ms = at;
        let Some(id) = self.current().map(|t| t.id.clone()) else { return };
        self.look_on_disk(&id);
        match self.streams.get(&id).filter(|s| s.expires > Instant::now()).cloned() {
            Some(s) => self.start(&s, at),
            None => {
                self.waiting = true;
                self.resolve(&id);
            }
        }
    }

    /// A local copy needs no yt-dlp and starts at once.
    fn look_on_disk(&mut self, id: &str) {
        let have = self.streams.get(id).is_some_and(|s| s.expires > Instant::now());
        if !have
            && !self.damaged.contains(id)
            && let Some(s) = store::find(id)
        {
            self.streams.insert(id.into(), s);
        }
    }

    fn start(&mut self, s: &Stream, at: u64) {
        if let Some(e) = self.queue.get_mut(self.index)
            && s.dur > 0
        {
            e.item.dur = s.dur;
        }
        let g = self.gen_id;
        if let Some(c) = &self.cast {
            if let Some(t) = self.queue.get(self.index) {
                c.load(g, &t.item, s, at, self.paused);
                self.on_cast = true;
            }
            return;
        }
        let (a, b) = (self.tx.clone(), self.tx.clone());
        self.session = Some(Session::start(&self.out, s, at, move || _ = a.send(Ev::Started(g)), move |e| _ = b.send(Ev::Ended(g, e))));
    }

    /// At most one yt-dlp runs at a time; a request for another track replaces it.
    fn resolve(&mut self, id: &str) {
        if let Some((cur, job)) = &self.job {
            if cur == id {
                return;
            }
            job.cancel();
        }
        let (job, tx, id) = (Job::default(), self.tx.clone(), id.to_string());
        self.job = Some((id.clone(), job.clone()));
        std::thread::spawn(move || {
            if let Some(r) = job.run(&id) {
                let _ = tx.send(Ev::Resolved(id, r));
            }
        });
    }

    fn resolved(&mut self, id: String, r: Result<Stream, String>) {
        if self.job.as_ref().is_none_or(|j| j.0 != id) {
            return;
        }
        self.job = None;
        let wanted = self.waiting && self.current().is_some_and(|t| t.id == id);
        match r {
            Ok(mut s) => {
                store::keep(&id, &mut s);
                self.streams.retain(|_, s| s.expires > Instant::now());
                if self.streams.len() > 32 {
                    self.streams.clear();
                }
                self.streams.insert(id, s.clone());
                if wanted {
                    self.waiting = false;
                    self.start(&s, self.resume_ms);
                }
            }
            Err(e) if wanted => self.failed(e),
            // A failed prefetch is retried, and reported, once the track is due.
            Err(_) => {}
        }
    }

    fn failed(&mut self, why: String) {
        self.stop();
        if self.resume_ms > 0 {
            // It played before, so the connection is the likely culprit: keep the place.
            self.set_paused(true);
            return self.toast(format!("playback interrupted, press play to resume ({why})"));
        }
        self.failures += 1;
        let title = self.current().map(|t| t.title.clone()).unwrap_or_default();
        self.toast(format!("{title}: {why}"));
        let fatal = crate::resolve::ytdlp().is_err();
        let more = self.index + 1 < self.queue.len();
        if fatal || self.failures >= MAX_FAILURES || !more {
            self.set_paused(true);
        } else {
            self.advance(true);
        }
    }

    fn ended(&mut self, why: Ended) {
        let pos = self.pos();
        let dur = self.current().map_or(0, |t| t.dur as u64 * 1000);
        match why {
            Ended::NoDevice(e) => {
                self.stop();
                self.resume_ms = pos;
                self.set_paused(true);
                self.toast(e);
            }
            // The stream broke off: get a fresh URL and continue where it stopped.
            Ended::Eof { error } if pos + 5000 < dur || (dur == 0 && error.is_some()) => {
                let id = self.current().map(|t| t.id.clone()).unwrap_or_default();
                if self.streams.remove(&id).is_some_and(|s| s.url.is_empty()) {
                    self.damaged.insert(id);
                }
                self.resume_ms = pos;
                if self.retries >= 3 {
                    self.failed(error.unwrap_or_else(|| "stream ended early".into()));
                } else {
                    self.retries += 1;
                    self.load(pos);
                }
            }
            Ended::Eof { .. } => self.advance(false),
        }
    }

    /// Move on, either because the user asked (`skip`) or because the track finished.
    fn advance(&mut self, skip: bool) {
        if self.queue.is_empty() {
            return;
        }
        if self.repeat == Repeat::One && !skip {
            return self.play_current(0);
        }
        if self.index + 1 < self.queue.len() {
            self.index += 1;
        } else if self.repeat == Repeat::All {
            self.index = 0;
        } else {
            self.finish_play();
            self.stop();
            self.resume_ms = 0;
            self.set_paused(true);
            return;
        }
        self.play_current(0);
    }

    fn seek(&mut self, ms: u64) {
        let Some(t) = self.current() else { return };
        let end = t.dur as u64 * 1000;
        if end > 0 && ms >= end {
            return self.advance(true);
        }
        if let Some(c) = self.cast.as_ref().filter(|_| self.on_cast && self.audible) {
            c.seek(ms);
        } else if self.session.is_some() || self.on_cast {
            // Seeking works while paused too: the new session waits for the unpause.
            self.load(ms);
        } else {
            self.resume_ms = ms;
        }
    }

    fn prefetch(&mut self) {
        let next = match self.repeat {
            Repeat::One => return,
            Repeat::All => (self.index + 1) % self.queue.len().max(1),
            Repeat::Off => self.index + 1,
        };
        let Some(id) = self.queue.get(next).map(|e| e.item.id.clone()) else { return };
        self.look_on_disk(&id);
        if !self.waiting && !self.streams.get(&id).is_some_and(|s| s.expires > Instant::now()) {
            self.resolve(&id);
        }
    }

    // ---- queue

    fn insert(&mut self, items: Vec<Item>, next: bool) {
        if items.is_empty() {
            return;
        }
        if next && !self.queue.is_empty() {
            let seq = self.queue[self.index].seq;
            let at = self.index + 1;
            self.queue.splice(at..at, items.into_iter().map(|item| Entry { seq, item }));
            // Keep `seq` unique, in original order, whatever the play order is.
            let mut order: Vec<usize> = (0..self.queue.len()).collect();
            order.sort_by_key(|i| self.queue[*i].seq);
            for (n, i) in order.into_iter().enumerate() {
                self.queue[i].seq = n as u32;
            }
        } else {
            let base = self.queue.iter().map(|e| e.seq + 1).max().unwrap_or(0);
            let from = self.queue.len();
            self.queue.extend(items.into_iter().enumerate().map(|(i, item)| Entry { seq: base + i as u32, item }));
            if self.shuffle && from > 0 {
                self.shuffle_rest();
            }
        }
        self.queue_changed();
    }

    fn remove(&mut self, i: usize) {
        if i >= self.queue.len() {
            return;
        }
        self.queue.remove(i);
        let current = i == self.index;
        if i < self.index {
            self.index -= 1;
        }
        self.queue_changed();
        if current {
            if self.index < self.queue.len() {
                let paused = self.paused;
                self.play_current(0);
                self.set_paused(paused);
            } else {
                self.index = self.queue.len().saturating_sub(1);
                self.stop();
                self.resume_ms = 0;
                self.set_paused(true);
            }
        }
    }

    fn shuffle_rest(&mut self) {
        for i in (self.index + 2..self.queue.len()).rev() {
            // xorshift64
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            let lo = self.index + 1;
            self.queue.swap(i, lo + (self.rng % (i - lo + 1) as u64) as usize);
        }
    }

    fn queue_changed(&mut self) {
        if self.clients.values().any(|c| c.queue) {
            let l = encode(&Msg::Queue(self.queue.iter().map(|e| e.item.clone()).collect()));
            self.clients.retain(|_, c| !c.queue || c.tx.try_send(l.clone()).is_ok());
        }
        if self.audible {
            self.prefetch();
            self.extend_radio();
        }
    }

    /// Near the end of the queue, continue with similar songs.
    fn extend_radio(&mut self) {
        if !self.autoplay || self.repeat != Repeat::Off || self.index + 2 < self.queue.len() {
            return;
        }
        let Some(seed) = self.queue.last().map(|e| e.item.id.clone()) else { return };
        if self.radio_for == seed {
            return;
        }
        self.radio_for = seed.clone();
        let (yt, tx) = (self.yt.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let r = yt.radio(&seed);
            trim_heap();
            let _ = tx.send(Ev::Radio(seed, r));
        });
    }

    fn radio(&mut self, seed: String, r: Result<Vec<Item>, String>) {
        if self.radio_for != seed || !self.autoplay || self.queue.last().is_none_or(|e| e.item.id != seed) {
            return;
        }
        match r {
            Ok(items) => {
                let new: Vec<Item> = items.into_iter().filter(|i| self.queue.iter().all(|e| e.item.id != i.id)).collect();
                self.insert(new, false);
            }
            Err(e) => {
                self.radio_for.clear();
                self.toast(format!("autoplay: {e}"));
            }
        }
    }

    // ---- other devices

    /// Continue the music on a device, or here.
    fn cast_to(&mut self, d: Option<Device>) {
        if d.is_none() && self.cast.is_none() {
            return;
        }
        let (pos, playing) = (self.pos(), !self.paused);
        self.stop();
        self.cast_no += 1;
        self.cast = None;
        self.resume_ms = pos;
        if let Some(d) = d {
            let (tx, n) = (self.tx.clone(), self.cast_no);
            self.toast(format!("connecting to {}", d.name));
            // Unknown until the device tells.
            self.cast_volume = 0;
            self.cast = Some(Cast::connect(&d, self.out.clone(), move |e| _ = tx.send(Ev::Cast(n, e))));
        }
        if playing {
            self.load(pos);
        }
    }

    fn cast_event(&mut self, e: cast::Ev) {
        match e {
            cast::Ev::Started(g) => self.handle(Ev::Started(g)),
            cast::Ev::Ended(g, error) => self.handle(Ev::Ended(g, Ended::Eof { error })),
            cast::Ev::Volume(v) => self.cast_volume = v,
            cast::Ev::Paused(p) => {
                if self.on_cast && p != self.paused {
                    self.set_paused(p);
                }
            }
            cast::Ev::Gone(why) => {
                let name = self.cast.as_ref().map(|c| c.name.clone()).unwrap_or_default();
                let pos = self.pos();
                self.on_cast = false;
                self.stop();
                self.cast = None;
                self.resume_ms = pos;
                // Do not suddenly play out loud here.
                self.set_paused(true);
                self.toast(format!("{name}: {why}"));
            }
        }
    }

    fn receive(&mut self, on: bool) {
        self.phones_no += 1;
        self.phones = None;
        self.sent = None;
        self.code.clear();
        self.phone.clear();
        if on {
            let (tx, n) = (self.tx.clone(), self.phones_no);
            match Phones::start(move |a| _ = tx.send(Ev::Phone(n, a))) {
                Ok(p) => self.phones = Some(p),
                Err(e) => self.toast(e),
            }
        }
    }

    fn ask(&mut self, a: Ask) {
        match a {
            Ask::Play { ids, index, at_ms } => self.look_up(ids, Some((index, at_ms))),
            Ask::Queue(ids) => self.look_up(ids, None),
            Ask::Pause(p) => {
                if p != self.paused {
                    self.command(0, Cmd::Toggle);
                }
            }
            Ask::Next => self.command(0, Cmd::Next),
            Ask::Prev => self.command(0, Cmd::Prev),
            Ask::Seek(ms) => self.seek(ms),
            Ask::Volume(v) => self.set_volume(v),
            Ask::Stop => self.command(0, Cmd::Clear),
            Ask::Phone(name) => {
                if name != self.phone && !name.is_empty() {
                    self.toast(format!("{name} is connected"));
                }
                self.phone = name;
            }
            Ask::Code(Ok(c)) => self.code = c,
            Ask::Code(Err(e)) | Ask::Trouble(e) => self.toast(e),
        }
    }

    /// Phones send ids only, so titles have to be fetched.
    fn look_up(&mut self, ids: Vec<String>, start: Option<(usize, u64)>) {
        self.handoff += 1;
        let (yt, tx, n) = (self.yt.clone(), self.tx.clone(), self.handoff);
        let known: HashMap<String, Item> = self.queue.iter().map(|e| (e.item.id.clone(), e.item.clone())).collect();
        std::thread::spawn(move || {
            let new: Vec<String> = ids.iter().filter(|i| !known.contains_key(*i)).cloned().collect();
            let got = if new.is_empty() { vec![] } else { yt.songs(&new).unwrap_or_default() };
            trim_heap();
            let got: HashMap<String, Item> = got.into_iter().map(|i| (i.id.clone(), i)).chain(known).collect();
            let items = ids.into_iter().map(|id| got.get(&id).cloned().unwrap_or_else(|| Item { title: id.clone(), id, ..Default::default() })).collect();
            let _ = tx.send(Ev::Handoff(n, items, start));
        });
    }

    fn take_over(&mut self, mut items: Vec<Item>, start: Option<(usize, u64)>) {
        // The order is the phone's, which has its own shuffle.
        self.shuffle = false;
        let index = match start {
            Some((i, _)) => i.min(items.len() - 1),
            None => match self.current().cloned() {
                Some(cur) => items.iter().position(|i| i.id == cur.id).unwrap_or_else(|| {
                    items.insert(0, cur);
                    0
                }),
                None => 0,
            },
        };
        self.queue = items.into_iter().enumerate().map(|(i, item)| Entry { seq: i as u32, item }).collect();
        self.index = index;
        self.radio_for.clear();
        if let Some((_, at)) = start {
            self.failures = 0;
            self.play_current(at);
        }
        self.queue_changed();
    }

    // ---- downloads

    fn downloads_changed(&mut self) {
        self.downloads += 1;
        if let Err(e) = self.index_file.save() {
            self.toast(e);
        }
    }

    fn download_more(&mut self) {
        while self.active.len() < DOWNLOADERS {
            let Some(t) = self.pending.pop_front() else { break };
            let (job, stop): (Job, Arc<AtomicBool>) = Default::default();
            self.active.insert(t.id.clone(), (job.clone(), stop.clone()));
            let (yt, tx) = (self.yt.clone(), self.tx.clone());
            std::thread::spawn(move || {
                let mut r = store::download(&yt, &t, &job, &stop);
                if matches!(r, Some(Err(_))) && !stop.load(Relaxed) {
                    r = store::download(&yt, &t, &job, &stop);
                }
                trim_heap();
                let _ = tx.send(Ev::Downloaded(t, r));
            });
        }
    }

    fn downloaded(&mut self, t: Item, r: Option<Result<(), String>>) {
        self.active.remove(&t.id);
        self.downloads += 1;
        if !self.index_file.wants(&t.id) {
            // Removed while it was finishing.
            store::discard(&t.id);
        } else {
            match r {
                Some(Ok(())) => {
                    self.tally.0 += 1;
                    self.damaged.remove(&t.id);
                }
                Some(Err(e)) => {
                    self.tally.1 += 1;
                    self.toast(format!("could not download {}: {e}", t.title));
                    if self.tally.0 == 0 && self.tally.1 >= MAX_FAILURES as usize {
                        // Most likely offline; trying hundreds more is pointless.
                        self.pending.clear();
                    }
                }
                // Cancelled, then wanted again.
                None => self.pending.push_back(t),
            }
        }
        self.download_more();
        if self.active.is_empty() {
            match std::mem::take(&mut self.tally) {
                (0, 0) => {}
                (n, 0) => self.toast(format!("downloads finished: {n} new")),
                (n, bad) => self.toast(format!("downloads finished: {n} new, {bad} failed; download again to retry")),
            }
        }
    }

    // ---- history

    /// Time until the current song counts as played, if that is still to come.
    fn until_play(&self) -> Option<Duration> {
        if self.reported || !self.history || !self.yt.signed_in() || self.paused || !self.audible {
            return None;
        }
        let dur = self.current()?.dur as u64 * 1000;
        let need = if dur > 0 { PLAY_MS.min(dur / 2) } else { PLAY_MS };
        let left = need.saturating_sub(self.out.heard.load(Relaxed));
        // Not shorter than this, or a stalled stream would keep us spinning.
        Some(Duration::from_millis(if left == 0 { 0 } else { left.max(100) }))
    }

    fn report_play(&mut self) {
        let Some(id) = self.current().map(|t| t.id.clone()) else { return };
        self.reported = true;
        let (yt, tx, n) = (self.yt.clone(), self.tx.clone(), self.play_no);
        std::thread::spawn(move || {
            let r = yt.report_play(&id);
            trim_heap();
            let _ = tx.send(Ev::Reported(n, r));
        });
    }

    /// The song is over or replaced: add how long it was listened to, and start counting anew.
    fn finish_play(&mut self) {
        let heard = self.out.heard.swap(0, Relaxed) / 1000;
        self.play_no += 1;
        self.reported = false;
        if let Some(t) = self.tracking.take() {
            let yt = self.yt.clone();
            std::thread::spawn(move || {
                if let Err(e) = yt.report_time(&t, heard) {
                    eprintln!("history: {e}");
                }
            });
        }
    }

    // ---- likes

    fn fetch_like(&mut self) {
        if !self.yt.signed_in() {
            return;
        }
        let Some(id) = self.current().map(|t| t.id.clone()) else { return };
        let (yt, tx) = (self.yt.clone(), self.tx.clone());
        std::thread::spawn(move || {
            if let Ok(l) = yt.like_status(&id) {
                let _ = tx.send(Ev::LikeStatus(id, l));
            }
            trim_heap();
        });
    }

    fn rate(&mut self, want: Like) {
        let Some(id) = self.current().map(|t| t.id.clone()) else { return };
        if !self.yt.signed_in() {
            return self.toast("sign in first: run `musex login`".into());
        }
        let old = self.like;
        let new = if old == want { Like::None } else { want };
        self.like = new;
        let (yt, tx) = (self.yt.clone(), self.tx.clone());
        let vid = id.clone();
        std::thread::spawn(move || {
            if let Err(e) = yt.rate_song(&vid, new) {
                let _ = tx.send(Ev::LikeStatus(vid, old));
                let _ = tx.send(Ev::Toast(e));
            }
        });
        // Same as the official apps: disliking a song also skips it.
        if new == Like::Disliked && !self.paused {
            self.advance(true);
        }
    }

    // ---- Discord

    fn discord(&mut self, on: bool) {
        self.discord_no += 1;
        self.discord_status.clear();
        let (n, tx) = (self.discord_no, self.tx.clone());
        // An old connection ends when it is replaced.
        self.discord = on.then(|| Discord::new(move |s| _ = tx.send(Ev::Discord(n, s))));
    }

    fn show_on_discord(&mut self) {
        if self.discord.is_none() {
            return;
        }
        if let Some(id) = self.current().filter(|t| !self.paused && t.album.is_empty() && t.id != self.album_for.0).map(|t| t.id.clone()) {
            self.album_for = (id.clone(), true);
            let (yt, tx) = (self.yt.clone(), self.tx.clone());
            std::thread::spawn(move || {
                let found = yt.songs(std::slice::from_ref(&id)).ok().and_then(|v| v.into_iter().next());
                let _ = tx.send(Ev::Album(id, found));
                trim_heap();
            });
        }
        let song = match self.current() {
            Some(t) if !self.paused && self.album_for.1 && self.album_for.0 == t.id => return,
            // Until the sound starts, the position is not known.
            Some(_) if !self.paused && !self.audible => return,
            Some(t) if !self.paused => Some(Playing::new(t.clone(), self.pos())),
            _ => None,
        };
        if let Some(d) = &mut self.discord {
            d.show(song);
        }
    }

    // ---- clients

    fn state(&self) -> State {
        State {
            track: self.current().cloned(),
            pos_ms: self.pos(),
            playing: !self.paused,
            loading: !self.paused && !self.audible,
            volume: self.volume(),
            shuffle: self.shuffle,
            repeat: self.repeat,
            autoplay: self.autoplay,
            history: self.history,
            like: self.like,
            index: self.index,
            queue_len: self.queue.len(),
            quality: self.current().and_then(|t| self.streams.get(&t.id)).map(|s| s.quality.clone()).unwrap_or_default(),
            downloading: self.pending.len() + self.active.len(),
            downloads: self.downloads,
            cast: self.cast.as_ref().map(|c| c.name.clone()).unwrap_or_default(),
            receive: self.phones.is_some(),
            code: self.code.clone(),
            phone: self.phone.clone(),
            theme: self.theme.clone(),
            cover_colors: self.cover_colors,
            discord: self.discord.is_some(),
            discord_status: self.discord_status.clone(),
        }
    }

    /// Broadcast the state if it changed. Clients advance the position themselves.
    fn sync(&mut self) {
        self.show_on_discord();
        let s = self.state();
        let same = self.sent.as_ref().is_some_and(|o| {
            let drift = s.pos_ms.abs_diff(o.pos_ms);
            State { pos_ms: s.pos_ms, ..o.clone() } == s && (drift == 0 || s.playing)
        });
        if same {
            return;
        }
        if let Some(p) = &self.phones {
            p.update(Snap {
                video: s.track.as_ref().map(|t| t.id.clone()).unwrap_or_default(),
                index: s.index,
                pos_ms: s.pos_ms,
                dur_ms: s.track.as_ref().map_or(0, |t| t.dur as u64 * 1000),
                playing: s.playing,
                loading: s.loading,
                volume: s.volume,
                prev: s.index > 0,
                next: s.index + 1 < s.queue_len,
            });
        }
        let l = encode(&Msg::State(s.clone()));
        self.clients.retain(|_, c| c.tx.try_send(l.clone()).is_ok());
        self.sent = Some(s);
    }

    fn toast(&mut self, t: String) {
        eprintln!("{t}");
        let l = encode(&Msg::Toast(t));
        self.clients.retain(|_, c| c.tx.try_send(l.clone()).is_ok());
    }

    fn unwatch(&self, id: u64) {
        self.viz.lock().unwrap().retain(|v| v.0 != id);
    }

    fn save(&self) {
        let s = Saved {
            queue: self.queue.clone(),
            index: self.index,
            pos_ms: self.pos(),
            volume: Some(self.volume),
            shuffle: self.shuffle,
            repeat: self.repeat,
            autoplay: Some(self.autoplay),
            history: Some(self.history),
            receive: self.phones.is_some(),
            theme: self.theme.clone(),
            cover_colors: self.cover_colors,
            discord: self.discord.is_some(),
        };
        let r = private_dir(&state_dir()).and_then(|_| private_write(&state_dir().join("state.json"), &serde_json::to_vec(&s)?));
        if let Err(e) = r {
            eprintln!("could not save state: {e}");
        }
    }
}

/// Runs only while someone is watching.
fn spawn_viz(subs: VizSubs, out: Arc<Output>) {
    std::thread::spawn(move || {
        out.tap.store(true, Relaxed);
        let mut m = Meter::new();
        let mut last = usize::MAX;
        loop {
            // Nothing new written since the last frames means paused or buffering.
            let at = out.written();
            let fresh = at != last || m.recent(false);
            if at != last {
                m.recent(true);
                last = at;
            }
            let (frame, moving) = m.step(fresh.then(|| out.spectrum()));
            {
                let mut v = subs.lock().unwrap();
                if v.is_empty() {
                    // Cleared under the lock, so a new subscriber cannot be overlooked.
                    out.tap.store(false, Relaxed);
                    return;
                }
                if moving || m.settle() {
                    let l = encode(&Msg::Viz(frame));
                    v.retain(|s| !matches!(s.1.try_send(l.clone()), Err(mpsc::TrySendError::Disconnected(_))));
                }
            }
            std::thread::sleep(if moving || fresh { Meter::FRAME } else { Duration::from_millis(150) });
        }
    });
}

/// Responses are large, short-lived JSON trees; hand the memory back to the system.
pub fn trim_heap() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}
