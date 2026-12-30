//! Compressed audio to 16-bit stereo PCM.
//!
//! AAC streams, which YouTube Music offers for practically everything (256k with Premium),
//! are downloaded and decoded in-process. Anything else goes through an ffmpeg process,
//! which works for every format but costs about 60 MB of memory while it runs.
use crate::resolve::Stream;
use std::io::{self, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use symphonia::core::audio::sample::Sample;
use symphonia::core::codecs::audio::AudioDecoder;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, TrackType};
use symphonia::core::io::{MediaSourceStream, ReadOnlySource};

/// Nominal output rate; YouTube's AAC always uses it.
pub const RATE: usize = 44_100;
pub const FRAME: usize = 4;

/// Enough for the headers and segment index of anything up to about ten hours.
const HEAD: u64 = 64 << 10;
/// About half a minute of audio. Two of these are read ahead, which rides out short outages.
/// YouTube throttles plain downloads to a trickle but serves ranges at full speed.
pub const PART: u64 = 512 << 10;

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .max_idle_connections(1)
        .build()
        .into()
});

pub enum Decoder {
    Native(Box<Native>),
    Ffmpeg { pcm: ChildStdout, errors: Arc<Mutex<Option<String>>> },
}

pub type ChildSlot = Mutex<Option<Child>>;

impl Decoder {
    pub fn open(s: &Stream, at_ms: u64, stop: &Arc<AtomicBool>, slot: &ChildSlot) -> Result<Self, String> {
        if s.native {
            match Native::open(s, at_ms, stop) {
                Ok(n) => return Ok(Decoder::Native(Box::new(n))),
                Err(Fail::Network(e)) => return Err(e),
                Err(_) if stop.load(Relaxed) => return Err("stopped".into()),
                Err(Fail::Format(e)) => eprintln!("falling back to ffmpeg: {e}"),
            }
        }
        ffmpeg(s, at_ms, stop, slot)
    }

    pub fn rate(&self) -> usize {
        match self {
            Decoder::Native(n) => n.rate,
            Decoder::Ffmpeg { .. } => RATE,
        }
    }

    /// Replace `out` with the next ~50 ms. Leaves it empty at the end of the stream.
    pub fn fill(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        out.clear();
        let want = self.rate() / 20 * FRAME;
        match self {
            Decoder::Native(n) => n.fill(out, want),
            Decoder::Ffmpeg { pcm, errors } => {
                pcm.take(want as u64).read_to_end(out).map_err(|e| e.to_string())?;
                out.truncate(out.len() / FRAME * FRAME);
                match errors.lock().unwrap().take() {
                    Some(e) if out.is_empty() => Err(e),
                    _ => Ok(()),
                }
            }
        }
    }
}

// ---------------------------------------------------------------- native

enum Fail {
    Network(String),
    Format(String),
}

pub struct Native {
    format: Box<dyn FormatReader>,
    codec: Box<dyn AudioDecoder>,
    track: u32,
    rate: usize,
    /// Frames between the start of the segment and the requested position.
    skip: usize,
    pcm: Vec<i16>,
}

impl Native {
    fn open(s: &Stream, at_ms: u64, stop: &Arc<AtomicBool>) -> Result<Self, Fail> {
        let bad = |e: &str| Fail::Format(e.to_string());
        let (head, total) = get(s, 0, HEAD, stop).map_err(Fail::Network)?;
        let idx = Index::parse(&head).ok_or_else(|| bad("no segment index"))?;
        let (offset, start_ms) = idx.locate(at_ms);

        let mut first = head[..idx.init].to_vec();
        let mut next = offset;
        if offset < head.len() as u64 {
            first.extend_from_slice(&head[offset as usize..]);
            next = head.len() as u64;
        }
        let (tx, rx) = sync_channel(1);
        let (src, stop2) = (s.clone(), stop.clone());
        std::thread::spawn(move || {
            while next < total && !stop2.load(Relaxed) {
                let r = get(&src, next, PART, &stop2).map(|r| r.0);
                next += r.as_ref().map_or(0, |d| d.len() as u64);
                let failed = r.is_err();
                if tx.send(r).is_err() || failed {
                    return;
                }
            }
        });
        let reader = Parts { cur: first, at: 0, rx: Mutex::new(rx), stop: stop.clone() };
        let mss = MediaSourceStream::new(Box::new(ReadOnlySource::new(reader)), Default::default());
        let format = symphonia::default::get_probe()
            .probe(Hint::new().with_extension("m4a"), mss, Default::default(), Default::default())
            .map_err(|e| bad(&e.to_string()))?;
        let t = format.default_track(TrackType::Audio).ok_or_else(|| bad("no audio track"))?;
        let params = t.codec_params.as_ref().and_then(|p| p.audio()).ok_or_else(|| bad("no codec parameters"))?;
        let rate = params.sample_rate.map_or(RATE, |r| r as usize);
        let codec = symphonia::default::get_codecs().make_audio_decoder(params, &Default::default()).map_err(|e| bad(&e.to_string()))?;
        Ok(Native { track: t.id, rate, codec, format, skip: at_ms.saturating_sub(start_ms) as usize * rate / 1000, pcm: vec![] })
    }

    fn fill(&mut self, out: &mut Vec<u8>, want: usize) -> Result<(), String> {
        while out.len() < want {
            let p = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(Error::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                // Play what is decoded already; the error comes up again on the next call.
                Err(_) if !out.is_empty() => break,
                Err(e) => return Err(e.to_string()),
            };
            if p.track_id != self.track {
                continue;
            }
            let buf = match self.codec.decode(&p) {
                Ok(b) => b,
                Err(Error::DecodeError(_)) => continue,
                Err(e) => return Err(e.to_string()),
            };
            let ch = buf.num_planes().max(1);
            self.pcm.resize(buf.samples_interleaved(), i16::MID);
            buf.copy_to_slice_interleaved(&mut self.pcm);
            let drop = self.skip.min(self.pcm.len() / ch);
            self.skip -= drop;
            for f in self.pcm.chunks_exact(ch).skip(drop) {
                out.extend_from_slice(&f[0].to_le_bytes());
                out.extend_from_slice(&f[1.min(ch - 1)].to_le_bytes());
            }
        }
        Ok(())
    }
}

/// Read a byte range from disk or else the network. Also returns the total size.
pub fn get(s: &Stream, from: u64, len: u64, stop: &AtomicBool) -> Result<(Vec<u8>, u64), String> {
    if let Some(r) = s.disk.as_ref().and_then(|d| d.read(from, len)) {
        return Ok(r);
    }
    if s.url.is_empty() {
        return Err("the saved file is damaged".into());
    }
    let r = fetch(s, from, len, stop)?;
    if let Some(d) = &s.disk
        && let Err(e) = d.write(from, &r.0, r.1, s)
    {
        eprintln!("saving song: {e}");
    }
    Ok(r)
}

/// Have the whole song on disk.
pub fn fetch_all(s: &Stream, stop: &AtomicBool) -> Result<(), String> {
    let (mut at, mut total) = (0, 1);
    while at < total {
        if stop.load(Relaxed) {
            return Err("stopped".into());
        }
        let r = get(s, at, 4 * PART, stop)?;
        (at, total) = (at + r.0.len() as u64, r.1);
    }
    Ok(())
}

/// Fetch a byte range, retrying through short outages.
fn fetch(s: &Stream, from: u64, len: u64, stop: &AtomicBool) -> Result<(Vec<u8>, u64), String> {
    let mut wait = 250;
    loop {
        let err = match try_get(s, from, len) {
            Ok(r) => return Ok(r),
            // Often usable earlier than announced, so keep trying instead of just waiting.
            Err((true, _)) if Instant::now() < s.ready + Duration::from_secs(3) => {
                if stop.load(Relaxed) {
                    return Err("stopped".into());
                }
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
            // The URL expired or was refused; the caller has to get a new one.
            Err((true, e)) => return Err(e),
            Err((false, e)) => e,
        };
        if wait > 8000 {
            return Err(err);
        }
        for _ in 0..wait / 125 {
            if stop.load(Relaxed) {
                return Err("stopped".into());
            }
            std::thread::sleep(Duration::from_millis(125));
        }
        wait *= 2;
    }
}

/// The error flag says whether retrying the same URL is pointless.
fn try_get(s: &Stream, from: u64, len: u64) -> Result<(Vec<u8>, u64), (bool, String)> {
    let soft = |e: ureq::Error| (false, format!("network: {e}"));
    let mut r = AGENT
        .get(&s.url)
        .header("User-Agent", &s.user_agent)
        .header("Accept-Encoding", "identity")
        .header("Range", format!("bytes={from}-{}", from + len - 1))
        .call()
        .map_err(soft)?;
    let status = r.status().as_u16();
    if status != 206 {
        return Err(((400..500).contains(&status), format!("stream refused (HTTP {status})")));
    }
    let total = r
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse().ok())
        .ok_or((true, "stream has no known size".to_string()))?;
    let data = r.body_mut().with_config().limit(len + 1).read_to_vec().map_err(soft)?;
    if data.is_empty() {
        return Err((false, "empty response".into()));
    }
    Ok((data, total))
}

/// Presents downloaded parts as one continuous stream.
struct Parts {
    cur: Vec<u8>,
    at: usize,
    /// The mutex is never contended; symphonia requires sources to be `Sync`.
    rx: Mutex<Receiver<Result<Vec<u8>, String>>>,
    stop: Arc<AtomicBool>,
}

impl Read for Parts {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.cur.len() {
            if self.stop.load(Relaxed) {
                return Ok(0);
            }
            match self.rx.get_mut().unwrap().recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(d)) => (self.cur, self.at) = (d, 0),
                Ok(Err(e)) => return Err(io::Error::other(e)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
        let n = out.len().min(self.cur.len() - self.at);
        out[..n].copy_from_slice(&self.cur[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Segment index (`sidx`) of a fragmented MP4: where in the file each time range starts.
struct Index {
    /// Length of the codec setup at the start of the file.
    init: usize,
    /// Start in ms, byte offset.
    segments: Vec<(u64, u64)>,
}

impl Index {
    fn parse(d: &[u8]) -> Option<Self> {
        let u32_at = |p: usize| Some(u32::from_be_bytes(d.get(p..p + 4)?.try_into().ok()?));
        let u64_at = |p: usize| Some(u64::from_be_bytes(d.get(p..p + 8)?.try_into().ok()?));
        let (mut p, mut init) = (0usize, 0);
        loop {
            let size = u32_at(p)? as usize;
            let end = p.checked_add(size).filter(|_| size >= 8)?;
            match d.get(p + 4..p + 8)? {
                b"moov" => init = end,
                b"sidx" if init > 0 => {
                    let wide = *d.get(p + 8)? != 0;
                    let scale = u32_at(p + 16)? as u64;
                    let (first, mut q) = if wide { (u64_at(p + 28)?, p + 36) } else { (u32_at(p + 24)? as u64, p + 28) };
                    let count = u32_at(q)? & 0xffff;
                    q += 4;
                    let (mut time, mut at) = (0u64, end as u64 + first);
                    let mut segments = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        segments.push((time * 1000 / scale.max(1), at));
                        at += (u32_at(q)? & 0x7fff_ffff) as u64;
                        time += u32_at(q + 4)? as u64;
                        q += 12;
                    }
                    return (!segments.is_empty() && scale > 0).then_some(Index { init, segments });
                }
                _ => {}
            }
            p = end;
        }
    }

    /// Byte offset and start time of the segment containing `ms`.
    fn locate(&self, ms: u64) -> (u64, u64) {
        let i = self.segments.partition_point(|s| s.0 <= ms).max(1) - 1;
        (self.segments[i].1, self.segments[i].0)
    }
}

// ---------------------------------------------------------------- ffmpeg

fn ffmpeg(s: &Stream, at_ms: u64, stop: &AtomicBool, slot: &ChildSlot) -> Result<Decoder, String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-threads", "1"]);
    let file = s.disk.as_ref().and_then(|d| d.complete());
    if file.is_none() {
        cmd.args(["-user_agent", &s.user_agent])
            .args(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_on_network_error", "1", "-reconnect_delay_max", "8"]);
    }
    cmd.args(["-ss", &format!("{:.3}", at_ms as f64 / 1000.0), "-i"])
        .arg(file.unwrap_or_else(|| (&s.url).into()))
        .args(["-vn", "-f", "s16le", "-ar", &RATE.to_string(), "-ac", "2", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    while Instant::now() < s.ready && !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut g = slot.lock().unwrap();
    if stop.load(Relaxed) {
        return Err("stopped".into());
    }
    let mut c = cmd.spawn().map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let (pcm, mut err) = (c.stdout.take().unwrap(), c.stderr.take().unwrap());
    *g = Some(c);
    let errors = Arc::new(Mutex::new(None));
    let first = errors.clone();
    std::thread::spawn(move || {
        // Keep draining so ffmpeg never blocks on a full pipe.
        let mut buf = [0u8; 1024];
        while let Ok(n @ 1..) = err.read(&mut buf) {
            let mut e = first.lock().unwrap();
            if e.is_none() {
                *e = String::from_utf8_lossy(&buf[..n]).lines().next().map(String::from);
            }
        }
    });
    Ok(Decoder::Ffmpeg { pcm, errors })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_index() {
        let mut d = vec![];
        d.extend(8u32.to_be_bytes());
        d.extend(b"ftyp");
        d.extend(12u32.to_be_bytes());
        d.extend(b"moov....");
        let refs = [(1000u32, 100u32), (2000, 100), (500, 50)];
        d.extend((32 + 12 * 3u32).to_be_bytes());
        d.extend(b"sidx");
        for v in [0u32, 1, 10, 0, 0, 3] {
            d.extend(v.to_be_bytes()); // version, id, timescale, earliest, first offset, count
        }
        for (size, dur) in refs {
            for v in [size, dur, 0] {
                d.extend(v.to_be_bytes());
            }
        }
        let i = Index::parse(&d).unwrap();
        let end = d.len() as u64;
        assert_eq!((i.init, i.locate(0), i.locate(9_999)), (20, (end, 0), (end, 0)));
        assert_eq!((i.locate(10_000), i.locate(99_000)), ((end + 1000, 10_000), (end + 3000, 20_000)));
        assert!(Index::parse(&d[..d.len() - 8]).is_none());
        assert!(Index::parse(&[0; 64]).is_none());
    }

    /// Decodes a real stream from several positions and checks it against ffmpeg's output.
    /// Needs `MUSEX_TEST_URL` (an itag 140 URL); run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn live_matches_ffmpeg() {
        let Ok(url) = std::env::var("MUSEX_TEST_URL") else { return eprintln!("MUSEX_TEST_URL not set, skipped") };
        let s = Stream { url, user_agent: "Mozilla/5.0".into(), dur: 0, quality: String::new(), expires: Instant::now(), ready: Instant::now(), native: true, disk: None };
        std::thread::scope(|sc| {
            for at in [0u64, 63_250, 150_000] {
                let s = &s;
                sc.spawn(move || {
                    let stop = Arc::new(AtomicBool::new(false));
                    let mono = |mut d: Decoder| {
                        let (mut pcm, mut buf) = (vec![], vec![]);
                        while pcm.len() < RATE * 3 {
                            d.fill(&mut buf).unwrap();
                            assert!(!buf.is_empty());
                            pcm.extend(buf.as_chunks::<4>().0.iter().map(|f| i16::from_le_bytes([f[0], f[1]]) as f64));
                        }
                        pcm
                    };
                    let a = Decoder::open(s, at, &stop, &ChildSlot::default()).unwrap();
                    assert!(matches!(a, Decoder::Native(_)));
                    let a = mono(a);
                    let slot = ChildSlot::default();
                    let b = mono(ffmpeg(s, at, &stop, &slot).unwrap());
                    let _ = slot.lock().unwrap().as_mut().unwrap().kill();
                    // Best correlation over a small offset; encoder delay may differ slightly.
                    let (n, base) = (RATE, RATE);
                    let dot = |x: &[f64], y: &[f64]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f64>();
                    let w = &a[base..base + n];
                    let best = (-3000i64..3000)
                        .map(|o| {
                            let v = &b[(base as i64 + o) as usize..][..n];
                            (dot(w, v) / (dot(w, w) * dot(v, v)).sqrt(), o)
                        })
                        .max_by(|x, y| x.0.total_cmp(&y.0))
                        .unwrap();
                    eprintln!("at {at} ms: correlation {:.4}, offset {} samples", best.0, best.1);
                    assert!(best.0 > 0.99, "{best:?}");
                });
            }
        });
    }
}
