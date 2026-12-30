//! Audio output: applies volume to decoded samples and hands them to PulseAudio/PipeWire.
//! Seeing the samples ourselves gives the visualizer exact data without capturing anything.
use crate::decode::{ChildSlot, Decoder, FRAME, RATE};
use crate::resolve::Stream;
use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const LATENCY_MS: u64 = 200;

const FFT: usize = 2048;
pub const BANDS: usize = 48;
const RING: usize = 16_384; // must hold LATENCY_MS + FFT samples

/// Settings that outlive individual tracks.
pub struct Output {
    volume: AtomicU32,
    paused: Mutex<bool>,
    wake: Condvar,
    pub tap: AtomicBool,
    /// Milliseconds of sound played since last reset; unlike the position, seeking does not affect it.
    pub heard: AtomicU64,
    /// Recent mono samples, how many were ever written, and when the last batch arrived.
    ring: Mutex<(Box<[f32; RING]>, usize, Instant)>,
}

impl Output {
    pub fn new(volume: u8) -> Arc<Self> {
        let o = Output {
            volume: AtomicU32::new(0),
            paused: Mutex::new(false),
            wake: Condvar::new(),
            tap: AtomicBool::new(false),
            heard: AtomicU64::new(0),
            ring: Mutex::new((Box::new([0.0; RING]), 0, Instant::now())),
        };
        o.set_volume(volume);
        Arc::new(o)
    }

    pub fn set_volume(&self, v: u8) {
        // Cubic, matching how loudness is perceived (and what PulseAudio sliders do).
        self.volume.store((v as f32 / 100.0).powi(3).to_bits(), Relaxed);
    }

    pub fn set_paused(&self, p: bool) {
        *self.paused.lock().unwrap() = p;
        self.wake.notify_all();
    }

    fn feed(&self, pcm: &[u8]) {
        let mut g = self.ring.lock().unwrap();
        let (ring, at, when) = &mut *g;
        *when = Instant::now();
        for f in pcm.as_chunks::<FRAME>().0 {
            let l = i16::from_le_bytes([f[0], f[1]]) as f32;
            let r = i16::from_le_bytes([f[2], f[3]]) as f32;
            ring[*at % RING] = (l + r) / 65536.0;
            *at += 1;
        }
    }

    /// Levels for what is audible right now, i.e. LATENCY_MS behind what was written.
    pub fn spectrum(&self) -> [f32; BANDS] {
        let mut re = [0f32; FFT];
        {
            let g = self.ring.lock().unwrap();
            // Samples arrive in batches; elapsed time keeps the window moving between them.
            let ahead = (g.2.elapsed().as_millis() as u64).min(LATENCY_MS);
            let end = g.1.saturating_sub((LATENCY_MS - ahead) as usize * RATE / 1000);
            let start = end.saturating_sub(FFT);
            for (i, x) in re.iter_mut().enumerate().take(end - start) {
                let hann = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos();
                *x = g.0[(start + i) % RING] * hann;
            }
        }
        bands(re)
    }

    /// Total samples tapped so far.
    pub fn written(&self) -> usize {
        self.ring.lock().unwrap().1
    }

    pub fn silence(&self) {
        self.ring.lock().unwrap().0.fill(0.0);
    }
}

fn bands(mut re: [f32; FFT]) -> [f32; BANDS] {
    let mut im = [0f32; FFT];
    fft(&mut re, &mut im);
    let hz = RATE as f32 / FFT as f32;
    let edge = |b: usize| 45.0 * (15_000f32 / 45.0).powf(b as f32 / BANDS as f32) / hz;
    std::array::from_fn(|b| {
        let lo = (edge(b) as usize).max(1);
        let hi = (edge(b + 1).ceil() as usize).clamp(lo + 1, FFT / 2);
        let peak = (lo..hi).map(|i| re[i] * re[i] + im[i] * im[i]).fold(0f32, f32::max).sqrt() / (FFT as f32 / 4.0);
        // Music falls off by roughly 3-4 dB per octave; tilt so treble is visible too.
        let db = 20.0 * peak.max(1e-7).log10() + 24.0 * b as f32 / BANDS as f32;
        ((db + 58.0) / 58.0 * 100.0).clamp(0.0, 100.0)
    })
}

/// In-place radix-2 FFT.
fn fft(re: &mut [f32; FFT], im: &mut [f32; FFT]) {
    let bits = FFT.trailing_zeros();
    for i in 0..FFT {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= FFT {
        let (ws, wc) = (-std::f32::consts::TAU / len as f32).sin_cos();
        for s in (0..FFT).step_by(len) {
            let (mut c, mut d) = (1f32, 0f32);
            for k in s..s + len / 2 {
                let m = k + len / 2;
                let (x, y) = (re[m] * c - im[m] * d, re[m] * d + im[m] * c);
                (re[m], im[m]) = (re[k] - x, im[k] - y);
                re[k] += x;
                im[k] += y;
                (c, d) = (c * wc - d * ws, c * ws + d * wc);
            }
        }
        len *= 2;
    }
}

pub enum Ended {
    /// Decoder reached the end of its input (possibly early, if the connection died).
    Eof { error: Option<String> },
    NoDevice(String),
}

/// One decoder run. Dropping it stops playback immediately.
pub struct Session {
    stop: Arc<AtomicBool>,
    child: Arc<ChildSlot>,
    pos: Arc<AtomicU64>,
    out: Arc<Output>,
}

impl Session {
    /// `started` fires when sound actually comes out, `ended` unless the session is dropped.
    pub fn start(out: &Arc<Output>, s: &Stream, at_ms: u64, started: impl FnOnce() + Send + 'static, ended: impl FnOnce(Ended) + Send + 'static) -> Self {
        let me = Session {
            stop: Default::default(),
            child: Default::default(),
            pos: Arc::new(AtomicU64::new(at_ms)),
            out: out.clone(),
        };
        let (stop, child, pos, out, s) = (me.stop.clone(), me.child.clone(), me.pos.clone(), out.clone(), s.clone());
        std::thread::spawn(move || {
            let end = play(&out, &s, at_ms, &stop, &child, &pos, started);
            if !stop.load(Relaxed) {
                ended(end);
            }
        });
        me
    }

    /// Audible position.
    pub fn pos_ms(&self) -> u64 {
        self.pos.load(Relaxed)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(c) = &mut *self.child.lock().unwrap() {
            let _ = c.kill();
        }
        // Take the lock so a thread about to wait cannot miss the wakeup.
        drop(self.out.paused.lock().unwrap());
        self.out.wake.notify_all();
    }
}

fn open_device(rate: usize) -> Result<Simple, String> {
    let spec = Spec { format: Format::S16le, channels: 2, rate: rate as u32 };
    let attr = BufferAttr {
        maxlength: u32::MAX,
        tlength: (rate * FRAME) as u32 / 1000 * LATENCY_MS as u32,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    };
    Simple::new(None, "MuseX", Direction::Playback, None, "Music", &spec, None, Some(&attr)).map_err(|e| format!("audio output: {}", e.to_string().unwrap_or_default()))
}

fn play(out: &Output, s: &Stream, at_ms: u64, stop: &Arc<AtomicBool>, slot: &ChildSlot, pos: &AtomicU64, started: impl FnOnce()) -> Ended {
    let mut dec = match Decoder::open(s, at_ms, stop, slot) {
        Ok(d) => d,
        Err(e) => return Ended::Eof { error: Some(e) },
    };
    let rate = dec.rate();
    let at = |frames: u64| at_ms + frames * 1000 / rate as u64;
    let mut dev: Option<Simple> = None;
    let mut started = Some(started);
    let mut buf = vec![];
    let mut frames = 0u64;
    let end = loop {
        {
            let mut p = out.paused.lock().unwrap();
            if *p && !stop.load(Relaxed) {
                // Release the device: an open stream keeps the sound server awake.
                if let Some(d) = dev.take() {
                    let _ = d.drain();
                }
                pos.store(at(frames), Relaxed);
                while *p && !stop.load(Relaxed) {
                    p = out.wake.wait(p).unwrap();
                }
            }
        }
        let filled = dec.fill(&mut buf);
        if stop.load(Relaxed) || buf.is_empty() {
            break Ended::Eof { error: filled.err() };
        }
        if out.tap.load(Relaxed) {
            out.feed(&buf);
        }
        let vol = f32::from_bits(out.volume.load(Relaxed));
        if vol < 1.0 {
            for s in buf.as_chunks_mut::<2>().0 {
                *s = ((i16::from_le_bytes(*s) as f32 * vol) as i16).to_le_bytes();
            }
        }
        if dev.is_none() {
            match open_device(rate) {
                Ok(d) => dev = Some(d),
                Err(e) => break Ended::NoDevice(e),
            }
        }
        if let Err(e) = dev.as_ref().unwrap().write(&buf) {
            dev = None;
            break Ended::NoDevice(format!("audio output: {}", e.to_string().unwrap_or_default()));
        }
        frames += (buf.len() / FRAME) as u64;
        out.heard.fetch_add((buf.len() / FRAME * 1000 / rate) as u64, Relaxed);
        pos.store(at(frames).saturating_sub(LATENCY_MS).max(at_ms), Relaxed);
        if let Some(f) = started.take() {
            f();
        }
    };
    if let Some(d) = dev {
        let _ = if stop.load(Relaxed) { d.flush() } else { d.drain() };
    }
    pos.store(at(frames), Relaxed);
    if let Some(mut c) = slot.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    end
}

/// Smooths raw levels: instant attack, gradual decay.
pub struct Meter {
    levels: [f32; BANDS],
    last_input: Option<Instant>,
    settled: bool,
}
impl Meter {
    pub const FPS: u64 = 30;
    pub const FRAME: Duration = Duration::from_millis(1000 / Self::FPS);
    pub fn new() -> Self {
        Meter { levels: [0.0; BANDS], last_input: None, settled: false }
    }
    /// Whether samples arrived recently enough to still be audible; `mark` records new ones.
    pub fn recent(&mut self, mark: bool) -> bool {
        if mark {
            self.last_input = Some(Instant::now());
        }
        self.last_input.is_some_and(|t| t.elapsed().as_millis() < LATENCY_MS as u128)
    }
    /// True once after movement stops, so clients get one final flat frame.
    pub fn settle(&mut self) -> bool {
        !std::mem::replace(&mut self.settled, true)
    }
    /// Returns the frame, and whether anything is still moving.
    pub fn step(&mut self, new: Option<[f32; BANDS]>) -> (Vec<u8>, bool) {
        for (i, v) in self.levels.iter_mut().enumerate() {
            let target = new.map_or(0.0, |n| n[i]);
            *v = if target > *v { *v + (target - *v) * 0.7 } else { (*v - 4.5).max(target) };
        }
        let moving = self.levels.iter().any(|v| *v >= 1.0);
        if moving {
            self.settled = false;
        }
        (self.levels.iter().map(|v| *v as u8).collect(), moving)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_lands_in_its_band() {
        for hz in [100.0f32, 1000.0, 8000.0] {
            let b = bands(std::array::from_fn(|i| {
                0.5 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin() * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos())
            }));
            let top = (0..BANDS).max_by(|x, y| b[*x].total_cmp(&b[*y])).unwrap();
            let want = ((hz / 45.0).ln() / (15_000f32 / 45.0).ln() * BANDS as f32) as usize;
            assert!(top.abs_diff(want) <= 2, "{hz}: {top} vs {want}");
        }
        assert!(bands([0.0; FFT]).iter().all(|v| *v == 0.0));
    }
}
