//! What both front ends share: the daemon connection, now-playing state and its widgets.
use crate::client;
use crate::lyrics::{self, Found, Lyrics};
use crate::model::*;
use crate::ytm::{Page, Ytm};
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::cell::RefCell;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub use crate::theme::{accent, dim, soft};
use crate::theme::{self, Theme};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub enum Ui {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Redraw,
    InputClosed,
    Daemon(Msg),
    Lost,
    Lyrics(String, u32, Option<Lyrics>),
    /// Search results for the lyrics picker, for the song with this id.
    Found(String, Vec<Found>),
    LyricsChosen(Result<String, String>),
    Page { view: u64, more: bool, res: Result<Page, String> },
    Playlists(Result<Vec<Item>, String>),
    /// Outcome of a library change, and whether the playlist list is now stale.
    Done(Result<String, String>, bool),
    RemovedFromView(u64, String),
    /// Main color of a song's cover.
    Cover(String, Option<(u8, u8, u8)>),
    /// Name of a theme that was installed.
    Installed(Result<String, String>),
    /// The file of the current theme changed.
    ThemeFile,
    /// Cast devices on the network.
    Devices(Result<Vec<Device>, String>),
    Fetched(Result<Vec<Item>, String>, Fetched),
}

#[derive(Clone)]
pub enum Fetched {
    Play,
    Append,
    PlayNext,
    /// Keep offline, as this album or playlist.
    Download(Box<Item>),
}

pub fn read_input(tx: Sender<Ui>) {
    std::thread::spawn(move || {
        loop {
            let e = match event::read() {
                Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => Ui::Key(k),
                // Plain movement is reported too, but nothing reacts to it.
                Ok(Event::Mouse(m)) if m.kind != MouseEventKind::Moved => Ui::Mouse(m),
                Ok(Event::Paste(s)) => Ui::Paste(s),
                Ok(Event::Resize(..)) => Ui::Redraw,
                Ok(_) => continue,
                Err(_) => Ui::InputClosed,
            };
            let end = matches!(e, Ui::InputClosed);
            if tx.send(e).is_err() || end {
                return;
            }
        }
    });
}

/// What a spot on the screen does. Widgets register these while drawing.
#[derive(Clone, Debug)]
pub enum Hit {
    Cmd(Cmd),
    Progress,
    Volume,
    /// Anywhere else on the player bar; the wheel changes the volume there.
    Bar,
    Lyric(u64),
    LyricsPane,
    // The remaining ones belong to the full window.
    Goto(String, String),
    Side(usize),
    SidePane,
    Row(usize),
    List,
    Tab(usize),
    Query,
    Help,
    Backdrop,
    Popup,
    PopupRow(usize),
    PopupKey(KeyCode),
}

pub type Segment = (Span<'static>, Option<Hit>);

/// Mouse reporting on or off. While on, most terminals select text with shift held.
pub fn capture_mouse(on: bool) {
    let mut o = std::io::stdout();
    let _ = if on { execute!(o, EnableMouseCapture) } else { execute!(o, DisableMouseCapture) };
}

pub fn start_terminal() -> Result<ratatui::DefaultTerminal, String> {
    let t = ratatui::try_init().map_err(|e| e.to_string())?;
    // ratatui restores the screen on a crash, but does not know about the mouse.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        capture_mouse(false);
        hook(i);
    }));
    capture_mouse(true);
    Ok(t)
}

pub fn stop_terminal() {
    capture_mouse(false);
    ratatui::restore();
}

pub struct Now {
    pub tx: Sender<Ui>,
    pub yt: Ytm,
    pub st: State,
    at: Instant,
    pub viz: Vec<u8>,
    lyrics_for: String,
    /// Song length the lyrics were chosen for.
    lyrics_dur: u32,
    /// Outer None: still loading.
    lyrics: Option<Option<Lyrics>>,
    pub scroll: usize,
    sock: Option<UnixStream>,
    viz_on: bool,
    want_queue: bool,
    pub toast: Option<(String, Instant)>,
    zones: RefCell<Vec<(Rect, Hit)>>,
    /// Slider being dragged, with its area.
    grab: Option<(Rect, Hit)>,
    /// Position under the mouse while dragging the progress bar.
    drag_ms: Option<u64>,
    theme: Theme,
    theme_name: Option<String>,
    cover_for: String,
    cover: Option<(u8, u8, u8)>,
    /// Theme file to watch; the watcher starts with the first one.
    watched: Option<Arc<Mutex<Option<PathBuf>>>>,
}

impl Now {
    pub fn new(tx: Sender<Ui>, want_queue: bool) -> Result<Self, String> {
        let mut n = Now {
            tx,
            yt: Ytm::new(),
            st: State::default(),
            at: Instant::now(),
            viz: vec![],
            lyrics_for: String::new(),
            lyrics_dur: 0,
            lyrics: None,
            scroll: 0,
            sock: None,
            viz_on: false,
            want_queue,
            toast: None,
            zones: RefCell::default(),
            grab: None,
            drag_ms: None,
            theme: theme::current(),
            theme_name: None,
            cover_for: String::new(),
            cover: None,
            watched: None,
        };
        n.open()?;
        Ok(n)
    }

    fn open(&mut self) -> Result<(), String> {
        let s = client::connect()?;
        let r = s.try_clone().map_err(|e| e.to_string())?;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            client::listen(r, |m| tx.send(Ui::Daemon(m)).is_ok());
            let _ = tx.send(Ui::Lost);
        });
        if self.want_queue {
            client::send(&s, &Cmd::WatchQueue)?;
        }
        self.viz_on = false;
        self.sock = Some(s);
        Ok(())
    }

    /// Send a command, restarting the daemon if it has exited meanwhile.
    pub fn send(&mut self, c: Cmd) {
        let r = match &self.sock {
            Some(s) => client::send(s, &c),
            None => self.open().and_then(|_| client::send(self.sock.as_ref().unwrap(), &c)),
        };
        if let Err(e) = r {
            self.say(e);
        }
    }

    pub fn say(&mut self, t: impl Into<String>) {
        self.toast = Some((t.into(), Instant::now()));
    }

    pub fn lost(&mut self) {
        self.sock = None;
        self.st.playing = false;
        self.viz.clear();
        self.say("player stopped; press space to start it again");
    }

    pub fn on_state(&mut self, s: State) {
        self.st = s;
        self.at = Instant::now();
        if self.theme_name.as_ref() != Some(&self.st.theme) {
            self.theme_name = Some(self.st.theme.clone());
            self.load_theme();
        }
        self.colors();
    }

    // ---- colors

    pub fn load_theme(&mut self) {
        let name = self.theme_name.clone().unwrap_or_default();
        match theme::load(&name) {
            Ok(t) => self.theme = t,
            // Keeps the last good one, so a typo while editing is harmless.
            Err(e) => self.say(e),
        }
        let file = theme::file(&name);
        if file.is_some() && self.watched.is_none() {
            let w: Arc<Mutex<Option<PathBuf>>> = Default::default();
            self.watched = Some(w.clone());
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let mut seen = None;
                loop {
                    let p = w.lock().unwrap().clone();
                    let now = p.and_then(|p| std::fs::metadata(&p).and_then(|m| m.modified()).ok().map(|t| (p, t)));
                    let changed = matches!((&seen, &now), (Some((a, x)), Some((b, y))) if a == b && x != y);
                    if changed && tx.send(Ui::ThemeFile).is_err() {
                        return;
                    }
                    // A file that is briefly gone is being replaced by an editor.
                    if now.is_some() {
                        seen = now;
                    }
                    std::thread::sleep(Duration::from_millis(700));
                }
            });
        }
        if let Some(w) = &self.watched {
            *w.lock().unwrap() = file;
        }
        self.colors();
    }

    /// Apply the theme, with the cover's color if wanted.
    pub fn colors(&mut self) {
        let id = self.st.track.as_ref().map(|t| t.id.clone()).unwrap_or_default();
        if !self.st.cover_colors {
            self.cover_for.clear();
            self.cover = None;
        } else if id != self.cover_for {
            // The previous color stays until the new one is known.
            self.cover_for = id.clone();
            if id.is_empty() {
                self.cover = None;
            } else {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let c = theme::cover(&id);
                    tx.send(Ui::Cover(id, c))
                });
            }
        }
        theme::set(self.cover.map_or(self.theme, |c| self.theme.with_cover(c)));
    }

    pub fn on_cover(&mut self, id: String, c: Option<(u8, u8, u8)>) {
        if id == self.cover_for {
            self.cover = c;
            self.colors();
        }
    }

    /// Bring subscriptions in line with what is on screen.
    pub fn want(&mut self, viz: bool, lyrics: bool) {
        if viz != self.viz_on && self.sock.is_some() {
            self.send(Cmd::Viz(viz));
            self.viz_on = viz;
            self.viz.clear();
        }
        let id = self.st.track.as_ref().map(|t| t.id.clone()).unwrap_or_default();
        // Listed lengths can belong to another edit of the song. Once the real one is known,
        // timings picked by length have to be looked up again.
        let dur = self.dur() as u32;
        if lyrics && (id != self.lyrics_for || dur.abs_diff(self.lyrics_dur) > 3) {
            self.lyrics_for = id.clone();
            self.lyrics_dur = dur;
            self.lyrics = None;
            self.scroll = 0;
            if let Some(t) = self.st.track.clone() {
                let (yt, tx) = (self.yt.clone(), self.tx.clone());
                std::thread::spawn(move || {
                    let l = lyrics::fetch(&yt, &t);
                    crate::daemon::trim_heap();
                    let _ = tx.send(Ui::Lyrics(id, t.dur, l));
                });
            }
        }
    }

    pub fn on_lyrics(&mut self, id: String, dur: u32, l: Option<Lyrics>) {
        if id == self.lyrics_for && dur == self.lyrics_dur {
            self.lyrics = Some(l);
        }
    }

    /// Look the lyrics up again, e.g. after the user picked others.
    pub fn reload_lyrics(&mut self) {
        self.lyrics_for.clear();
    }

    /// Shift the lyric timing of this song, and remember it.
    pub fn nudge(&mut self, by: i64) {
        let Some(Some(l)) = &mut self.lyrics else { return self.say("no lyrics to adjust") };
        if !l.synced {
            return self.say("these lyrics have no timing");
        }
        l.offset += by;
        let (off, r) = (l.offset, lyrics::set_offset(&self.lyrics_for, l.offset));
        self.say(r.err().unwrap_or_else(|| format!("lyrics shifted by {:+.2}s", off as f64 / 1000.0)));
    }

    // ---- mouse

    /// Start of every frame.
    pub fn paint(&self, f: &mut Frame, a: Rect) {
        let t = theme::current();
        f.buffer_mut().set_style(a, Style::new().fg(t.text).bg(t.background));
    }

    pub fn clear_zones(&self) {
        self.zones.borrow_mut().clear();
    }

    /// Later zones cover earlier ones.
    pub fn zone(&self, r: Rect, h: Hit) {
        self.zones.borrow_mut().push((r, h));
    }

    pub fn hit(&self, m: &MouseEvent) -> Option<(Rect, Hit)> {
        self.zones.borrow().iter().rfind(|z| z.0.contains(Position::new(m.column, m.row))).cloned()
    }

    /// Handle what both players share. Returns false if the event is for somebody else.
    pub fn mouse(&mut self, m: &MouseEvent, hit: &Option<(Rect, Hit)>) -> bool {
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => match hit {
                Some((_, Hit::Cmd(c))) => self.send(c.clone()),
                Some((_, Hit::Lyric(ms))) => self.send(Cmd::SeekTo(*ms)),
                Some((_, Hit::Progress | Hit::Volume)) => {
                    self.grab = hit.clone();
                    self.slide(m.column);
                }
                _ => return false,
            },
            MouseEventKind::Drag(MouseButton::Left) if self.grab.is_some() => self.slide(m.column),
            MouseEventKind::Up(MouseButton::Left) if self.grab.is_some() => {
                self.grab = None;
                if let Some(ms) = self.drag_ms.take() {
                    self.send(Cmd::SeekTo(ms));
                    // Stay there until the player confirms, instead of jumping back.
                    (self.st.pos_ms, self.at) = (ms, Instant::now());
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = m.kind == MouseEventKind::ScrollUp;
                match hit {
                    Some((_, Hit::Lyric(_) | Hit::LyricsPane)) => {
                        self.scroll = if up { self.scroll.saturating_sub(2) } else { self.scroll + 2 };
                    }
                    Some((_, Hit::Cmd(_) | Hit::Progress | Hit::Volume | Hit::Bar)) => self.send(Cmd::VolumeBy(if up { 5 } else { -5 })),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    fn slide(&mut self, x: u16) {
        let Some((r, h)) = self.grab.clone() else { return };
        let at = x.saturating_sub(r.x).min(r.width.saturating_sub(1)) as u64;
        match h {
            Hit::Progress => self.drag_ms = (self.dur() > 0).then(|| self.dur() * 1000 * at / r.width.max(1) as u64),
            Hit::Volume => {
                // Left of the bar is silence.
                let v = if x < r.x { 0 } else { (at + 1) * 100 / r.width.max(1) as u64 } as u8;
                if v != self.st.volume {
                    self.st.volume = v;
                    self.send(Cmd::Volume(v));
                }
            }
            _ => {}
        }
    }

    /// Draw pieces of text next to each other, each reacting to clicks on its own.
    pub fn segments(&self, f: &mut Frame, a: Rect, parts: Vec<Segment>) {
        let mut x = a.x;
        for (s, h) in &parts {
            let w = (s.width() as u16).min(a.right().saturating_sub(x));
            if let Some(h) = h {
                self.zone(Rect { x, width: w, ..a }, h.clone());
            }
            x += w;
        }
        f.render_widget(Paragraph::new(Line::from(parts.into_iter().map(|p| p.0).collect::<Vec<_>>())), a);
    }

    pub fn pos(&self) -> u64 {
        let run = if self.st.playing && !self.st.loading { self.at.elapsed().as_millis() as u64 } else { 0 };
        let end = self.dur() * 1000;
        let p = self.st.pos_ms + run;
        if end > 0 { p.min(end) } else { p }
    }

    pub fn dur(&self) -> u64 {
        self.st.track.as_ref().map_or(0, |t| t.dur as u64)
    }

    /// Sleep exactly until something on screen changes by itself: the clock or the lyric line.
    fn timeout(&self, lyrics: bool) -> Duration {
        let mut ms = 3_600_000;
        if self.st.playing && !self.st.loading {
            let pos = self.pos();
            ms = 1000 - pos % 1000;
            if lyrics
                && let Some(Some(l)) = &self.lyrics
                && l.synced
                && let Some(n) = l.start(l.at(pos).map_or(0, |i| i + 1))
            {
                ms = ms.min(n.saturating_sub(pos));
            }
        }
        if let Some((_, t)) = &self.toast {
            ms = ms.min(5000u64.saturating_sub(t.elapsed().as_millis() as u64));
        }
        Duration::from_millis(ms + 1)
    }

    /// Next event, or None when it is simply time to redraw.
    pub fn wait(&mut self, rx: &Receiver<Ui>, lyrics: bool) -> Option<Ui> {
        let r = match rx.recv_timeout(self.timeout(lyrics)) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Ui::InputClosed),
        };
        if self.toast.as_ref().is_some_and(|t| t.1.elapsed().as_secs() >= 5) {
            self.toast = None;
        }
        r
    }

    // ---- widgets

    pub fn icon(&self) -> &'static str {
        match (self.st.playing, self.st.loading) {
            (true, true) => "◌",
            (true, false) => "▶",
            _ => "⏸",
        }
    }

    pub fn draw_progress(&self, f: &mut Frame, a: Rect) {
        let (pos, dur) = (self.drag_ms.unwrap_or_else(|| self.pos()), self.dur());
        let time = format!(" {} / {}", clock(pos / 1000), clock(dur));
        let w = (a.width as usize).saturating_sub(time.len()).max(1);
        let done = if dur > 0 { ((pos as f64 / (dur * 1000) as f64) * w as f64) as usize } else { 0 }.min(w - 1);
        self.zone(Rect { width: w as u16, ..a }, Hit::Progress);
        let l = Line::from(vec![
            Span::raw("━".repeat(done)).fg(accent()),
            Span::raw("●").fg(accent()),
            Span::raw("─".repeat(w - 1 - done)).fg(dim()),
            Span::raw(time),
        ]);
        f.render_widget(Paragraph::new(l), a);
    }

    pub fn flags(&self, compact: bool) -> Vec<Segment> {
        let s = &self.st;
        let on = |t: &str, on: bool| Span::styled(t.to_string(), if on { Style::new().fg(accent()).bold() } else { Style::new().fg(dim()) });
        let gap = |n: usize| (Span::raw(" ".repeat(n)), None);
        let cmd = |s: Span<'static>, c: Cmd| (s, Some(Hit::Cmd(c)));
        let like = match s.like {
            Like::Liked => Span::raw("♥").fg(theme::current().heart).bold(),
            Like::Disliked => Span::raw("✖").fg(theme::current().warning).bold(),
            Like::None => Span::raw("♡").fg(dim()),
        };
        let mut v = vec![cmd(like, Cmd::Rate(Like::Liked))];
        let rep = if s.repeat == Repeat::One { "↻1" } else { "↻" };
        if compact {
            v.extend([gap(1), cmd(on("⇄", s.shuffle), Cmd::Shuffle), gap(1), cmd(on(rep, s.repeat != Repeat::Off), Cmd::Repeat)]);
            v.push((format!(" {}%", s.volume).into(), Some(Hit::Bar)));
        } else {
            let rep = match s.repeat {
                Repeat::Off => "↻ loop",
                Repeat::All => "↻ loop all",
                Repeat::One => "↻ loop song",
            };
            let bars = (s.volume as usize).div_ceil(10);
            v.extend([gap(2), cmd(on("⇄ shuffle", s.shuffle), Cmd::Shuffle), gap(2), cmd(on(rep, s.repeat != Repeat::Off), Cmd::Repeat)]);
            v.extend([gap(2), cmd(on("∞ autoplay", s.autoplay), Cmd::Autoplay), ("  vol ".into(), None)]);
            // A single piece, because dragging needs the bar as a whole.
            v.push((Span::raw(format!("{}{}", "▮".repeat(bars), "▯".repeat(10 - bars))).fg(accent()), Some(Hit::Volume)));
            v.push((format!(" {}%", s.volume).into(), None));
        }
        v
    }

    pub fn draw_viz(&self, f: &mut Frame, a: Rect) {
        if a.width == 0 || a.height == 0 {
            return;
        }
        let (bar, gap) = if a.width >= 60 { (2, 1) } else { (1, u16::from(a.width >= 30)) };
        let n = ((a.width + gap) / (bar + gap)).max(1);
        let left = a.x + (a.width - (n * (bar + gap) - gap)) / 2;
        let theme = theme::current();
        let buf = f.buffer_mut();
        for i in 0..n {
            let h = self.level(i as f32 / n.max(2).saturating_sub(1).max(1) as f32) * a.height as f32 * 8.0 / 100.0;
            let h = (h as u16).max(1);
            for y in 0..a.height {
                let fill = h.saturating_sub(y * 8).min(8);
                if fill == 0 {
                    break;
                }
                let c = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][fill as usize];
                let color = theme.bar(y as f32 / a.height.max(2) as f32);
                for x in 0..bar {
                    buf[(left + i * (bar + gap) + x, a.bottom() - 1 - y)].set_symbol(c).set_fg(color);
                }
            }
        }
    }

    /// Band level at a relative position, interpolated to fit any width.
    fn level(&self, x: f32) -> f32 {
        let Some(last) = self.viz.len().checked_sub(1) else { return 0.0 };
        let p = x.clamp(0.0, 1.0) * last as f32;
        let (i, t) = (p as usize, p.fract());
        self.viz[i] as f32 * (1.0 - t) + self.viz[(i + 1).min(last)] as f32 * t
    }

    pub fn draw_lyrics(&self, f: &mut Frame, a: Rect) {
        if a.width < 4 || a.height == 0 {
            return;
        }
        let l = match &self.lyrics {
            _ if self.st.track.is_none() => return note(f, a, "nothing playing"),
            None => return note(f, a, "loading lyrics…"),
            Some(None) => return note(f, a, "no lyrics found · y: search yourself"),
            Some(Some(l)) => l,
        };
        self.zone(a, Hit::LyricsPane);
        let cur = l.at(self.pos());
        // Wrapped rows, remembering where the current line starts.
        let (mut rows, mut focus) = (vec![], 0);
        for (i, (_, t)) in l.lines.iter().enumerate() {
            if Some(i) == cur {
                focus = rows.len();
            }
            let style = match cur {
                _ if !l.synced => Style::new(),
                Some(c) if i == c => Style::new().fg(accent()).add_modifier(Modifier::BOLD),
                Some(c) if i < c => Style::new().fg(dim()),
                _ => Style::new().fg(soft()),
            };
            for r in wrap(t, a.width as usize) {
                rows.push((Line::styled(r, style), l.start(i)));
            }
        }
        if a.height >= 5 {
            rows.push((Line::raw(""), None));
            let how = match l.offset {
                _ if !l.synced => " · not synced · y: find others".to_string(),
                0 => String::new(),
                o => format!(" · {:+.2}s", o as f64 / 1000.0),
            };
            rows.push((Line::styled(format!("{}{how}", l.source), Style::new().fg(dim())), None));
        }
        let h = a.height as usize;
        let (skip, pad) = if l.synced {
            // Keep the current line a little above the middle, also at both ends of the song.
            let mid = h.saturating_sub(1) / 2;
            (focus.saturating_sub(mid), mid.saturating_sub(focus))
        } else {
            (self.scroll.min(rows.len().saturating_sub(h)), 0)
        };
        for (y, (line, start)) in rows.into_iter().skip(skip).take(h - pad.min(h)).enumerate() {
            let r = Rect { y: a.y + (pad + y) as u16, height: 1, ..a };
            if let Some(ms) = start {
                self.zone(r, Hit::Lyric(ms));
            }
            f.render_widget(Paragraph::new(line).alignment(Alignment::Center), r);
        }
    }

    pub fn lyric_line(&self) -> String {
        match &self.lyrics {
            Some(Some(l)) => l.at(self.pos()).map(|i| l.lines[i].1.clone()).unwrap_or_default(),
            _ => String::new(),
        }
    }
}

pub fn note(f: &mut Frame, a: Rect, t: &str) {
    let mid = Rect { y: a.y + a.height.saturating_sub(1) / 2, height: a.height.min(1), ..a };
    f.render_widget(Paragraph::new(t.to_string()).fg(dim()).alignment(Alignment::Center), mid);
}

fn wrap(s: &str, w: usize) -> Vec<String> {
    let (mut out, mut cur) = (vec![], String::new());
    for word in s.split_whitespace() {
        if !cur.is_empty() && cur.width() + 1 + word.width() > w {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        // Unspaced scripts and very long words break anywhere.
        for c in word.chars() {
            if cur.width() + c.width().unwrap_or(0) > w {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

/// Pad or shorten to exactly `w` columns.
pub fn fit(s: &str, w: usize) -> String {
    let clean = s.chars().filter(|c| !c.is_control());
    if s.width() <= w {
        let mut o: String = clean.collect();
        o.push_str(&" ".repeat(w.saturating_sub(o.width())));
        return o;
    }
    let (mut o, mut n) = (String::new(), 0);
    for c in clean {
        let cw = c.width().unwrap_or(0);
        if n + cw + 1 > w {
            break;
        }
        o.push(c);
        n += cw;
    }
    if w > 0 {
        o.push('…');
        n += 1;
    }
    o + &" ".repeat(w.saturating_sub(n))
}

/// Playback keys, identical in the full and mini player.
pub fn player_key(k: KeyEvent) -> Option<Cmd> {
    if k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return None;
    }
    let big = k.modifiers.contains(KeyModifiers::SHIFT);
    Some(match k.code {
        KeyCode::Char(' ') => Cmd::Toggle,
        KeyCode::Char('n') => Cmd::Next,
        KeyCode::Char('p') => Cmd::Prev,
        KeyCode::Right => Cmd::SeekBy(if big { 30_000 } else { 5_000 }),
        KeyCode::Left => Cmd::SeekBy(if big { -30_000 } else { -5_000 }),
        KeyCode::Char('.') => Cmd::SeekBy(5_000),
        KeyCode::Char(',') => Cmd::SeekBy(-5_000),
        KeyCode::Char('0') => Cmd::SeekTo(0),
        KeyCode::Char('+' | '=') => Cmd::VolumeBy(5),
        KeyCode::Char('-' | '_') => Cmd::VolumeBy(-5),
        KeyCode::Char('s') => Cmd::Shuffle,
        KeyCode::Char('r') => Cmd::Repeat,
        KeyCode::Char('t') => Cmd::Autoplay,
        KeyCode::Char('L') => Cmd::Rate(Like::Liked),
        KeyCode::Char('D') => Cmd::Rate(Like::Disliked),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fits_exactly() {
        for s in ["", "abc", "a longer title than fits", "日本語のタイトルです", "ab\ncd"] {
            for w in 0..15 {
                assert_eq!(fit(s, w).width(), w, "{s:?} in {w}");
            }
        }
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert!(wrap("日本語日本語", 5).iter().all(|l| l.width() <= 5));
    }
}
