//! Lyrics, preferring line-synced ones: the timings YouTube Music serves its mobile app,
//! then community databases searched by title, artist and length, then plain text.
use crate::model::*;
use crate::ytm::Ytm;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    /// Start time in ms and text. Times are all zero when `synced` is false.
    pub lines: Vec<(u64, String)>,
    pub synced: bool,
    pub source: String,
    /// Correction in ms; positive shows lines later.
    #[serde(skip)]
    pub offset: i64,
}

impl Lyrics {
    /// Index of the line being sung.
    pub fn at(&self, ms: u64) -> Option<usize> {
        if !self.synced {
            return None;
        }
        self.lines.partition_point(|l| self.shift(l.0) <= ms).checked_sub(1)
    }

    /// Playback position at which line `i` starts.
    pub fn start(&self, i: usize) -> Option<u64> {
        self.lines.get(i).filter(|_| self.synced).map(|l| self.shift(l.0))
    }

    fn shift(&self, ms: u64) -> u64 {
        ms.saturating_add_signed(self.offset)
    }

    fn plain(text: &str, source: &str) -> Self {
        Lyrics { lines: text.lines().map(|l| (0, l.trim().to_string())).collect(), synced: false, source: source.into(), offset: 0 }
    }
}

/// A user's correction for one song: other lyrics, a timing shift, or both.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    offset: i64,
    lyrics: Option<Lyrics>,
}

fn saved_path(id: &str) -> std::path::PathBuf {
    state_dir().join("lyrics").join(format!("{}.json", crate::store::safe(id)))
}

fn saved(id: &str) -> Saved {
    std::fs::read(saved_path(id)).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

fn store(id: &str, s: &Saved) -> Result<(), String> {
    let p = saved_path(id);
    let r = if s.lyrics.is_none() && s.offset == 0 {
        std::fs::remove_file(&p).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
    } else {
        private_dir(p.parent().unwrap()).and_then(|_| private_write(&p, &serde_json::to_vec(s)?))
    };
    r.map_err(|e| format!("could not save lyrics: {e}"))
}

/// Remember chosen lyrics for a song; `None` returns to the automatic choice.
pub fn choose(id: &str, lyrics: Option<Lyrics>) -> Result<(), String> {
    store(id, &Saved { offset: 0, lyrics })
}

pub fn set_offset(id: &str, offset: i64) -> Result<(), String> {
    store(id, &Saved { offset, ..saved(id) })
}

pub fn fetch(yt: &Ytm, t: &Item) -> Option<Lyrics> {
    let s = saved(&t.id);
    let mut l = s.lyrics.or_else(|| crate::store::lyrics(&t.id)).or_else(|| automatic(yt, t))?;
    l.offset = s.offset;
    Some(l)
}

pub fn automatic(yt: &Ytm, t: &Item) -> Option<Lyrics> {
    let native = yt.lyrics(&t.id).ok().flatten();
    if native.as_ref().is_some_and(|l| l.synced) {
        return native;
    }
    let names = names(&t.title, &t.sub);
    let mut plain = None;
    // Ordered by quality; the next one is only asked if the previous had nothing synced.
    for source in [lrclib, netease] {
        for (title, artist) in &names {
            let mut hits: Vec<Found> = source(yt, title, artist).unwrap_or_default().into_iter().filter(|f| f.is(title, artist)).collect();
            hits.sort_by_key(|f| f.dur.abs_diff(t.dur));
            // Timings only fit the same recording, so lengths have to agree.
            for f in hits.iter().filter(|f| f.synced && f.dur.abs_diff(t.dur) <= 3).take(3) {
                if let Some(l) = f.load(yt).ok().filter(|l| l.synced) {
                    return Some(l);
                }
            }
            if plain.is_none() && native.is_none() {
                plain = text_of(yt, &hits);
            }
        }
    }
    if native.is_some() || plain.is_some() {
        return native.or(plain);
    }
    if let Some(text) = names.iter().find_map(|(title, artist)| lyrics_ovh(yt, title, artist)) {
        return Some(Lyrics::plain(&text, "lyrics.ovh"));
    }
    // Last resort: artist names are often spelled in another script. The same title with
    // the same length is still good evidence.
    let title = &names[0].0;
    let hits: Vec<Found> = [lrclib, netease].iter().flat_map(|f| f(yt, title, "").unwrap_or_default()).filter(|f| f.is(title, "") && f.dur.abs_diff(t.dur) <= 1).collect();
    hits.iter().take(3).find_map(|f| f.load(yt).ok())
}

/// The words are right even when the timing belongs to another recording.
fn text_of(yt: &Ytm, hits: &[Found]) -> Option<Lyrics> {
    if let Some(f) = hits.iter().find(|f| !f.plain.is_empty()) {
        return Some(Lyrics::plain(&f.plain, f.source));
    }
    let l = hits.iter().take(2).find_map(|f| f.load(yt).ok())?;
    Some(Lyrics { synced: false, ..l })
}

fn lyrics_ovh(yt: &Ytm, title: &str, artist: &str) -> Option<String> {
    let enc = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let v = yt.get_json(&format!("https://api.lyrics.ovh/v1/{}/{}", enc(artist), enc(title)), &[]).ok()?;
    v["lyrics"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Search every source at once for the user to pick from, best matches first.
pub fn search(yt: &Ytm, query: &str, dur: u32) -> Vec<Found> {
    let mut all: Vec<Found> = std::thread::scope(|s| {
        let jobs = [lrclib, netease].map(|f| s.spawn(move || f(yt, query, "").unwrap_or_default()));
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    });
    all.sort_by_key(|f| (!f.synced, f.dur.abs_diff(dur)));
    all
}

/// Search text for a song, without the clutter video titles carry.
pub fn query(t: &Item) -> String {
    let (title, artist) = names(&t.title, &t.sub).pop().unwrap_or_default();
    format!("{title} {artist}").trim().to_string()
}

#[derive(Clone, Debug)]
pub struct Found {
    pub source: &'static str,
    pub title: String,
    pub artist: String,
    pub dur: u32,
    pub synced: bool,
    lrc: String,
    plain: String,
    /// Set when the text needs another request.
    netease: Option<u64>,
}

impl Found {
    pub fn load(&self, yt: &Ytm) -> Result<Lyrics, String> {
        let mut lrc = self.lrc.clone();
        if let Some(id) = self.netease {
            let v = yt.get_json("https://music.163.com/api/song/lyric", &[("id", &id.to_string()), ("lv", "1")])?;
            lrc = v["lrc"]["lyric"].as_str().unwrap_or("").into();
        }
        let mut lines = parse_lrc(&lrc);
        lines.retain(|l| !is_credit(&l.1));
        // Some entries stamp everything 0:00, or only hold a notice like "instrumental".
        if lines.iter().filter(|l| !l.1.is_empty()).count() >= 4 && lines.last().is_some_and(|l| l.0 > 0) {
            return Ok(Lyrics { lines, synced: true, source: self.source.into(), offset: 0 });
        }
        if self.plain.is_empty() { Err("no usable lyrics in that entry".into()) } else { Ok(Lyrics::plain(&self.plain, self.source)) }
    }

    /// Whether this is the song asked for and not merely a search hit.
    fn is(&self, title: &str, artist: &str) -> bool {
        let same = |a: &str, b: &str| {
            let (a, b) = (letters(a), letters(b));
            !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a))
        };
        let mine = letters(&clean(&self.title));
        // Uploads are often filed as "Artist - Title", or with the two swapped.
        let title_ok = mine == letters(title) || self.title.split(['-', '–', '—', '「', '」', '|']).any(|p| letters(&clean(p)) == letters(title));
        title_ok && (artist.is_empty() || same(&self.artist, artist) || same(&self.title, artist))
    }
}

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Drop bracketed additions: "(feat. X)", "[Official Video]", "(2011 Remaster)", ...
/// Those that change the recording, such as "(Live)", are told apart by song length.
fn clean(title: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0u32);
    for c in title.chars() {
        match c {
            '(' | '[' | '【' | '（' => depth += 1,
            ')' | ']' | '】' | '）' => depth = depth.saturating_sub(1),
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let low = out.to_ascii_lowercase();
    let cut = [" feat. ", " ft. ", " feat ", " ft ", " official "].iter().filter_map(|m| low.find(m)).min().unwrap_or(out.len());
    let out = out[..cut].trim().to_string();
    // The title may consist of nothing but brackets.
    if out.is_empty() { title.trim().to_string() } else { out }
}

/// Title and artist guesses, the song's own metadata first.
fn names(title: &str, artist: &str) -> Vec<(String, String)> {
    let first = artist.split([',', '&']).next().unwrap_or("").trim();
    let first = first.trim_end_matches(" - Topic").trim_end_matches("VEVO");
    let mut v = vec![(clean(title), first.to_string())];
    // Plain videos say "Artist - Title" and list the uploader as artist.
    if let Some((a, t)) = title.split_once(" - ") {
        v.push((clean(t), clean(a)));
    }
    v
}

/// NetEase puts "lyricist: X" style lines at the start.
fn is_credit(s: &str) -> bool {
    let head = s.split([':', '：']).next().unwrap_or("").trim();
    head.len() < s.len() && ["作词", "作曲", "编曲", "制作人", "混音", "母带", "录音", "监制", "出品", "吉他", "贝斯", "鼓", "和声", "发行"].iter().any(|k| head.starts_with(k))
}

fn lrclib(yt: &Ytm, title: &str, artist: &str) -> Result<Vec<Found>, String> {
    let url = "https://lrclib.net/api/search";
    let all = format!("{title} {artist}");
    let mut v = if artist.is_empty() { Value::Null } else { yt.get_json(url, &[("track_name", title), ("artist_name", artist)])? };
    if v.as_array().is_none_or(|a| a.is_empty()) {
        v = yt.get_json(url, &[("q", all.trim())])?;
    }
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let found = |h: &Value| Found {
        source: "LRCLIB",
        title: text(&h["trackName"]),
        artist: text(&h["artistName"]),
        dur: h["duration"].as_f64().unwrap_or(0.0).round() as u32,
        synced: h["syncedLyrics"].as_str().is_some_and(|s| !s.is_empty()),
        lrc: text(&h["syncedLyrics"]),
        plain: text(&h["plainLyrics"]),
        netease: None,
    };
    Ok(v.as_array().map(|a| a.iter().map(found).filter(|f| f.synced || !f.plain.is_empty()).collect()).unwrap_or_default())
}

fn netease(yt: &Ytm, title: &str, artist: &str) -> Result<Vec<Found>, String> {
    let q = format!("{title} {artist}");
    let v = yt.get_json("https://music.163.com/api/search/get", &[("type", "1"), ("limit", "15"), ("s", q.trim())])?;
    let found = |h: &Value| {
        Some(Found {
            source: "NetEase",
            title: h["name"].as_str()?.into(),
            artist: h["artists"].as_array()?.iter().filter_map(|a| a["name"].as_str()).collect::<Vec<_>>().join(", "),
            dur: (h["duration"].as_u64()? / 1000) as u32,
            // Known only after loading, but nearly always the case.
            synced: true,
            lrc: String::new(),
            plain: String::new(),
            netease: Some(h["id"].as_u64()?),
        })
    };
    Ok(v["result"]["songs"].as_array().map(|a| a.iter().filter_map(found).collect()).unwrap_or_default())
}

fn parse_lrc(s: &str) -> Vec<(u64, String)> {
    let mut out = vec![];
    for line in s.lines() {
        let mut rest = line.trim();
        let mut stamps = vec![];
        while let Some((tag, r)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some((m, s)) = tag.split_once(':')
                && let (Ok(m), Ok(s)) = (m.parse::<u64>(), s.parse::<f64>())
            {
                stamps.push(m * 60_000 + (s * 1000.0) as u64);
            }
            rest = r.trim_start();
        }
        // Drop per-word <mm:ss.xx> stamps.
        let mut text = String::new();
        let mut depth = false;
        for c in rest.chars() {
            match c {
                '<' => depth = true,
                '>' if depth => depth = false,
                c if !depth => text.push(c),
                _ => {}
            }
        }
        out.extend(stamps.into_iter().map(|t| (t, text.trim().to_string())));
    }
    out.sort_by_key(|l| l.0);
    out
}

/// Parse the mobile client's lyrics page.
pub fn parse_native(v: &Value) -> Option<Lyrics> {
    use crate::ytm::{find, text};
    if let Some(d) = find(v, "timedLyricsModel").and_then(|m| find(m, "lyricsData")) {
        let raw = d["timedLyricsData"].as_array()?;
        let ms = |l: &Value| l["cueRange"]["startTimeMilliseconds"].as_str()?.parse::<u64>().ok();
        return Some(Lyrics {
            synced: raw.iter().all(|l| ms(l).is_some()),
            lines: raw.iter().map(|l| (ms(l).unwrap_or(0), l["lyricLine"].as_str().unwrap_or("").to_string())).collect(),
            offset: 0,
            source: d["sourceMessage"].as_str().unwrap_or("YouTube Music").trim_start_matches("Source: ").into(),
        });
    }
    let d = find(v, "musicDescriptionShelfRenderer")?;
    Some(Lyrics::plain(&text(&d["description"]), text(&d["footer"]).trim_start_matches("Source: ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc() {
        let l = Lyrics { lines: parse_lrc("[ar:X]\n[00:10.50] <00:10.50> two <00:11> words\n[00:01.00][01:00.00]chorus"), synced: true, source: "".into(), offset: 0 };
        assert_eq!(l.lines, vec![(1000, "chorus".into()), (10500, "two  words".into()), (60000, "chorus".into())]);
        assert_eq!((l.at(0), l.at(1000), l.at(10499), l.at(99999)), (None, Some(0), Some(0), Some(2)));
    }

    #[test]
    fn offset_shifts_lines() {
        let l = Lyrics { lines: vec![(1000, "a".into()), (5000, "b".into())], synced: true, offset: -500, ..Default::default() };
        assert_eq!((l.at(499), l.at(500), l.at(4500), l.start(1)), (None, Some(0), Some(1), Some(4500)));
    }

    #[test]
    fn titles() {
        assert_eq!(clean("Get Lucky (Radio Edit) [feat. X]"), "Get Lucky");
        assert_eq!(clean("Song ft. Someone"), "Song");
        assert_eq!(clean("(Untitled)"), "(Untitled)");
        assert_eq!(names("Daft Punk - Instant Crush (Video)", "BBC, X")[1], ("Instant Crush".into(), "Daft Punk".into()));
        let f = |t: &str, a: &str| Found { source: "", title: t.into(), artist: a.into(), dur: 0, synced: true, lrc: String::new(), plain: String::new(), netease: None };
        assert!(f("Daft Punk - Instant Crush ft. Julian Casablancas", "Daft Punk").is("Instant Crush", "Daft Punk"));
        assert!(f("YOASOBI「アイドル」 Official Music Video", "YOASOBI").is("アイドル", "YOASOBI"));
        assert!(!f("Instant Crush", "Cover Band").is("Instant Crush", "Daft Punk"));
        assert!(!f("Crush", "Daft Punk").is("Instant Crush", "Daft Punk"));
    }

    #[test]
    #[ignore]
    fn live_sources() {
        let yt = Ytm::with_auth(None);
        std::thread::scope(|s| {
            s.spawn(|| assert!(lyrics_ovh(&yt, "Instant Crush", "Daft Punk").unwrap().len() > 200));
            for (source, title, artist, dur) in [(lrclib as fn(&Ytm, &str, &str) -> _, "Instant Crush", "Daft Punk", 338u32), (netease, "Instant Crush", "Daft Punk", 338), (netease, "アイドル", "YOASOBI", 213)] {
                let yt = &yt;
                s.spawn(move || {
                    let hits: Vec<Found> = source(yt, title, artist).unwrap();
                    let f = hits.iter().find(|f| f.is(title, artist) && f.dur.abs_diff(dur) <= 3).unwrap_or_else(|| panic!("{hits:?}"));
                    let l = f.load(yt).unwrap();
                    eprintln!("{} {title}: {} lines, starts {:?}", f.source, l.lines.len(), &l.lines[..3]);
                    assert!(l.synced && l.lines.len() > 20);
                });
            }
        });
    }

    /// Songs whose lyrics YouTube lacks must still get some.
    #[test]
    #[ignore]
    fn live_fallback() {
        let yt = Ytm::with_auth(None);
        std::thread::scope(|s| {
            // An id without YouTube lyrics, so only the title, artist and length count.
            for (title, artist, dur) in [("Daft Punk - Instant Crush (Official Video)", "Some Uploader", 338), ("Instant Crush", "Daft Punk", 100), ("夜に駆ける", "YOASOBI", 261), ("qzxv no such song", "nobody at all", 100)] {
                let yt = &yt;
                s.spawn(move || {
                    let t = Item { id: "xxxxxxxxxxx".into(), title: title.into(), sub: artist.into(), dur, ..Default::default() };
                    let l = automatic(yt, &t);
                    eprintln!("{title} [{dur}s]: {:?}", l.as_ref().map(|l| (&l.source, l.synced, l.lines.len())));
                    // The wrong length still yields the words, but no timing.
                    assert_eq!(l.map(|l| l.synced), if title.starts_with('q') { None } else { Some(dur != 100) });
                });
            }
        });
    }
}
