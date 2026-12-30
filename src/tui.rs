//! The full player window. It only browses and displays; playback lives in the daemon.
use crate::lyrics::{self, Found};
use crate::model::*;
use crate::now::*;
use crate::store;
use crate::theme::{self, Folder};
use crate::ytm::{Cont, Filter, MAX_ITEMS, Page, Source};
use ratatui::Frame;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::collections::HashSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HELP: &[(&str, &str)] = &[
    ("space", "play / pause"),
    ("n  p", "next / previous song"),
    ("← →  or  , .", "rewind / forward 5s (shift+arrow: 30s)"),
    ("- +", "volume"),
    ("s  r  t", "shuffle / loop / autoplay similar songs"),
    ("L  D", "like / dislike current song"),
    ("", ""),
    ("/", "search;  [ ] switch result type"),
    ("enter", "play song, open anything else"),
    ("P", "play a whole album or playlist"),
    ("e  E", "add to queue / play next"),
    ("R", "start radio from song"),
    ("o  O", "go to artist / album of song"),
    ("", ""),
    ("a", "add song to a playlist"),
    ("x", "remove from playlist, queue or likes"),
    ("d", "download for offline (x in Downloads removes)"),
    ("c  N  X", "create / rename / delete playlist"),
    ("S  U", "save to / remove from library"),
    ("", ""),
    ("C", "play on a TV, or let your phone play here"),
    ("v  f", "side pane: visualizer, lyrics / full screen"),
    ("y", "choose other lyrics for this song"),
    ("<  >", "show lyrics earlier / later"),
    ("J  K", "scroll unsynced lyrics"),
    ("tab  esc", "switch column / go back"),
    ("m", "actions for the selected item (or right click)"),
    ("T", "themes: choose, install, make your own, use cover art"),
    ("H  M", "YouTube history / mouse on or off"),
    ("ctrl-r", "reload"),
    ("q  Q", "close window, music continues / stop all"),
];

const LIBRARY: &[(&str, &str)] = &[
    ("Home", "FEmusic_home"),
    ("Search", ""),
    ("Queue", ""),
    ("Downloads", ""),
    ("Liked songs", "VLLM"),
    ("Songs", "FEmusic_liked_videos"),
    ("Albums", "FEmusic_liked_albums"),
    ("Artists", "FEmusic_library_corpus_artists"),
    ("Playlists", "FEmusic_liked_playlists"),
];
const SEARCH: usize = 1;
const QUEUE: usize = 2;
const DOWNLOADS: usize = 3;

#[derive(PartialEq, Clone, Copy)]
enum What {
    Page,
    Search,
    Queue,
}

struct View {
    id: u64,
    what: What,
    title: String,
    src: Option<Source>,
    items: Vec<Item>,
    sel: usize,
    top: usize,
    cont: Option<Cont>,
    loading: bool,
    error: Option<String>,
    editable: bool,
    /// Pages still arriving belong to what is playing, so they go to the queue as well.
    feed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Both,
    Viz,
    Lyrics,
    None,
}

enum Popup {
    Help,
    NewPlaylist { name: String, song: Option<Item> },
    Rename { id: String, name: String },
    AddTo { song: Item, sel: usize },
    Delete { id: String, title: String },
    Menu { title: String, sel: usize, actions: Vec<(&'static str, KeyCode)> },
    /// `found` is None while searching.
    Lyrics { song: Item, query: String, typing: bool, found: Option<Vec<Found>>, sel: usize },
    /// `found` is None while searching.
    /// `sel` counts the rows of `theme_rows`; `open` says which folders show their content.
    Themes { list: Vec<theme::Entry>, open: [bool; 4], sel: usize },
    InstallTheme { from: String },
    NewTheme { name: String, base: String },
    Devices { found: Option<Result<Vec<Device>, String>>, sel: usize },
}

/// A line of the theme picker; numbers are positions in `Folder::ALL` and the list of themes.
#[derive(Clone, Copy, PartialEq)]
enum ThemeRow {
    Cover,
    Folder(usize),
    Theme(usize),
    Hint(usize),
}

fn theme_rows(list: &[theme::Entry], open: &[bool; 4]) -> Vec<ThemeRow> {
    let mut v = vec![ThemeRow::Cover];
    for (f, folder) in Folder::ALL.into_iter().enumerate() {
        v.push(ThemeRow::Folder(f));
        if open[f] {
            let before = v.len();
            v.extend(list.iter().enumerate().filter(|t| t.1.folder == folder).map(|t| ThemeRow::Theme(t.0)));
            if v.len() == before {
                v.push(ThemeRow::Hint(f));
            }
        }
    }
    v
}

struct App {
    now: Now,
    queue: Vec<Item>,
    playlists: Vec<Item>,
    side: bool,
    side_sel: usize,
    side_top: usize,
    views: Vec<View>,
    next_id: u64,
    query: String,
    filter: Filter,
    typing: bool,
    pane: Pane,
    full: bool,
    popup: Option<Popup>,
    /// Visible list rows, for paging.
    rows: usize,
    /// Last click on a list row, to recognize double clicks.
    clicked: Option<(u64, usize, Instant)>,
    mouse_on: bool,
    /// Ids of downloaded songs, albums and playlists, and the state they were read for.
    marks: HashSet<String>,
    marks_for: Option<u64>,
}

pub fn run() -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let now = Now::new(tx.clone(), true)?;
    let signed_in = now.yt.signed_in();
    let mut app = App {
        now,
        queue: vec![],
        playlists: vec![],
        side: false,
        side_sel: 0,
        side_top: 0,
        views: vec![],
        next_id: 0,
        query: String::new(),
        filter: Filter::All,
        typing: false,
        pane: Pane::Both,
        full: false,
        popup: None,
        rows: 10,
        clicked: None,
        mouse_on: true,
        marks: HashSet::new(),
        marks_for: None,
    };
    app.open_side(0);
    if signed_in {
        app.load_playlists();
    } else {
        app.now.say("not signed in: run `musex login` for your library, playlists and Premium quality");
    }
    let mut term = start_terminal()?;
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    read_input(tx);
    let mut res = Ok(());
    'run: loop {
        let area = term.size().map(|s| Rect::new(0, 0, s.width, s.height)).unwrap_or_default();
        let (viz, lyr) = app.visible(area);
        app.now.want(viz, lyr);
        if let Err(e) = term.draw(|f| app.draw(f)) {
            res = Err(e.to_string());
            break;
        }
        let mut ev = app.now.wait(&rx, lyr);
        // Handle everything pending before drawing again.
        while let Some(e) = ev {
            if !app.event(e) {
                break 'run;
            }
            ev = rx.try_recv().ok();
        }
    }
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    stop_terminal();
    res
}

fn songs(items: &[Item]) -> Vec<Item> {
    items.iter().filter(|i| i.kind == Kind::Song).cloned().collect()
}

impl App {
    // ---------------------------------------------------------------- events

    fn event(&mut self, e: Ui) -> bool {
        match e {
            Ui::Key(k) => return self.key(k),
            Ui::Mouse(m) => self.mouse(m),
            Ui::Found(id, list) => {
                if let Some(Popup::Lyrics { song, found, sel, .. }) = &mut self.popup
                    && song.id == id
                {
                    *sel = usize::from(!list.is_empty());
                    *found = Some(list);
                }
            }
            Ui::LyricsChosen(r) => {
                self.now.reload_lyrics();
                self.now.say(r.unwrap_or_else(|e| e));
            }
            Ui::Paste(s) => {
                if let Some(b) = self.text_input() {
                    b.push_str(&s.replace(['\n', '\r'], " "));
                }
            }
            Ui::Redraw => {}
            Ui::InputClosed => return false,
            Ui::Daemon(Msg::State(s)) => {
                let n = s.downloads;
                self.now.on_state(s);
                self.preview();
                if self.marks_for != Some(n) {
                    self.marks = store::marks();
                    let first = self.marks_for.replace(n).is_none();
                    // Refresh in place; reload() would lose the cursor.
                    for v in self.views.iter_mut().filter(|_| !first) {
                        if let Some(Source::Local(id)) = &v.src {
                            v.items = store::page(id).map(|p| p.items).unwrap_or_default();
                            v.sel = v.sel.min(v.items.len().saturating_sub(1));
                        }
                    }
                }
            }
            Ui::Cover(id, c) => self.now.on_cover(id, c),
            Ui::ThemeFile => {
                self.now.load_theme();
                if let Some(Popup::Themes { list, .. }) = &mut self.popup {
                    *list = theme::all();
                }
                self.preview();
            }
            Ui::Installed(Ok(n)) => {
                self.now.say(format!("installed {n}"));
                self.now.send(Cmd::Theme(n));
                // It may have been in use already, with other colors.
                self.now.load_theme();
            }
            Ui::Installed(Err(e)) => self.now.say(e),
            Ui::Devices(r) => {
                if let Some(Popup::Devices { found, .. }) = &mut self.popup {
                    *found = Some(r);
                }
            }
            Ui::Daemon(Msg::Queue(q)) => self.queue = q,
            Ui::Daemon(Msg::Viz(v)) => self.now.viz = v,
            Ui::Daemon(Msg::Toast(t)) => self.now.say(t),
            Ui::Lost => self.now.lost(),
            Ui::Lyrics(id, d, l) => self.now.on_lyrics(id, d, l),
            Ui::Page { view, more, res } => self.page(view, more, res),
            Ui::Playlists(Ok(p)) => self.playlists = p,
            Ui::Playlists(Err(e)) => self.now.say(e),
            Ui::Done(r, stale) => {
                if stale && r.is_ok() {
                    self.load_playlists();
                }
                self.now.say(r.unwrap_or_else(|e| e));
            }
            Ui::RemovedFromView(id, key) => {
                if let Some(v) = self.views.iter_mut().find(|v| v.id == id) {
                    v.items.retain(|i| i.set_id != key && i.id != key);
                    v.sel = v.sel.min(v.items.len().saturating_sub(1));
                }
            }
            Ui::Fetched(Err(e), _) => self.now.say(e),
            Ui::Fetched(Ok(items), how) => {
                let items = songs(&items);
                if items.is_empty() {
                    self.now.say("no playable songs there");
                    return true;
                }
                match how {
                    Fetched::Play => self.play(items, 0),
                    Fetched::Download(list) => self.now.send(Cmd::Download { list: Some(*list), songs: items }),
                    Fetched::Append | Fetched::PlayNext => {
                        self.now.say(format!("{} songs added to the queue", items.len()));
                        self.now.send(Cmd::Enqueue { items, next: matches!(how, Fetched::PlayNext) });
                    }
                }
            }
        }
        true
    }

    fn text_input(&mut self) -> Option<&mut String> {
        match &mut self.popup {
            Some(Popup::NewPlaylist { name, .. } | Popup::Rename { name, .. } | Popup::NewTheme { name, .. }) => Some(name),
            Some(Popup::Lyrics { query, typing: true, .. }) => Some(query),
            Some(Popup::InstallTheme { from }) => Some(from),
            Some(_) => None,
            None => self.typing.then_some(&mut self.query),
        }
    }

    fn key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return false;
        }
        if let Some(b) = self.text_input() {
            match k.code {
                KeyCode::Char('u') if ctrl => b.clear(),
                KeyCode::Char('w') if ctrl => {
                    let cut = b.trim_end().rfind(' ').map_or(0, |i| i + 1);
                    b.truncate(cut);
                }
                KeyCode::Char(c) if !ctrl => b.push(c),
                KeyCode::Backspace => _ = b.pop(),
                KeyCode::Enter => self.submit(),
                KeyCode::Esc => {
                    self.popup = None;
                    self.typing = false;
                    self.now.colors();
                }
                KeyCode::Down | KeyCode::Tab => match &mut self.popup {
                    Some(Popup::Lyrics { typing, .. }) => *typing = false,
                    Some(_) => {}
                    None => self.typing = false,
                },
                _ => {}
            }
            return true;
        }
        if self.popup.is_some() {
            self.popup_key(k);
            return true;
        }
        match k.code {
            KeyCode::Char('q') => return false,
            KeyCode::Char('Q') => {
                self.now.send(Cmd::Quit);
                return false;
            }
            KeyCode::Char('r') if ctrl => self.reload(),
            KeyCode::Char('d') if ctrl => self.step(self.rows as isize / 2),
            KeyCode::Char('u') if ctrl => self.step(-(self.rows as isize) / 2),
            _ if ctrl => {}
            KeyCode::Char('?') => self.popup = Some(Popup::Help),
            KeyCode::Char('/') => self.open_side(SEARCH),
            KeyCode::Char('f') => self.full = !self.full,
            KeyCode::Char('v') => {
                self.pane = match self.pane {
                    Pane::Both => Pane::Viz,
                    Pane::Viz => Pane::Lyrics,
                    Pane::Lyrics if self.full => Pane::Both,
                    Pane::Lyrics => Pane::None,
                    Pane::None => Pane::Both,
                }
            }
            KeyCode::Char('y') => self.find_lyrics(),
            KeyCode::Char('<') => self.now.nudge(-250),
            KeyCode::Char('>') => self.now.nudge(250),
            KeyCode::Char('C') => self.devices(),
            KeyCode::Char('T') => self.themes(),
            KeyCode::Char('d') => self.download(),
            KeyCode::Char('H') => self.now.send(Cmd::History(None)),
            KeyCode::Char('M') => {
                self.mouse_on = !self.mouse_on;
                capture_mouse(self.mouse_on);
                self.now.say(if self.mouse_on { "mouse on" } else { "mouse off: the terminal selects text again" });
            }
            KeyCode::Char('J') => self.now.scroll += 1,
            KeyCode::Char('K') => self.now.scroll = self.now.scroll.saturating_sub(1),
            KeyCode::Esc | KeyCode::Backspace => self.back(),
            _ if player_key(k).is_some() => self.now.send(player_key(k).unwrap()),
            _ if self.full => {}
            KeyCode::Tab | KeyCode::BackTab => self.side = !self.side,
            KeyCode::Char('h') => self.side = true,
            KeyCode::Char('l') if self.side => self.side = false,
            KeyCode::Char('j') | KeyCode::Down => self.step(1),
            KeyCode::Char('k') | KeyCode::Up => self.step(-1),
            KeyCode::PageDown => self.step(self.rows as isize),
            KeyCode::PageUp => self.step(-(self.rows as isize)),
            KeyCode::Char('g') | KeyCode::Home => self.step(isize::MIN / 2),
            KeyCode::Char('G') | KeyCode::End => self.step(isize::MAX / 2),
            KeyCode::Char('c') => self.popup = Some(Popup::NewPlaylist { name: String::new(), song: None }),
            KeyCode::Char('[' | ']') if self.view().what == What::Search => {
                let n = Filter::ALL.len();
                let i = Filter::ALL.iter().position(|f| *f == self.filter).unwrap_or(0);
                self.filter = Filter::ALL[(i + if k.code == KeyCode::Char(']') { 1 } else { n - 1 }) % n];
                self.search();
            }
            KeyCode::Enter if self.side => {
                self.open_side(self.side_sel);
                self.side = false;
            }
            _ => self.item_key(k.code),
        }
        true
    }

    /// The highlighted item, in whichever column has focus.
    fn selected(&self) -> Option<Item> {
        if self.side {
            return self.playlists.get(self.side_sel.checked_sub(LIBRARY.len())?).cloned();
        }
        self.items().get(self.view().sel).cloned()
    }

    fn item_key(&mut self, code: KeyCode) {
        let Some(it) = self.selected() else { return };
        let song = it.kind == Kind::Song;
        match code {
            KeyCode::Enter => self.activate(it),
            KeyCode::Char('m') => self.menu(it),
            KeyCode::Char('P') if !song => self.fetch(it, Fetched::Play),
            KeyCode::Char('e') if song => {
                self.now.say(format!("queued {}", it.title));
                self.now.send(Cmd::Enqueue { items: vec![it], next: false });
            }
            KeyCode::Char('E') if song => {
                self.now.say(format!("up next: {}", it.title));
                self.now.send(Cmd::Enqueue { items: vec![it], next: true });
            }
            KeyCode::Char('e') => self.fetch(it, Fetched::Append),
            KeyCode::Char('E') => self.fetch(it, Fetched::PlayNext),
            KeyCode::Char('R') if song => {
                let (yt, tx) = (self.now.yt.clone(), self.now.tx.clone());
                self.now.say(format!("starting radio from {}", it.title));
                std::thread::spawn(move || tx.send(Ui::Fetched(yt.radio(&it.id), Fetched::Play)));
            }
            KeyCode::Char('o') if song => self.goto(&it.artist_id, &it.sub),
            KeyCode::Char('O') if song => self.goto(&it.album_id, &it.album),
            KeyCode::Char('a') if song => self.popup = Some(Popup::AddTo { song: it, sel: 0 }),
            KeyCode::Char('x') => self.remove(it),
            KeyCode::Char('S') => self.save(it, true),
            KeyCode::Char('U') => self.save(it, false),
            KeyCode::Char('N') if it.kind == Kind::Playlist => self.popup = Some(Popup::Rename { id: it.id, name: it.title }),
            KeyCode::Char('X') if it.kind == Kind::Playlist => self.popup = Some(Popup::Delete { id: it.id, title: it.title }),
            _ => {}
        }
    }

    /// Keep the selected song, album or playlist offline.
    fn download(&mut self) {
        let it = match (self.side, self.side_sel) {
            // Entries of our own that are playlists all the same.
            (true, n) if LIBRARY.get(n).is_some_and(|l| l.1 == "VLLM" || l.1 == "FEmusic_liked_videos") => {
                Item { kind: Kind::Playlist, id: LIBRARY[n].1.into(), title: LIBRARY[n].0.into(), ..Default::default() }
            }
            _ => match self.selected() {
                Some(i) => i,
                None => return,
            },
        };
        match it.kind {
            Kind::Song => self.now.send(Cmd::Download { list: None, songs: vec![it] }),
            Kind::Album | Kind::Playlist => self.fetch(it.clone(), Fetched::Download(Box::new(it))),
            _ => self.now.say("select a song, album or playlist to download"),
        }
    }

    fn themes(&mut self) {
        let list = theme::all();
        let name = if self.now.st.theme.is_empty() { theme::DEFAULT } else { &self.now.st.theme };
        // Start at the theme in use, with only its folder open.
        let at = list.iter().position(|t| t.name == name);
        let mut open = [false; 4];
        if let Some(f) = at.and_then(|i| Folder::ALL.iter().position(|f| *f == list[i].folder)) {
            open[f] = true;
        }
        let sel = at.and_then(|i| theme_rows(&list, &open).iter().position(|r| *r == ThemeRow::Theme(i))).unwrap_or(0);
        self.popup = Some(Popup::Themes { list, open, sel });
    }

    /// While choosing, show the highlighted theme as it is, without cover colors.
    fn preview(&mut self) {
        if let Some(Popup::Themes { list, open, sel }) = &self.popup
            && let Some(ThemeRow::Theme(i)) = theme_rows(list, open).get(*sel)
            && let Ok(t) = list[*i].theme
        {
            return theme::set(t);
        }
        self.now.colors();
    }

    fn theme_key(&mut self, code: KeyCode, list: Vec<theme::Entry>, mut open: [bool; 4], mut sel: usize) {
        let rows = theme_rows(&list, &open);
        let row = rows[sel.min(rows.len() - 1)];
        let folder = rows[..=sel.min(rows.len() - 1)].iter().rposition(|r| matches!(r, ThemeRow::Folder(_)));
        match (code, row) {
            (KeyCode::Char('j') | KeyCode::Down, _) => sel = (sel + 1) % rows.len(),
            (KeyCode::Char('k') | KeyCode::Up, _) => sel = (sel + rows.len() - 1) % rows.len(),
            (KeyCode::Enter | KeyCode::Char(' '), ThemeRow::Cover) => self.now.send(Cmd::CoverColors(None)),
            (KeyCode::Enter | KeyCode::Char(' '), ThemeRow::Folder(f)) => open[f] = !open[f],
            (KeyCode::Right | KeyCode::Char('l'), ThemeRow::Folder(f)) => open[f] = true,
            // From anywhere inside a folder: close it and stay on it.
            (KeyCode::Left | KeyCode::Char('h'), _) => {
                if let Some((at, ThemeRow::Folder(f))) = folder.map(|i| (i, rows[i])) {
                    (open[f], sel) = (false, at);
                }
            }
            (KeyCode::Enter, ThemeRow::Theme(i)) => match &list[i].theme {
                Ok(_) => {
                    let name = list[i].name.clone();
                    if name == self.now.st.theme {
                        self.now.colors();
                    }
                    return self.now.send(Cmd::Theme(name));
                }
                Err(e) => self.now.say(e.clone()),
            },
            (KeyCode::Char('n'), _) => {
                let base = if let ThemeRow::Theme(i) = row { list[i].name.clone() } else { self.now.st.theme.clone() };
                self.popup = Some(Popup::NewTheme { name: String::new(), base });
                return;
            }
            (KeyCode::Char('i'), _) => {
                self.popup = Some(Popup::InstallTheme { from: String::new() });
                return self.now.colors();
            }
            (KeyCode::Esc | KeyCode::Char('q' | 'T'), _) => return self.now.colors(),
            _ => {}
        }
        self.popup = Some(Popup::Themes { list, open, sel });
        self.preview();
    }

    fn devices(&mut self) {
        self.popup = Some(Popup::Devices { found: None, sel: 0 });
        if self.now.st.receive {
            self.now.send(Cmd::PairCode);
        }
        let tx = self.now.tx.clone();
        std::thread::spawn(move || {
            let r = crate::cast::discover(Duration::from_secs(3));
            tx.send(Ui::Devices(r))
        });
    }

    fn popup_key(&mut self, k: KeyEvent) {
        let n = self.playlists.len() + 1;
        let Some(p) = self.popup.take() else { return };
        match p {
            Popup::AddTo { song, sel } => match k.code {
                KeyCode::Char('j') | KeyCode::Down => self.popup = Some(Popup::AddTo { song, sel: (sel + 1) % n }),
                KeyCode::Char('k') | KeyCode::Up => self.popup = Some(Popup::AddTo { song, sel: (sel + n - 1) % n }),
                KeyCode::Enter if sel == 0 => self.popup = Some(Popup::NewPlaylist { name: String::new(), song: Some(song) }),
                KeyCode::Enter => {
                    let to = self.playlists[sel - 1].clone();
                    self.change(false, format!("added to {}", to.title), move |yt| yt.playlist_add(&to.id, &song.id));
                }
                KeyCode::Esc | KeyCode::Char('q') => {}
                _ => self.popup = Some(Popup::AddTo { song, sel }),
            },
            Popup::Menu { title, mut sel, actions } => {
                match k.code {
                    KeyCode::Char('j') | KeyCode::Down => sel = (sel + 1) % actions.len(),
                    KeyCode::Char('k') | KeyCode::Up => sel = (sel + actions.len() - 1) % actions.len(),
                    KeyCode::Enter => return self.menu_key(actions[sel].1),
                    KeyCode::Esc | KeyCode::Char('q' | 'm') => return,
                    // The shown keys work here as well.
                    c if actions.iter().any(|a| a.1 == c) => return self.menu_key(c),
                    _ => {}
                }
                self.popup = Some(Popup::Menu { title, sel, actions });
            }
            Popup::Lyrics { song, query, mut typing, found, mut sel } => {
                let n = found.as_ref().map_or(0, Vec::len) + 1;
                match k.code {
                    KeyCode::Char('j') | KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::Char('k') | KeyCode::Up => sel = (sel + n - 1) % n,
                    KeyCode::Char('/') => typing = true,
                    KeyCode::Enter => {
                        if sel == 0 {
                            return self.use_lyrics(song.id, None);
                        }
                        if let Some(pick) = found.as_ref().and_then(|f| f.get(sel - 1)) {
                            return self.use_lyrics(song.id, Some(pick.clone()));
                        }
                        // The "searching" or "nothing found" line.
                        sel = 0;
                    }
                    KeyCode::Esc | KeyCode::Char('q' | 'y') => return,
                    _ => {}
                }
                self.popup = Some(Popup::Lyrics { song, query, typing, found, sel });
            }
            Popup::Themes { list, open, sel } => self.theme_key(k.code, list, open, sel),
            Popup::Devices { found, mut sel } => {
                let list = found.as_ref().and_then(|f| f.as_ref().ok()).map_or(&[][..], |v| v);
                let n = list.len() + 2;
                match k.code {
                    KeyCode::Char('j') | KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::Char('k') | KeyCode::Up => sel = (sel + n - 1) % n,
                    KeyCode::Enter if sel == 0 => {
                        let on = !self.now.st.receive;
                        self.now.send(Cmd::Receive(Some(on)));
                        if on {
                            self.now.send(Cmd::PairCode);
                        }
                    }
                    KeyCode::Enter if sel == 1 => return self.now.send(Cmd::Cast(None)),
                    KeyCode::Enter => {
                        if let Some(d) = list.get(sel - 2) {
                            return self.now.send(Cmd::Cast(Some(d.clone())));
                        }
                    }
                    KeyCode::Char('r') => return self.devices(),
                    KeyCode::Esc | KeyCode::Char('q' | 'C') => return,
                    _ => {}
                }
                self.popup = Some(Popup::Devices { found, sel });
            }
            Popup::Delete { id, title } if matches!(k.code, KeyCode::Char('y' | 'Y')) => {
                self.change(true, format!("deleted {title}"), move |yt| yt.delete_playlist(&id));
            }
            _ => {}
        }
    }

    /// Enter in a text field.
    fn submit(&mut self) {
        match self.popup.take() {
            Some(Popup::NewPlaylist { name, song }) if !name.trim().is_empty() => {
                let ids: Vec<String> = song.into_iter().map(|s| s.id).collect();
                self.change(true, format!("created {}", name.trim()), move |yt| yt.create_playlist(name.trim(), &ids));
            }
            Some(Popup::Rename { id, name }) if !name.trim().is_empty() => {
                self.change(true, format!("renamed to {}", name.trim()), move |yt| yt.playlist_rename(&id, name.trim()));
            }
            Some(Popup::InstallTheme { from }) if !from.trim().is_empty() => {
                self.now.colors();
                self.now.say("installing the theme…");
                let tx = self.now.tx.clone();
                std::thread::spawn(move || {
                    let r = theme::install(&from, None);
                    tx.send(Ui::Installed(r))
                });
            }
            Some(Popup::NewTheme { name, base }) => match theme::create(&name, &base) {
                Ok(n) => {
                    let p = theme::file(&n).unwrap_or_default().display().to_string();
                    let p = std::env::var("HOME").ok().and_then(|h| p.strip_prefix(&h).map(|r| format!("~{r}"))).unwrap_or(p);
                    self.now.say(format!("edit {p} and save to see changes here"));
                    self.now.send(Cmd::Theme(n));
                }
                Err(e) => {
                    self.now.say(e);
                    self.popup = Some(Popup::NewTheme { name, base });
                }
            },
            Some(Popup::Lyrics { song, query, .. }) => self.search_lyrics(song, query),
            Some(_) => {}
            None => {
                self.typing = false;
                self.search();
            }
        }
    }

    fn mouse(&mut self, m: MouseEvent) {
        let hit = self.now.hit(&m);
        if self.now.mouse(&m, &hit) {
            return;
        }
        let Some((_, hit)) = hit else { return };
        let press = |c: KeyCode| KeyEvent::from(c);
        match (m.kind, hit) {
            (MouseEventKind::Down(MouseButton::Left | MouseButton::Right), Hit::Backdrop) => {
                self.popup = None;
                self.now.colors();
            }
            (MouseEventKind::Down(MouseButton::Left), hit) => match hit {
                Hit::Side(n) => {
                    self.open_side(n);
                    self.side = false;
                }
                Hit::Row(n) => {
                    self.select(n);
                    let id = self.view().id;
                    let twice = self.clicked.take().is_some_and(|(v, r, t)| (v, r) == (id, n) && t.elapsed() < Duration::from_millis(450));
                    if twice || self.items().get(n).is_some_and(|i| i.kind == Kind::Link) {
                        self.item_key(KeyCode::Enter);
                    } else {
                        self.clicked = Some((id, n, Instant::now()));
                    }
                }
                Hit::Tab(i) => {
                    self.typing = false;
                    self.filter = Filter::ALL[i];
                    self.search();
                }
                Hit::Query => (self.typing, self.side) = (true, false),
                Hit::List => (self.typing, self.side) = (false, false),
                Hit::SidePane => (self.typing, self.side) = (false, true),
                Hit::Help => self.popup = Some(Popup::Help),
                Hit::Goto(id, title) => {
                    self.full = false;
                    self.goto(&id, &title);
                }
                Hit::PopupRow(n) => {
                    if let Some(Popup::AddTo { sel, .. } | Popup::Menu { sel, .. } | Popup::Lyrics { sel, .. } | Popup::Devices { sel, .. } | Popup::Themes { sel, .. }) = &mut self.popup {
                        *sel = n;
                        self.popup_key(press(KeyCode::Enter));
                    }
                }
                Hit::PopupKey(c) => _ = self.key(press(c)),
                _ => {}
            },
            (MouseEventKind::Down(MouseButton::Right), Hit::Row(n)) => {
                self.select(n);
                self.item_key(KeyCode::Char('m'));
            }
            (MouseEventKind::ScrollUp | MouseEventKind::ScrollDown, hit) => {
                let by = if m.kind == MouseEventKind::ScrollUp { -1 } else { 1 };
                match hit {
                    Hit::Row(_) | Hit::List => {
                        self.side = false;
                        self.step(by * 3);
                    }
                    Hit::Side(_) | Hit::SidePane => {
                        self.side = true;
                        self.step(by);
                    }
                    Hit::PopupRow(_) | Hit::Popup if self.text_input().is_none() => {
                        self.popup_key(press(if by < 0 { KeyCode::Up } else { KeyCode::Down }));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn select(&mut self, n: usize) {
        (self.typing, self.side) = (false, false);
        if self.items().get(n).is_some_and(|i| i.kind != Kind::Header) {
            self.views.last_mut().unwrap().sel = n;
        }
    }

    /// Everything that can be done with an item, by the keys that do it.
    fn menu(&mut self, it: Item) {
        use KeyCode::{Char, Enter};
        let mut a = match it.kind {
            Kind::Header | Kind::Link => return,
            Kind::Song => vec![
                ("Play", Enter),
                ("Play next", Char('E')),
                ("Add to queue", Char('e')),
                ("Start radio", Char('R')),
                ("Add to playlist…", Char('a')),
                ("Go to artist", Char('o')),
                ("Go to album", Char('O')),
                ("Like", Char('S')),
            ],
            _ => vec![
                ("Open", Enter),
                ("Play all", Char('P')),
                ("Play next", Char('E')),
                ("Add to queue", Char('e')),
                ("Save to library", Char('S')),
                ("Remove from library", Char('U')),
            ],
        };
        a.push((if self.marks.contains(&it.id) && it.kind != Kind::Song { "Update download" } else { "Download" }, Char('d')));
        let v = self.view();
        let local = !self.side && matches!(&v.src, Some(Source::Local(id)) if id.is_empty());
        if local {
            a.push(("Remove download", Char('x')));
        }
        let liked = matches!(&v.src, Some(Source::Browse { id, .. }) if id == "VLLM");
        if it.kind == Kind::Song && !self.side && (v.what == What::Queue || v.editable || liked) {
            a.push(("Remove from here", Char('x')));
        }
        if it.kind == Kind::Playlist {
            a.extend([("Rename…", Char('N')), ("Delete…", Char('X'))]);
        }
        self.popup = Some(Popup::Menu { title: it.title, sel: 0, actions: a });
    }

    fn menu_key(&mut self, c: KeyCode) {
        if c == KeyCode::Char('d') { self.download() } else { self.item_key(c) }
    }

    fn find_lyrics(&mut self) {
        match self.now.st.track.clone() {
            Some(song) => {
                let query = lyrics::query(&song);
                self.search_lyrics(song, query);
            }
            None => self.now.say("nothing playing"),
        }
    }

    fn search_lyrics(&mut self, song: Item, query: String) {
        let (yt, tx, id, dur, q) = (self.now.yt.clone(), self.now.tx.clone(), song.id.clone(), song.dur, query.clone());
        self.popup = Some(Popup::Lyrics { song, query, typing: false, found: None, sel: 0 });
        std::thread::spawn(move || {
            let r = lyrics::search(&yt, &q, dur);
            crate::daemon::trim_heap();
            tx.send(Ui::Found(id, r))
        });
    }

    /// `None` goes back to the automatic choice.
    fn use_lyrics(&mut self, id: String, pick: Option<Found>) {
        let (yt, tx) = (self.now.yt.clone(), self.now.tx.clone());
        std::thread::spawn(move || {
            let r = match pick {
                None => lyrics::choose(&id, None).map(|_| "using automatic lyrics".to_string()),
                Some(f) => f.load(&yt).and_then(|l| lyrics::choose(&id, Some(l))).map(|_| "lyrics saved for this song".to_string()),
            };
            tx.send(Ui::LyricsChosen(r))
        });
    }

    // ---------------------------------------------------------------- actions

    /// Run a library change in the background and report how it went.
    fn change(&self, stale: bool, ok: String, f: impl FnOnce(&crate::ytm::Ytm) -> Result<(), String> + Send + 'static) {
        let (yt, tx) = (self.now.yt.clone(), self.now.tx.clone());
        std::thread::spawn(move || tx.send(Ui::Done(f(&yt).map(|_| ok), stale)));
    }

    fn load_playlists(&self) {
        let (yt, tx) = (self.now.yt.clone(), self.now.tx.clone());
        std::thread::spawn(move || {
            let r = yt.all(&Source::browse("FEmusic_liked_playlists"));
            // "Liked Music" has its own entry above.
            let r = r.map(|p| p.into_iter().filter(|i| i.kind == Kind::Playlist && i.id != "VLLM").collect());
            crate::daemon::trim_heap();
            let _ = tx.send(Ui::Playlists(r));
        });
    }

    fn play(&mut self, items: Vec<Item>, index: usize) {
        for v in &mut self.views {
            v.feed = false;
        }
        self.now.send(Cmd::Play { items, index });
    }

    fn activate(&mut self, it: Item) {
        match it.kind {
            Kind::Header => {}
            Kind::Song if self.view().what == What::Queue => self.now.send(Cmd::Jump(self.view().sel)),
            Kind::Song => {
                let v = self.view();
                if v.src.as_ref().is_some_and(Source::is_collection) {
                    let index = v.items[..v.sel].iter().filter(|i| i.kind == Kind::Song).count();
                    let (items, more) = (songs(&v.items), v.cont.is_some() || v.loading);
                    self.play(items, index);
                    self.views.last_mut().unwrap().feed = more;
                } else {
                    // A single pick; autoplay continues with similar songs.
                    self.play(vec![it], 0);
                }
            }
            Kind::Link => {
                let title = self.view().title.clone();
                let head = self.view().items[..self.view().sel].iter().rfind(|i| i.kind == Kind::Header).map(|h| h.title.clone());
                let title = head.map_or(title.clone(), |h| format!("{title} · {h}"));
                self.open(title, Source::Browse { id: it.id, params: it.list_id });
            }
            // Library artists link to a reduced page listing only saved songs.
            _ if self.local() && !self.side => self.open(it.title, Source::Local(it.id)),
            _ => self.open(it.title, Source::browse(it.id.strip_prefix("MPLA").unwrap_or(&it.id))),
        }
    }

    fn goto(&mut self, id: &str, title: &str) {
        if id.is_empty() {
            self.now.say("this song has no such link");
        } else {
            self.open(title.into(), Source::browse(id));
        }
    }

    /// Browsing the downloads.
    fn local(&self) -> bool {
        matches!(self.view().src, Some(Source::Local(_)))
    }

    /// Load a whole album, playlist or artist without opening it.
    fn fetch(&mut self, it: Item, how: Fetched) {
        if !matches!(it.kind, Kind::Album | Kind::Playlist | Kind::Artist) {
            return;
        }
        self.now.say(format!("loading {}…", it.title));
        let (yt, tx) = (self.now.yt.clone(), self.now.tx.clone());
        let src = if self.local() && !self.side && !matches!(how, Fetched::Download(_)) { Source::Local(it.id.clone()) } else { Source::browse(it.id.strip_prefix("MPLA").unwrap_or(&it.id)) };
        std::thread::spawn(move || {
            let r = yt.all(&src);
            crate::daemon::trim_heap();
            tx.send(Ui::Fetched(r, how))
        });
    }

    fn save(&mut self, it: Item, on: bool) {
        let msg = if on { format!("saved {}", it.title) } else { format!("removed {} from library", it.title) };
        self.change(it.kind == Kind::Playlist, msg, move |yt| yt.save(&it, on));
    }

    fn remove(&mut self, it: Item) {
        if self.local() && !self.side && matches!(it.kind, Kind::Song | Kind::Album | Kind::Playlist) {
            return self.now.send(Cmd::Undownload(it.id));
        }
        if self.side || it.kind != Kind::Song {
            return;
        }
        let v = self.view();
        if v.what == What::Queue {
            let sel = v.sel;
            return self.now.send(Cmd::Remove(sel));
        }
        let Some(Source::Browse { id, .. }) = &v.src else { return };
        let (view, list, liked) = (v.id, id.clone(), id == "VLLM");
        if !liked && !v.editable {
            return self.now.say("you can only remove songs from your own playlists");
        }
        let (yt, tx) = (self.now.yt.clone(), self.now.tx.clone());
        std::thread::spawn(move || {
            let r = if liked { yt.rate_song(&it.id, Like::None) } else { yt.playlist_remove(&list, &it) };
            if r.is_ok() {
                let _ = tx.send(Ui::RemovedFromView(view, if liked { it.id } else { it.set_id }));
            }
            tx.send(Ui::Done(r.map(|_| format!("removed {}", it.title)), false))
        });
    }

    // ---------------------------------------------------------------- views

    fn view(&self) -> &View {
        self.views.last().expect("there is always a view")
    }

    fn items(&self) -> &[Item] {
        if self.view().what == What::Queue { &self.queue } else { &self.view().items }
    }

    fn push(&mut self, what: What, title: String, src: Option<Source>) {
        self.next_id += 1;
        self.views.push(View {
            id: self.next_id,
            what,
            title,
            src,
            items: vec![],
            sel: 0,
            top: 0,
            cont: None,
            loading: false,
            error: None,
            editable: false,
            feed: false,
        });
        // Bounds memory when following links for a long time.
        if self.views.len() > 20 {
            self.views.remove(1);
        }
    }

    fn open(&mut self, title: String, src: Source) {
        self.push(What::Page, title, Some(src));
        self.side = false;
        self.load(false);
    }

    fn open_side(&mut self, i: usize) {
        self.side_sel = i;
        self.typing = i == SEARCH;
        self.full = false;
        self.views.clear();
        match LIBRARY.get(i) {
            Some(_) if i == SEARCH => {
                self.side = false;
                self.push(What::Search, "Search".into(), None);
                if !self.query.is_empty() {
                    self.search();
                }
            }
            Some(_) if i == QUEUE => {
                self.push(What::Queue, "Queue".into(), None);
                self.views[0].sel = self.now.st.index;
            }
            Some((t, _)) if i == DOWNLOADS => self.open((*t).into(), Source::Local(String::new())),
            Some((t, id)) => self.open((*t).into(), Source::browse(id)),
            None => {
                if let Some(p) = self.playlists.get(i - LIBRARY.len()).cloned() {
                    self.open(p.title, Source::browse(&p.id));
                } else {
                    self.open_side(0);
                }
            }
        }
    }

    fn back(&mut self) {
        if self.full {
            self.full = false;
        } else if self.views.len() > 1 {
            self.views.pop();
        } else {
            self.side = true;
        }
    }

    fn search(&mut self) {
        if self.query.trim().is_empty() {
            return;
        }
        self.views.truncate(1);
        let src = Source::Search(self.query.trim().into(), self.filter);
        self.next_id += 1;
        let v = &mut self.views[0];
        // A new id makes answers to the previous query recognizable as stale.
        (v.id, v.src) = (self.next_id, Some(src));
        self.reload();
    }

    fn reload(&mut self) {
        let v = self.views.last_mut().unwrap();
        if v.src.is_some() {
            (v.items, v.sel, v.top, v.cont, v.feed) = (vec![], 0, 0, None, false);
            self.next_id += 1;
            v.id = self.next_id;
            self.load(false);
        }
    }

    fn load(&mut self, more: bool) {
        let v = self.views.last_mut().unwrap();
        let Some(src) = v.src.clone() else { return };
        v.loading = true;
        v.error = None;
        let cont = v.cont.take();
        request(&self.now, v.id, src, if more { cont } else { None });
    }

    fn page(&mut self, id: u64, more: bool, res: Result<Page, String>) {
        let Some(v) = self.views.iter_mut().find(|v| v.id == id) else { return };
        v.loading = false;
        let p = match res {
            Ok(p) => p,
            Err(e) => {
                v.error = Some(e);
                return;
            }
        };
        if !more {
            v.editable = p.editable;
            if !p.title.is_empty() && v.what == What::Page && !v.title.contains(" · ") {
                v.title = p.title;
            }
        }
        let fed = if v.feed && more { songs(&p.items) } else { vec![] };
        let empty = p.items.is_empty();
        v.items.extend(p.items);
        v.cont = p.cont.filter(|_| !empty && v.items.len() < MAX_ITEMS);
        if !more {
            v.sel = first(&v.items);
        }
        // Whole collections load right away so that playing one queues all of it.
        if v.src.as_ref().is_some_and(Source::is_collection)
            && let Some(c) = v.cont.take()
        {
            v.loading = true;
            request(&self.now, id, v.src.clone().unwrap(), Some(c));
        } else {
            v.feed = false;
        }
        if !fed.is_empty() {
            self.now.send(Cmd::Enqueue { items: fed, next: false });
        }
    }

    fn step(&mut self, by: isize) {
        if self.side {
            let n = LIBRARY.len() + self.playlists.len();
            self.side_sel = self.side_sel.saturating_add_signed(by).min(n - 1);
            return;
        }
        let items = self.items();
        if items.is_empty() {
            return;
        }
        let ok = |i: usize| items[i].kind != Kind::Header;
        let want = self.view().sel.min(items.len() - 1).saturating_add_signed(by).min(items.len() - 1);
        // Headers cannot be selected: continue in the direction of travel, else turn back.
        let down = (want..items.len()).find(|i| ok(*i));
        let up = (0..=want).rev().find(|i| ok(*i));
        let sel = if by >= 0 { down.or(up) } else { up.or(down) }.unwrap_or(want);
        let near_end = sel + self.rows >= items.len();
        let v = self.views.last_mut().unwrap();
        v.sel = sel;
        if near_end && v.cont.is_some() && !v.loading {
            self.load(true);
        }
    }

    // ---------------------------------------------------------------- drawing

    /// Which of (visualizer, lyrics) is on screen at this size.
    fn visible(&self, a: Rect) -> (bool, bool) {
        let shown = self.full || a.width >= 100;
        (shown && matches!(self.pane, Pane::Both | Pane::Viz), shown && matches!(self.pane, Pane::Both | Pane::Lyrics))
    }

    fn draw(&mut self, f: &mut Frame) {
        self.now.paint(f, f.area());
        self.now.clear_zones();
        let [body, bar] = Layout::vertical([Constraint::Min(0), Constraint::Length(5)]).areas(f.area());
        let (viz, lyr) = self.visible(f.area());
        if self.full {
            self.draw_now(f, body, viz, lyr);
        } else {
            let side = if body.width >= 70 { 24 } else { 0 };
            let right = if viz || lyr { body.width * 36 / 100 } else { 0 };
            let [s, m, r] = Layout::horizontal([Constraint::Length(side), Constraint::Min(0), Constraint::Length(right)]).areas(body);
            if side > 0 {
                self.draw_side(f, s);
            } else if self.side {
                self.draw_side(f, m);
            }
            if side > 0 || !self.side {
                self.draw_main(f, m);
            }
            if right > 0 {
                self.draw_now(f, r, viz, lyr);
            }
        }
        self.draw_bar(f, bar);
        self.draw_popup(f);
    }

    fn draw_now(&self, f: &mut Frame, a: Rect, viz: bool, lyr: bool) {
        let split = match (viz, lyr) {
            (true, true) => a.height * if self.full { 40 } else { 35 } / 100,
            (true, false) => a.height,
            _ => 0,
        };
        let [v, l] = Layout::vertical([Constraint::Length(split), Constraint::Min(0)]).areas(a);
        if viz {
            let b = frame("Visualizer", false);
            let i = b.inner(v);
            f.render_widget(b, v);
            if self.now.st.cast.is_empty() {
                self.now.draw_viz(f, i);
            } else {
                note(f, i, &format!("♪ playing on {}", self.now.st.cast));
            }
        }
        if lyr {
            let b = frame("Lyrics", false);
            let i = b.inner(l);
            f.render_widget(b, l);
            self.now.draw_lyrics(f, i);
        }
    }

    fn draw_side(&mut self, f: &mut Frame, a: Rect) {
        self.now.zone(a, Hit::SidePane);
        let b = frame("MuseX", self.side);
        let i = b.inner(a);
        f.render_widget(b, a);
        // Row LIBRARY.len() is a blank separator, not an entry.
        let row_of = |n: usize| n + usize::from(n >= LIBRARY.len());
        let h = i.height as usize;
        self.side_top = scroll(self.side_top, row_of(self.side_sel), h);
        let names = LIBRARY.iter().map(|l| l.0).chain(self.playlists.iter().map(|p| p.title.as_str()));
        for (n, name) in names.enumerate() {
            let Some(y) = row_of(n).checked_sub(self.side_top).filter(|y| *y < h) else { continue };
            let st = match n == self.side_sel {
                true if self.side => Style::new().fg(theme::current().selected).bg(accent()),
                true => Style::new().fg(accent()).bold(),
                false if n >= LIBRARY.len() => Style::new().fg(soft()),
                false => Style::new(),
            };
            let r = Rect { y: i.y + y as u16, height: 1, ..i };
            self.now.zone(r, Hit::Side(n));
            f.render_widget(Paragraph::new(format!(" {}", fit(name, (i.width as usize).saturating_sub(1)))).style(st), r);
        }
    }

    fn draw_main(&mut self, f: &mut Frame, a: Rect) {
        self.now.zone(a, Hit::List);
        let v = self.view();
        let n = self.items().iter().filter(|i| i.kind == Kind::Song).count();
        let count = if n > 0 && (v.what == What::Queue || v.src.as_ref().is_some_and(Source::is_collection)) { format!(" · {n} songs") } else { String::new() };
        let dots = if v.loading && !v.items.is_empty() { " …" } else { "" };
        let b = frame(&format!("{}{count}{dots}", v.title), !self.side);
        let mut i = b.inner(a);
        f.render_widget(b, a);
        if v.what == What::Search && i.height > 3 {
            let cur = if self.typing { "▏" } else { "" };
            let hint = if self.query.is_empty() && !self.typing { "press / to type" } else { "" };
            f.render_widget(Paragraph::new(Line::from(vec![" / ".fg(accent()).bold(), self.query.as_str().into(), cur.fg(accent()), hint.fg(dim())])), Rect { height: 1, ..i });
            self.now.zone(Rect { height: 1, ..i }, Hit::Query);
            let mut tabs: Vec<Segment> = vec![(" ".into(), None)];
            for (n, x) in Filter::ALL.into_iter().enumerate() {
                let st = if x == self.filter { Style::new().fg(accent()).bold().add_modifier(Modifier::UNDERLINED) } else { Style::new().fg(dim()) };
                tabs.extend([(Span::styled(format!("{x:?}"), st), Some(Hit::Tab(n))), ("  ".into(), None)]);
            }
            tabs.push(("[ ]".fg(dim()), None));
            self.now.segments(f, Rect { y: i.y + 1, height: 1, ..i }, tabs);
            i = Rect { y: i.y + 3, height: i.height - 3, ..i };
        }
        self.rows = i.height as usize;
        let (sel, top) = (self.view().sel.min(self.items().len().saturating_sub(1)), scroll(self.view().top, self.view().sel, self.rows));
        self.views.last_mut().unwrap().top = top;
        let v = self.view();
        if self.items().is_empty() {
            let t = match (&v.error, v.loading, v.what) {
                (Some(e), ..) => e.as_str(),
                (_, true, _) => "loading…",
                _ if self.local() => "no downloads yet; press d on a song, album or playlist",
                (_, _, What::Queue) => "the queue is empty; press e on a song to add it",
                (_, _, What::Search) if v.src.is_none() => "",
                _ => "nothing here",
            };
            return note(f, i, t);
        }
        let playing = self.now.st.track.as_ref().map(|t| t.id.as_str()).unwrap_or("");
        for (y, (n, it)) in self.items().iter().enumerate().skip(top).take(self.rows).enumerate() {
            let r = Rect { y: i.y + y as u16, height: 1, ..i };
            self.now.zone(r, Hit::Row(n));
            let here = if v.what == What::Queue { n == self.now.st.index } else { it.kind == Kind::Song && it.id == playing };
            let mut l = row(it, i.width as usize, here, self.marks.contains(&it.id));
            if n == sel && !self.side && !self.typing {
                let st = Style::new().fg(theme::current().selected).bg(accent());
                // Every part has a color of its own, which would be hard to read here.
                l.spans.iter_mut().for_each(|s| s.style = s.style.patch(st));
                l = l.patch_style(st);
            }
            f.render_widget(Paragraph::new(l), r);
        }
    }

    fn draw_bar(&self, f: &mut Frame, a: Rect) {
        let s = &self.now.st;
        let mut q = vec![];
        if s.downloading > 0 {
            q.push(format!("↓ {} left", s.downloading));
        }
        if !s.phone.is_empty() {
            q.push(format!("{} connected", s.phone));
        }
        q.extend([s.quality.clone(), "? help".into()].into_iter().filter(|x| !x.is_empty()));
        let q = q.join(" · ");
        let b = frame("", false).title_bottom(Line::from(format!(" {q} ").fg(dim())).right_aligned());
        let i = b.inner(a);
        f.render_widget(b, a);
        self.now.zone(a, Hit::Bar);
        let help = (q.chars().count() as u16 + 4).min(a.width);
        self.now.zone(Rect { x: a.right() - help, y: a.bottom() - 1, width: help, height: 1 }, Hit::Help);
        if i.height < 3 {
            return;
        }
        let w = i.width as usize;
        let line = |n: u16| Rect { y: i.y + n, height: 1, ..i };
        let mut top: Vec<Segment> = vec![
            (" «".into(), Some(Hit::Cmd(Cmd::Prev))),
            (Span::raw(format!(" {} ", self.now.icon())).fg(accent()), Some(Hit::Cmd(Cmd::Toggle))),
            ("»  ".into(), Some(Hit::Cmd(Cmd::Next))),
        ];
        match &s.track {
            Some(t) => {
                top.push((t.title.clone().bold(), None));
                for (n, (text, id)) in [(&t.sub, &t.artist_id), (&t.album, &t.album_id)].into_iter().filter(|x| !x.0.is_empty()).enumerate() {
                    top.push((if n == 0 { "  " } else { " · " }.fg(soft()), None));
                    top.push((text.clone().fg(soft()), (!id.is_empty()).then(|| Hit::Goto(id.clone(), text.clone()))));
                }
            }
            None => top.push(("Nothing playing".fg(dim()), None)),
        }
        self.now.segments(f, line(0), top);
        self.now.draw_progress(f, Rect { x: i.x + 1, width: i.width.saturating_sub(2), ..line(1) });
        match &self.now.toast {
            Some((t, _)) => f.render_widget(Paragraph::new(format!(" {}", fit(t, w.saturating_sub(1)))).fg(theme::current().warning), line(2)),
            None => {
                let mut l = self.now.flags(w < 70);
                l.insert(0, (" ".into(), None));
                let on = if s.cast.is_empty() { "⇱ devices".fg(dim()) } else { format!("⇱ {}", s.cast).fg(accent()).bold() };
                l.extend([("  ".into(), None), (on, Some(Hit::PopupKey(KeyCode::Char('C'))))]);
                self.now.segments(f, line(2), l);
            }
        }
    }

    fn draw_popup(&self, f: &mut Frame) {
        let Some(p) = &self.popup else { return };
        let gray = Style::new().fg(dim());
        let heading;
        let field = |s: &str| Line::from(vec![" ".into(), s.to_string().into(), "▏".fg(accent())]);
        let enter = Some(KeyCode::Enter);
        // Title, lines, highlighted line, and the key a click on the last line stands for.
        let (title, lines, mark, last) = match p {
            Popup::Help => ("Keys", HELP.iter().map(|(k, d)| Line::from(vec![format!(" {k:>14}  ").fg(accent()), (*d).into()])).collect(), None, None),
            Popup::NewPlaylist { name, .. } => ("New playlist (private)", vec![field(name), Line::raw(""), Line::styled(" enter create · esc cancel", gray)], None, enter),
            Popup::Rename { name, .. } => ("Rename playlist", vec![field(name), Line::raw(""), Line::styled(" enter rename · esc cancel", gray)], None, enter),
            Popup::Delete { title, .. } => ("Delete playlist", vec![format!(" Delete \"{title}\" from your account?").into(), Line::raw(""), Line::styled(" y delete · any other key cancels", gray)], None, Some(KeyCode::Char('y'))),
            Popup::Menu { title, sel, actions } => {
                let key = |c: &KeyCode| if let KeyCode::Char(c) = c { c.to_string() } else { "↵".into() };
                (title.as_str(), actions.iter().map(|(n, k)| Line::from(format!(" {n:<24}{:>3} ", key(k)))).collect(), Some(*sel), None)
            }
            Popup::Lyrics { song, query, typing, found, sel } => {
                let mut l = vec![Line::from(" ↺ choose automatically")];
                match found {
                    None => l.push(Line::styled(" searching…", gray)),
                    Some(f) if f.is_empty() => l.push(Line::styled(" nothing found; press / to change the search", gray)),
                    Some(f) => l.extend(f.iter().map(|x| {
                        let kind = if x.synced { "♪ synced" } else { "  text  " };
                        Line::from(format!(" {kind} {:>5} {} {} ", clock(x.dur as u64), fit(&format!("{} – {}", x.title, x.artist), 38), x.source))
                    })),
                }
                heading = format!("Lyrics ({}): {query}{}", clock(song.dur as u64), if *typing { "▏" } else { "  [/ edit]" });
                (heading.as_str(), l, Some(*sel), None)
            }
            Popup::NewTheme { name, base } => {
                heading = format!("New theme, starting from {}", if base.is_empty() { theme::DEFAULT } else { base });
                (heading.as_str(), vec![field(name), Line::raw(""), Line::styled(" enter create · esc cancel", gray)], None, enter)
            }
            Popup::InstallTheme { from } => {
                // The end is what one is typing or has just pasted.
                let shown: String = from.chars().skip(from.chars().count().saturating_sub(60)).collect();
                ("Install a theme: file or https link", vec![field(&shown), Line::raw(""), Line::styled(" enter install · esc cancel", gray)], None, enter)
            }
            Popup::Themes { list, open, sel } => {
                let s = &self.now.st;
                let now = if s.theme.is_empty() { theme::DEFAULT } else { &s.theme };
                let dot = |on: bool| if on { "●" } else { "○" };
                let l = theme_rows(list, open).into_iter().map(|r| match r {
                    ThemeRow::Cover => Line::from(format!(" {} colors from the cover art: {}", dot(s.cover_colors), if s.cover_colors { "on" } else { "off" })),
                    ThemeRow::Folder(f) => {
                        let n = list.iter().filter(|t| t.folder == Folder::ALL[f]).count();
                        let used = list.iter().any(|t| t.folder == Folder::ALL[f] && t.name == now);
                        let mark = if used && !open[f] { format!("  ● {now}") } else { String::new() };
                        Line::from(format!(" {} {} ({n}){mark}", if open[f] { "▾" } else { "▸" }, Folder::ALL[f].title())).bold()
                    }
                    ThemeRow::Hint(f) => Line::styled(format!("     {}", Folder::ALL[f].hint()), gray),
                    ThemeRow::Theme(i) => {
                        let t = &list[i];
                        let mut v = vec![Span::raw(format!("   {} {} ", dot(t.name == now), fit(&t.name, 20)))];
                        match &t.theme {
                            Ok(c) => v.extend([c.accent, c.bars[0], c.bars[1], c.bars[2], c.soft, c.dim].map(|x| Span::styled("███", Style::new().fg(x).bg(c.background)))),
                            Err(_) => v.push("has a mistake".fg(theme::current().warning)),
                        }
                        if !t.author.is_empty() {
                            v.push(format!(" by {}", fit(&t.author, 14)).into());
                        }
                        Line::from(v)
                    }
                });
                ("Themes  [n make your own · i install]", l.collect(), Some(*sel), None)
            }
            Popup::Devices { found, sel } => {
                let s = &self.now.st;
                let dot = |on: bool| if on { "●" } else { "○" };
                let phones = match (s.receive, s.phone.as_str(), s.code.as_str()) {
                    (false, ..) => "off".into(),
                    (true, "", "") => "on".into(),
                    (true, "", c) => format!("on · TV code {c}"),
                    (true, p, _) => format!("on · {p} connected"),
                };
                let mut l = vec![Line::from(format!(" {} let phones play here: {phones}", dot(s.receive))), Line::from(format!(" {} this computer", dot(s.cast.is_empty())))];
                match found {
                    None => l.push(Line::styled(" searching for devices…", gray)),
                    Some(Err(e)) => l.push(Line::styled(format!(" {e}"), gray)),
                    Some(Ok(v)) if v.is_empty() => l.push(Line::styled(" no Chromecast or Google TV found; r searches again", gray)),
                    Some(Ok(v)) => l.extend(v.iter().map(|d| Line::from(format!(" {} {}  {}", dot(d.name == s.cast), d.name, d.model)))),
                }
                ("Play on", l, Some(*sel), None)
            }
            Popup::AddTo { sel, .. } => {
                let names = std::iter::once(" + New playlist…".to_string()).chain(self.playlists.iter().map(|p| format!(" {}", p.title)));
                ("Add to playlist", names.map(Line::from).collect::<Vec<_>>(), Some(*sel), None)
            }
        };
        let a = f.area();
        let w = if matches!(p, Popup::Menu { .. }) { 34 } else { 66 }.min(a.width);
        // Folders open and close under the mouse, so that popup must not change its size.
        let rows = if matches!(p, Popup::Themes { .. }) { 30 } else { lines.len() as u16 };
        let h = (rows + 2).min(a.height);
        let r = Rect { x: a.x + (a.width - w) / 2, y: a.y + (a.height - h) / 2, width: w, height: h };
        let b = frame(title, true);
        let i = b.inner(r);
        self.now.zone(a, Hit::Backdrop);
        self.now.zone(r, Hit::Popup);
        let end = lines.len().saturating_sub(1);
        f.render_widget(Clear, r);
        self.now.paint(f, r);
        f.render_widget(b, r);
        let most = lines.len().saturating_sub(i.height as usize);
        let skip = mark.map_or(0, |m| scroll(0, m, i.height as usize)).min(most);
        for (y, (n, l)) in lines.into_iter().enumerate().skip(skip).take(i.height as usize).enumerate() {
            let st = if mark == Some(n) { Style::new().fg(theme::current().selected).bg(accent()) } else { Style::new() };
            let r = Rect { y: i.y + y as u16, height: 1, ..i };
            if mark.is_some() {
                self.now.zone(r, Hit::PopupRow(n));
            } else if let Some(k) = last.filter(|_| n == end) {
                self.now.zone(r, Hit::PopupKey(k));
            }
            f.render_widget(Paragraph::new(l).style(st), r);
        }
    }
}

fn request(now: &Now, view: u64, src: Source, cont: Option<Cont>) {
    let (yt, tx) = (now.yt.clone(), now.tx.clone());
    std::thread::spawn(move || {
        let res = yt.page(&src, cont.as_ref());
        crate::daemon::trim_heap();
        tx.send(Ui::Page { view, more: cont.is_some(), res })
    });
}

fn first(items: &[Item]) -> usize {
    items.iter().position(|i| i.kind != Kind::Header).unwrap_or(0)
}

/// Keep `sel` visible, with some context around it.
fn scroll(top: usize, sel: usize, h: usize) -> usize {
    let pad = 2.min(h.saturating_sub(1) / 2);
    top.min(sel.saturating_sub(pad)).max((sel + pad + 1).saturating_sub(h))
}

fn frame(title: &str, focus: bool) -> Block<'static> {
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(if focus { accent() } else { dim() }));
    if title.is_empty() { b } else { b.title(Span::raw(format!(" {title} ")).bold()) }
}

fn row(it: &Item, w: usize, playing: bool, saved: bool) -> Line<'static> {
    let w = w.saturating_sub(1);
    let tag = match it.kind {
        Kind::Header => return Line::from(format!(" {}", fit(&it.title, w))).fg(accent()).bold(),
        Kind::Link => return Line::from(format!("   {} ›", it.title)).fg(dim()),
        Kind::Song if playing => " ▶ ",
        Kind::Song if saved => " ↓ ",
        Kind::Song => "   ",
        _ if saved => " ⇩ ",
        Kind::Album => " ◉ ",
        Kind::Artist => " ☺ ",
        Kind::Playlist => " ≡ ",
    };
    let room = w.saturating_sub(3);
    let head = if playing { Span::raw(tag).fg(accent()) } else { Span::raw(tag).fg(dim()) };
    let title = |n: usize| {
        let s = Span::raw(fit(&it.title, n));
        if playing { s.fg(accent()).bold() } else { s }
    };
    if it.kind != Kind::Song {
        let t = room * 55 / 100;
        return Line::from(vec![head, title(t), "  ".into(), Span::raw(fit(&it.sub, room.saturating_sub(t + 2))).fg(dim())]);
    }
    let time = if it.dur > 0 { format!("{:>7}", clock(it.dur as u64)) } else { " ".repeat(7) };
    let room = room.saturating_sub(7);
    let album = if room >= 75 { room * 25 / 100 } else { 0 };
    let artist = room * 32 / 100;
    let t = room.saturating_sub(album + artist + 2 + if album > 0 { 2 } else { 0 });
    let mut v = vec![head, title(t), "  ".into(), Span::raw(fit(&it.sub, artist)).fg(soft())];
    if album > 0 {
        v.extend(["  ".into(), Span::raw(fit(&it.album, album)).fg(dim())]);
    }
    v.push(Span::raw(time).fg(dim()));
    Line::from(v)
}
