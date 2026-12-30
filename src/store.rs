//! Songs on disk: downloads the user asked for, and a size-limited cache of what was played.
//! Both hold the original stream next to a small description, `<id>.json`.
use crate::decode;
use crate::lyrics::{self, Lyrics};
use crate::model::*;
use crate::resolve::{Job, Stream};
use crate::ytm::{Page, Ytm};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const DEFAULT_CACHE_MB: u64 = 1024;

fn songs_dir() -> PathBuf {
    data_dir().join("songs")
}

/// Video ids are [A-Za-z0-9_-], but they come from the network.
pub fn safe(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect()
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Meta {
    quality: String,
    native: bool,
    dur: u32,
}

impl Meta {
    fn ext(&self) -> &'static str {
        if self.native { "m4a" } else { "webm" }
    }
}

// ---------------------------------------------------------------- one song

/// A song file, possibly still being filled in whatever order playback asks for.
#[derive(Debug)]
pub struct Disk {
    file: File,
    st: Mutex<Fill>,
    /// Final location without extension.
    dest: PathBuf,
}

#[derive(Debug, Default)]
struct Fill {
    path: PathBuf,
    total: u64,
    /// Sorted, non-touching byte ranges that are present.
    have: Vec<(u64, u64)>,
    done: bool,
}

impl Disk {
    fn create(dir: &Path, id: &str) -> io::Result<Self> {
        static N: AtomicU64 = AtomicU64::new(0);
        private_dir(dir)?;
        let path = dir.join(format!("{}.{}.part", safe(id), N.fetch_add(1, Relaxed)));
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path)?;
        Ok(Disk { file, st: Mutex::new(Fill { path, ..Default::default() }), dest: dir.join(safe(id)) })
    }

    /// Part of the song, and its total size, if that part is here.
    pub fn read(&self, from: u64, len: u64) -> Option<(Vec<u8>, u64)> {
        let g = self.st.lock().unwrap();
        let end = (from + len).min(g.total);
        if from >= end || !g.have.iter().any(|h| h.0 <= from && end <= h.1) {
            return None;
        }
        let total = g.total;
        drop(g);
        let mut buf = vec![0; (end - from) as usize];
        self.file.read_exact_at(&mut buf, from).ok()?;
        Some((buf, total))
    }

    pub fn write(&self, from: u64, data: &[u8], total: u64, s: &Stream) -> io::Result<()> {
        let mut g = self.st.lock().unwrap();
        if g.done || (g.total != 0 && g.total != total) {
            return Ok(());
        }
        self.file.write_all_at(data, from)?;
        g.total = total;
        add_span(&mut g.have, (from, from + data.len() as u64));
        if g.have != [(0, total)] {
            return Ok(());
        }
        let meta = Meta { quality: s.quality.clone(), native: s.native, dur: s.dur };
        let to = self.dest.with_extension(meta.ext());
        fs::rename(&g.path, &to)?;
        private_write(&self.dest.with_extension("json"), &serde_json::to_vec(&meta)?)?;
        (g.path, g.done) = (to, true);
        Ok(())
    }

    /// Where the finished file is.
    pub fn complete(&self) -> Option<PathBuf> {
        let g = self.st.lock().unwrap();
        g.done.then(|| g.path.clone())
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let g = self.st.get_mut().unwrap();
        if !g.done {
            let _ = fs::remove_file(&g.path);
        }
    }
}

fn add_span(have: &mut Vec<(u64, u64)>, new: (u64, u64)) {
    have.push(new);
    have.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(have.len());
    for &(a, b) in have.iter() {
        match out.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    *have = out;
}

fn open(dir: &Path, id: &str) -> Option<Stream> {
    let dest = dir.join(safe(id));
    let m: Meta = serde_json::from_slice(&fs::read(dest.with_extension("json")).ok()?).ok()?;
    let path = dest.with_extension(m.ext());
    let file = File::open(&path).ok()?;
    let total = file.metadata().ok()?.len();
    // Recently used songs are the last to leave the cache.
    let _ = file.set_modified(SystemTime::now());
    let st = Mutex::new(Fill { path, total, have: vec![(0, total)], done: true });
    Some(Stream {
        url: String::new(),
        user_agent: String::new(),
        dur: m.dur,
        quality: m.quality,
        expires: Instant::now() + Duration::from_secs(10 * 365 * 86400),
        ready: Instant::now(),
        native: m.native,
        disk: Some(Arc::new(Disk { file, st, dest })),
    })
}

/// A complete local copy.
pub fn find(id: &str) -> Option<Stream> {
    open(&songs_dir(), id).or_else(|| open(&cache_dir(), id))
}

/// Keep what is streamed, so that the song plays instantly next time.
pub fn keep(id: &str, s: &mut Stream) {
    if cache_limit() > 0 {
        match Disk::create(&cache_dir(), id) {
            Ok(d) => s.disk = Some(Arc::new(d)),
            Err(e) => eprintln!("song cache: {e}"),
        }
    }
}

/// Unfinished files of a daemon that is no longer running.
pub fn clean_up() {
    for d in [songs_dir(), cache_dir()] {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|x| x == "part") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    prune();
}

// ---------------------------------------------------------------- cache

fn limit_file() -> PathBuf {
    config_dir().join("cache_mb")
}

/// In MB.
pub fn cache_limit() -> u64 {
    fs::read_to_string(limit_file()).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(DEFAULT_CACHE_MB)
}

pub fn set_cache_limit(mb: u64) -> Result<(), String> {
    private_dir(&config_dir()).and_then(|_| private_write(&limit_file(), mb.to_string().as_bytes())).map_err(|e| e.to_string())?;
    prune();
    Ok(())
}

/// Audio files with size and last use.
fn audio(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    files
        .filter(|e| e.path().extension().is_some_and(|x| x == "m4a" || x == "webm"))
        .filter_map(|e| e.metadata().ok().map(|m| (e.path(), m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH))))
        .collect()
}

/// Number of songs and bytes, for the cache and the downloads.
pub fn usage() -> [(usize, u64); 2] {
    [cache_dir(), songs_dir()].map(|d| audio(&d)).map(|a| (a.len(), a.iter().map(|f| f.1).sum()))
}

/// Drop the songs not played for longest until the cache fits its limit.
pub fn prune() {
    let mut all = audio(&cache_dir());
    all.sort_by_key(|f| std::cmp::Reverse(f.2));
    let (mut sum, max) = (0, cache_limit() << 20);
    for (p, size, _) in all {
        sum += size;
        if sum > max {
            delete(&p);
        }
    }
}

pub fn clear_cache() {
    audio(&cache_dir()).iter().for_each(|f| delete(&f.0));
}

fn delete(audio: &Path) {
    for x in ["json", "lyrics", "color", "m4a", "webm"] {
        let _ = fs::remove_file(audio.with_extension(x));
    }
}

// ---------------------------------------------------------------- downloads

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct List {
    pub item: Item,
    pub songs: Vec<Item>,
}

/// What the user wants to keep. Written by the daemon only.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Index {
    pub songs: Vec<Item>,
    pub lists: Vec<List>,
}

impl Index {
    fn path() -> PathBuf {
        data_dir().join("downloads.json")
    }

    pub fn load() -> Self {
        fs::read(Self::path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let r = private_dir(&data_dir()).and_then(|_| private_write(&Self::path(), &serde_json::to_vec(self)?));
        r.map_err(|e| format!("could not save the list of downloads: {e}"))
    }

    pub fn wants(&self, id: &str) -> bool {
        self.songs.iter().chain(self.lists.iter().flat_map(|l| &l.songs)).any(|s| s.id == id)
    }

    /// Wanted songs that are not here yet, each once.
    pub fn missing(&self) -> Vec<Item> {
        let mut seen = HashSet::new();
        let all = self.songs.iter().chain(self.lists.iter().flat_map(|l| &l.songs));
        all.filter(|s| seen.insert(s.id.clone()) && !downloaded(&s.id)).cloned().collect()
    }

    /// Add songs, as part of `list` if given. A list downloaded before is brought up to date.
    pub fn add(&mut self, list: Option<Item>, songs: Vec<Item>) {
        match list {
            Some(item) => {
                let old = self.lists.iter().position(|l| l.item.id == item.id);
                let new = List { item, songs };
                match old {
                    Some(i) => {
                        let was = std::mem::replace(&mut self.lists[i], new);
                        self.sweep(&was.songs);
                    }
                    None => self.lists.push(new),
                }
            }
            None => {
                for s in songs {
                    if self.songs.iter().all(|x| x.id != s.id) {
                        self.songs.push(s);
                    }
                }
            }
        }
    }

    /// Returns whether the item was listed.
    pub fn remove(&mut self, id: &str) -> bool {
        let gone = if let Some(i) = self.lists.iter().position(|l| l.item.id == id) {
            self.lists.remove(i).songs
        } else if let Some(i) = self.songs.iter().position(|s| s.id == id) {
            vec![self.songs.remove(i)]
        } else {
            return false;
        };
        self.sweep(&gone);
        true
    }

    /// Delete the files of those songs that nothing refers to any more.
    fn sweep(&self, songs: &[Item]) {
        for s in songs.iter().filter(|s| !self.wants(&s.id)) {
            discard(&s.id);
        }
    }
}

pub fn discard(id: &str) {
    delete(&songs_dir().join(format!("{}.m4a", safe(id))));
}

pub fn downloaded(id: &str) -> bool {
    songs_dir().join(safe(id)).with_extension("json").is_file()
}

/// Ids of all downloaded songs, albums and playlists.
pub fn marks() -> HashSet<String> {
    let songs = audio(&songs_dir()).into_iter().filter_map(|f| Some(f.0.file_stem()?.to_str()?.to_string()));
    songs.chain(Index::load().lists.into_iter().map(|l| l.item.id)).collect()
}

/// Browse the downloads: everything for an empty id, else one album or playlist.
pub fn page(id: &str) -> Option<Page> {
    let mut x = Index::load();
    if !id.is_empty() {
        let l = x.lists.into_iter().find(|l| l.item.id == id)?;
        return Some(Page { title: l.item.title, items: l.songs, ..Default::default() });
    }
    let mut items: Vec<Item> = x.lists.into_iter().map(|l| l.item).collect();
    if !items.is_empty() && !x.songs.is_empty() {
        items.push(Item::header("Songs"));
    }
    items.append(&mut x.songs);
    Some(Page { items, ..Default::default() })
}

pub fn lyrics(id: &str) -> Option<Lyrics> {
    serde_json::from_slice(&fs::read(songs_dir().join(safe(id)).with_extension("lyrics")).ok()?).ok()
}

/// Cover color saved with a download.
pub fn cover(id: &str) -> Option<(u8, u8, u8)> {
    serde_json::from_slice(&fs::read(songs_dir().join(safe(id)).with_extension("color")).ok()?).ok()
}

/// Fetch one song into the downloads. `None` means cancelled.
pub fn download(yt: &Ytm, t: &Item, job: &Job, stop: &AtomicBool) -> Option<Result<(), String>> {
    let dir = songs_dir();
    if !downloaded(&t.id) {
        if let Err(e) = private_dir(&dir) {
            return Some(Err(e.to_string()));
        }
        if !adopt(&cache_dir(), &dir, &t.id) {
            let mut s = match job.run(&t.id)? {
                Ok(s) => s,
                Err(e) => return Some(Err(e)),
            };
            match Disk::create(&dir, &t.id) {
                Ok(d) => s.disk = Some(Arc::new(d)),
                Err(e) => return Some(Err(e.to_string())),
            }
            if let Err(e) = decode::fetch_all(&s, stop) {
                return if stop.load(Relaxed) { None } else { Some(Err(e)) };
            }
            if s.disk.as_ref().is_some_and(|d| d.complete().is_none()) {
                return Some(Err("could not write the file".into()));
            }
        }
    }
    // The words should be there offline too.
    let dest = dir.join(safe(&t.id)).with_extension("lyrics");
    if !dest.is_file() {
        let dur = open(&dir, &t.id).map_or(t.dur, |s| s.dur);
        if let Some(l) = lyrics::automatic(yt, &Item { dur, ..t.clone() }) {
            let _ = serde_json::to_vec(&l).map(|d| private_write(&dest, &d));
        }
    }
    let dest = dest.with_extension("color");
    if !dest.is_file()
        && let Some(c) = crate::theme::cover(&t.id)
    {
        let _ = serde_json::to_vec(&c).map(|d| private_write(&dest, &d));
    }
    Some(Ok(()))
}

/// Move a cached song to the downloads.
fn adopt(from: &Path, to: &Path, id: &str) -> bool {
    let (a, b) = (from.join(safe(id)), to.join(safe(id)));
    let Some(ext) = fs::read(a.with_extension("json")).ok().and_then(|d| serde_json::from_slice::<Meta>(&d).ok()).map(|m| m.ext()) else { return false };
    // The description goes last: it is what marks the song as present.
    for x in [ext, "json"] {
        let (a, b) = (a.with_extension(x), b.with_extension(x));
        if fs::rename(&a, &b).is_err() {
            // Different file systems.
            let tmp = b.with_extension("part");
            if fs::copy(&a, &tmp).and_then(|_| fs::rename(&tmp, &b)).is_err() {
                return false;
            }
            let _ = fs::remove_file(a);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream() -> Stream {
        Stream { url: String::new(), user_agent: String::new(), dur: 9, quality: "aac 256k".into(), expires: Instant::now(), ready: Instant::now(), native: true, disk: None }
    }

    #[test]
    fn fills_in_any_order_then_moves() {
        let base = std::env::temp_dir().join(format!("musex-test-{}", std::process::id()));
        let (cache, songs) = (base.join("cache"), base.join("songs"));
        let d = Disk::create(&cache, "a/../b").unwrap();
        d.write(6, b"ghij", 10, &stream()).unwrap();
        assert!(d.read(0, 4).is_none() && d.complete().is_none() && open(&cache, "ab").is_none());
        assert_eq!(d.read(7, 99).unwrap(), (b"hij".to_vec(), 10));
        d.write(0, b"abcd", 10, &stream()).unwrap();
        assert!(d.read(2, 6).is_none());
        d.write(3, b"defg", 10, &stream()).unwrap();
        assert_eq!(d.read(0, 10).unwrap().0, b"abcdefghij");
        private_dir(&songs).unwrap();
        assert!(adopt(&cache, &songs, "ab") && !adopt(&cache, &songs, "ab"));
        let s = open(&songs, "ab").unwrap();
        assert_eq!((s.dur, s.native, s.disk.unwrap().read(1, 2).unwrap().0), (9, true, b"bc".to_vec()));
        // An abandoned file leaves nothing behind.
        drop(Disk::create(&cache, "x").unwrap());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
        fs::remove_dir_all(base).unwrap();
    }
}
