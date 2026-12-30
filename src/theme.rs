//! Colors: built-in themes, the user's own, and colors taken from cover art.
//! All themes use the same text format; whatever a theme leaves out is derived from the rest.
use crate::model::*;
use ratatui::style::Color;
use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub accent: Color,
    pub text: Color,
    /// Less important text, such as artists.
    pub soft: Color,
    /// Least important: borders, hints.
    pub dim: Color,
    /// Text on the accent color.
    pub selected: Color,
    pub background: Color,
    pub warning: Color,
    pub heart: Color,
    /// Visualizer, from bottom to top.
    pub bars: [Color; 3],
}

pub const DEFAULT: &str = "purple";

/// How the picker groups themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    /// Well-known terminal color schemes.
    Defaults,
    /// Designed for MuseX.
    Official,
    /// Made by others and installed.
    Community,
    /// Made by the user.
    Custom,
}

impl Folder {
    pub const ALL: [Folder; 4] = [Folder::Defaults, Folder::Official, Folder::Community, Folder::Custom];

    pub fn title(self) -> &'static str {
        match self {
            Folder::Defaults => "Defaults",
            Folder::Official => "MuseX Official",
            Folder::Community => "Community",
            Folder::Custom => "Custom",
        }
    }

    /// Shown while there is nothing in it.
    pub fn hint(self) -> &'static str {
        match self {
            Folder::Community => "press i to install a theme from a file or link",
            _ => "press n on any theme to make your own from it",
        }
    }
}

use Folder::{Defaults, Official};

const BUILT_IN: &[(Folder, &str, &str)] = &[
    (Defaults, "catppuccin", "accent=#cba6f7\ntext=#cdd6f4\nsoft=#a6adc8\ndim=#6c7086\nbackground=#1e1e2e\nwarning=#f9e2af\nheart=#f38ba8\nbars=#89b4fa #cba6f7 #f5c2e7"),
    (Defaults, "dracula", "accent=#ff79c6\ntext=#f8f8f2\nsoft=#bfc3d9\ndim=#6272a4\nbackground=#282a36\nwarning=#f1fa8c\nheart=#ff5555\nbars=#8be9fd #bd93f9 #ff79c6"),
    (Defaults, "gruvbox", "accent=#fabd2f\ntext=#ebdbb2\nsoft=#bdae93\ndim=#7c6f64\nbackground=#282828\nwarning=#fe8019\nheart=#fb4934\nbars=#8ec07c #fabd2f #fb4934"),
    (Defaults, "nord", "accent=#88c0d0\ntext=#eceff4\nsoft=#d8dee9\ndim=#66718a\nbackground=#2e3440\nwarning=#ebcb8b\nheart=#bf616a\nbars=#5e81ac #88c0d0 #a3be8c"),
    (Defaults, "tokyo-night", "accent=#7aa2f7\ntext=#c0caf5\nsoft=#a9b1d6\ndim=#565f89\nbackground=#1a1b26\nwarning=#e0af68\nheart=#f7768e\nbars=#7dcfff #7aa2f7 #bb9af7"),
    // These keep the terminal's own background.
    (Official, DEFAULT, "accent=magenta\nbars=#5a6eff #c850f0 #ff5a78"),
    (Official, "ocean", "accent=#4cc2ff\nbars=#2563eb #22b8e6 #7ff0dc"),
    (Official, "forest", "accent=#7bd88f\nbars=#1f8a5b #7bd88f #e3e86b"),
    (Official, "sunset", "accent=#ff9d5c\nbars=#d6336c #ff7a45 #ffd45e"),
    (Official, "rose", "accent=#ff8fb8\nbars=#a855f7 #ff6fa5 #ffc2d4"),
    (Official, "mint", "accent=#5eead4\nbars=#0e7490 #2dd4bf #bbf7d0"),
    (Official, "mono", "accent=#e6e6e6\nheart=#e6e6e6\nwarning=#e6e6e6\nbars=#6b6b6b #a8a8a8 #f2f2f2"),
    // Old screens and machines.
    (Official, "retro", "accent=#ffb000\ntext=#ffc65c\nsoft=#d08f1e\ndim=#8a5c10\nbackground=#140c02\nwarning=#ffe0a0\nheart=#ff6a1f\nbars=#8a4b00 #ffb000 #ffe9b0"),
    (Official, "phosphor", "accent=#4dff7c\ntext=#8df5a5\nsoft=#4bb868\ndim=#2c7a42\nbackground=#020d05\nwarning=#d6ff8a\nheart=#c8ffd4\nbars=#0f6b2c #2fe063 #c8ffd4"),
    (Official, "arcade", "accent=#ffe600\ntext=#f4f4ff\nsoft=#8fd3ff\ndim=#5a5fd0\nbackground=#05051a\nwarning=#ff9f1c\nheart=#ff2e4d\nbars=#2743ff #ff3dbb #ffe600"),
    // Cyberpunk.
    (Official, "cyber-edge", "accent=#fcee0a\ntext=#e8f7f8\nsoft=#5ce1e6\ndim=#7c7a2c\nbackground=#0c0c10\nwarning=#ff5a36\nheart=#ff003c\nbars=#ff003c #fcee0a #00f0ff"),
    (Official, "cyber-neon", "accent=#ff2bd6\ntext=#f3e6ff\nsoft=#3df2ff\ndim=#7a4aa8\nbackground=#120622\nwarning=#ffd23f\nheart=#ff3864\nbars=#00e5ff #8a3dff #ff2bd6"),
    (Official, "cyber-acid", "accent=#b6ff00\ntext=#e4f5d5\nsoft=#84c98b\ndim=#4a7a3c\nbackground=#070c08\nwarning=#ffe14d\nheart=#ff3d81\nbars=#00a86b #b6ff00 #f4ff8a"),
    (Official, "cyber-crimson", "accent=#ff4152\ntext=#ffe3e0\nsoft=#d99a96\ndim=#8f4048\nbackground=#120508\nwarning=#ffb347\nheart=#ffd0d0\nbars=#6b0f2a #ff2a3f #ff9e4a"),
    (Official, "cyber-ice", "accent=#7de3ff\ntext=#e6f1ff\nsoft=#a7b4e8\ndim=#566aa8\nbackground=#070b1a\nwarning=#ffd166\nheart=#ff5fa2\nbars=#4b3dff #4cb8ff #e3fbff"),
    // Moods.
    (Official, "vaporwave", "accent=#ff8ad8\ntext=#f7e9ff\nsoft=#8ee6f0\ndim=#7d6bb0\nbackground=#241a3e\nwarning=#fff3a3\nheart=#ff6b9d\nbars=#5ee7e7 #b48cff #ff8ad8"),
    (Official, "synthwave", "accent=#ff9142\ntext=#ffeaf4\nsoft=#d79be0\ndim=#8152a0\nbackground=#1c0f33\nwarning=#ffe066\nheart=#ff4f8b\nbars=#7b2ff7 #ff3f9a #ffc145"),
    (Official, "aurora", "accent=#6ff2b4\ntext=#e4f4f1\nsoft=#9fc4d4\ndim=#4f7488\nbackground=#08171f\nwarning=#f6e58d\nheart=#ff8fab\nbars=#7c5cff #37d6b0 #c6ff9e"),
    (Official, "midnight", "accent=#a9b8ff\ntext=#dfe3f5\nsoft=#99a1c4\ndim=#565d84\nbackground=#090b14\nwarning=#e8c78a\nheart=#ec7fa0\nbars=#2f3f8f #7086f0 #dbe2ff"),
    (Official, "vinyl", "accent=#ee5c48\ntext=#f1e7d3\nsoft=#bfb29b\ndim=#786d5e\nbackground=#151312\nwarning=#e6b450\nheart=#ee5c48\nbars=#8c2f25 #ee5c48 #f1e7d3"),
    (Official, "coffee", "accent=#e0a872\ntext=#f0e2d2\nsoft=#c4a88e\ndim=#836a57\nbackground=#1f1612\nwarning=#f0cf80\nheart=#e2725b\nbars=#7a4a2b #d0915a #f7e3c4"),
    (Official, "paper", "accent=#9a3fb5\ntext=#2b2b2b\nsoft=#5a5a5a\ndim=#9a958a\nbackground=#f7f3e9\nwarning=#a85b00\nheart=#c62839\nbars=#3b6fd4 #9a3fb5 #d6336c"),
    (Official, "sakura", "accent=#c2336f\ntext=#43303a\nsoft=#7a5867\ndim=#a88595\nbackground=#fff1f5\nwarning=#a65300\nheart=#d61f4e\nbars=#8fb573 #ee7fa8 #c2336f"),
];

static NOW: LazyLock<RwLock<Theme>> = LazyLock::new(|| RwLock::new(load(DEFAULT).unwrap()));

pub fn current() -> Theme {
    *NOW.read().unwrap()
}
pub fn set(t: Theme) {
    *NOW.write().unwrap() = if truecolor() { t } else { t.map(to_256) };
}
pub fn accent() -> Color {
    current().accent
}
pub fn dim() -> Color {
    current().dim
}
pub fn soft() -> Color {
    current().soft
}

fn truecolor() -> bool {
    static T: LazyLock<bool> = LazyLock::new(|| std::env::var("COLORTERM").is_ok_and(|c| c.contains("truecolor") || c.contains("24bit")));
    *T
}

/// Nearest entry of the 6x6x6 cube, for terminals without full color.
fn to_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    let q = |v: u8| if v < 48 { 0 } else { (v.saturating_sub(35) / 40).min(5) };
    Color::Indexed(16 + 36 * q(r) + 6 * q(g) + q(b))
}

impl Theme {
    fn map(self, f: impl Fn(Color) -> Color) -> Self {
        Theme {
            accent: f(self.accent),
            text: f(self.text),
            soft: f(self.soft),
            dim: f(self.dim),
            selected: f(self.selected),
            background: f(self.background),
            warning: f(self.warning),
            heart: f(self.heart),
            bars: self.bars.map(f),
        }
    }

    /// Visualizer color at a height from 0 to 1.
    pub fn bar(&self, t: f32) -> Color {
        let [a, b, c] = self.bars;
        let (from, to, k) = if t < 0.5 { (a, b, t * 2.0) } else { (b, c, t * 2.0 - 1.0) };
        match (from, to) {
            (Color::Rgb(r, g, b), Color::Rgb(x, y, z)) => {
                let m = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * k) as u8;
                Color::Rgb(m(r, x), m(g, y), m(b, z))
            }
            _ => self.bars[((t * 3.0) as usize).min(2)],
        }
    }

    /// This theme recolored to go with a cover.
    pub fn with_cover(self, rgb: (u8, u8, u8)) -> Self {
        let (h, s, l) = hsl(rgb);
        let light = matches!(self.background, Color::Rgb(r, g, b) if luminance((r, g, b)) > 0.4);
        // Near-gray covers stay gray; pushing them would invent a color.
        let s = if s < 0.12 { s } else { s.clamp(0.45, 0.9) };
        let mut l = if light { l.min(0.45) } else { l.clamp(0.6, 0.8) };
        let back = match self.background {
            Color::Rgb(r, g, b) => (r, g, b),
            _ => (24, 24, 24),
        };
        // Blue looks much darker than yellow of the same lightness.
        while contrast(rgb_of(h, s, l), back) < 4.5 && (0.05..0.95).contains(&l) {
            l += if light { -0.02 } else { 0.02 };
        }
        let c = rgb_of(h, s, l);
        Theme { accent: color(c), selected: readable_on(c), bars: bars_from(c), ..self }
    }
}

fn color((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

fn readable_on(c: (u8, u8, u8)) -> Color {
    if luminance(c) > 0.18 { Color::Rgb(16, 16, 16) } else { Color::Rgb(250, 250, 250) }
}

/// Text, soft, dim and warning colors that can be read on a background.
fn on_background(b: (u8, u8, u8)) -> [Color; 4] {
    let light = luminance(b) > 0.18;
    let ink = if light { (16, 16, 16) } else { (250, 250, 250) };
    let mix = |part: f32| {
        let m = |x: u8, y: u8| (x as f32 * part + y as f32 * (1.0 - part)) as u8;
        color((m(ink.0, b.0), m(ink.1, b.1), m(ink.2, b.2)))
    };
    [mix(0.92), mix(0.72), mix(0.45), color(if light { (110, 60, 0) } else { (255, 209, 102) })]
}

fn bars_from(c: (u8, u8, u8)) -> [Color; 3] {
    let (h, s, l) = hsl(c);
    [rgb_of(h - 45.0, s, l * 0.72), c, rgb_of(h + 35.0, s, (l * 1.12).min(0.88))].map(color)
}

// ---------------------------------------------------------------- text format

/// `name = color` per line. Lines starting with # are comments.
fn parse(text: &str) -> Result<Theme, String> {
    parse_all(text).map(|t| t.0)
}

/// Also returns who made it.
fn parse_all(text: &str) -> Result<(Theme, String), String> {
    let mut author = String::new();
    let mut v: [Option<Color>; 8] = [None; 8];
    let mut bars = None;
    const KEYS: [&str; 8] = ["accent", "text", "soft", "dim", "selected", "background", "warning", "heart"];
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |m: String| format!("line {}: {m}", n + 1);
        let (k, val) = line.split_once(['=', ':']).ok_or_else(|| bad("expected something like accent = #ff8800".into()))?;
        let one = |s: &str| {
            let s = s.trim_matches(['"', '\'', ',']);
            if s.eq_ignore_ascii_case("none") {
                return Ok(Color::Reset);
            }
            let short = s.strip_prefix('#').filter(|h| h.len() == 3 && h.is_ascii()).map(|h| h.chars().flat_map(|c| [c, c]).collect::<String>());
            short.map_or(s.to_string(), |h| format!("#{h}")).parse::<Color>().map_err(|_| bad(format!("'{s}' is not a color; use #rrggbb, a name like cyan, or none")))
        };
        let k = k.trim().to_lowercase();
        if k == "author" {
            // Shown on screen, so nothing that could upset a terminal.
            author = val.trim().trim_matches('"').chars().filter(|c| !c.is_control()).take(40).collect();
        } else if k == "bars" {
            let c = val.split_whitespace().map(one).collect::<Result<Vec<_>, _>>()?;
            bars = Some(<[Color; 3]>::try_from(c).map_err(|_| bad("bars needs three colors, from bottom to top".into()))?);
        } else {
            let i = KEYS.iter().position(|x| *x == k).ok_or_else(|| bad(format!("unknown setting '{k}'; there are {}, bars, author", KEYS.join(", "))))?;
            v[i] = Some(one(val.trim())?);
        }
    }
    let accent = v[0].unwrap_or(Color::Magenta);
    let rgb = if let Color::Rgb(r, g, b) = accent { Some((r, g, b)) } else { None };
    // The terminal's own text colors only suit the terminal's own background.
    let [text, soft, dim, warning] = match v[5] {
        Some(Color::Rgb(r, g, b)) => on_background((r, g, b)),
        _ => [Color::Reset, Color::Gray, Color::DarkGray, Color::Yellow],
    };
    let t = Theme {
        accent,
        text: v[1].unwrap_or(text),
        soft: v[2].unwrap_or(soft),
        dim: v[3].unwrap_or(dim),
        selected: v[4].unwrap_or(rgb.map_or(Color::Black, readable_on)),
        background: v[5].unwrap_or(Color::Reset),
        warning: v[6].unwrap_or(warning),
        heart: v[7].unwrap_or(Color::Red),
        bars: bars.unwrap_or(rgb.map_or([accent; 3], bars_from)),
    };
    Ok((t, author))
}

fn write(t: &Theme) -> String {
    let c = |c: Color| if c == Color::Reset { "none".to_string() } else { c.to_string().to_lowercase() };
    let rows = [
        ("accent", c(t.accent), "highlights, selection, progress bar"),
        ("text", c(t.text), "normal text"),
        ("soft", c(t.soft), "artists and other secondary text"),
        ("dim", c(t.dim), "borders, hints, times"),
        ("selected", c(t.selected), "text on the highlighted row"),
        ("background", c(t.background), "none keeps the terminal's own"),
        ("warning", c(t.warning), "messages"),
        ("heart", c(t.heart), "liked songs"),
        ("bars", t.bars.map(c).join(" "), "visualizer: bottom, middle, top"),
    ];
    let mut s = String::from(
        "# A MuseX theme. Save this file to see changes at once in an open player.\n# Colors: #rrggbb, a terminal color such as cyan or lightred, or none.\n# Delete any line to have that color chosen for you; accent alone is enough.\n\n# your name, if you want to share it\n# author = \n",
    );
    for (k, v, about) in rows {
        s += &format!("\n# {about}\n{k} = {v}\n");
    }
    s
}

// ---------------------------------------------------------------- theme files

const MAX_SIZE: u64 = 64 << 10;

/// Custom themes lie here, installed ones in a folder of their own.
fn dir(f: Folder) -> PathBuf {
    let d = config_dir().join("themes");
    if f == Folder::Community { d.join("community") } else { d }
}

fn path(f: Folder, name: &str) -> PathBuf {
    dir(f).join(format!("{name}.theme"))
}

/// Where a custom or installed theme is.
pub fn file(name: &str) -> Option<PathBuf> {
    let ok = !name.is_empty() && !name.starts_with('.') && !name.contains('/');
    [Folder::Custom, Folder::Community].into_iter().map(|f| path(f, name)).find(|p| ok && p.is_file())
}

fn read(name: &str) -> Result<(Theme, String), String> {
    let name = if name.is_empty() { DEFAULT } else { name };
    if let Some((.., t)) = BUILT_IN.iter().find(|t| t.1 == name) {
        return parse_all(t);
    }
    let p = file(name).ok_or_else(|| format!("there is no theme '{name}'"))?;
    std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| parse_all(&t)).map_err(|e| format!("theme {name}, {e}"))
}

pub fn load(name: &str) -> Result<Theme, String> {
    read(name).map(|t| t.0)
}

pub struct Entry {
    pub folder: Folder,
    pub name: String,
    pub author: String,
    pub theme: Result<Theme, String>,
}

/// All themes, in the order of the folders.
pub fn all() -> Vec<Entry> {
    let mut v: Vec<(Folder, String)> = BUILT_IN.iter().map(|t| (t.0, t.1.to_string())).collect();
    for f in [Folder::Community, Folder::Custom] {
        let files = std::fs::read_dir(dir(f)).into_iter().flatten().flatten();
        let mut own: Vec<String> = files.filter_map(|e| e.file_name().to_str()?.strip_suffix(".theme").map(String::from)).collect();
        own.sort();
        // A name stands for one theme only, whatever was copied into the folders.
        v.extend(own.into_iter().filter(|n| file(n) == Some(path(f, n)) && BUILT_IN.iter().all(|t| t.1 != n)).map(|n| (f, n)));
    }
    v.into_iter()
        .map(|(folder, name)| {
            let (theme, author) = read(&name).map_or_else(|e| (Err(e), String::new()), |(t, a)| (Ok(t), a));
            Entry { folder, name, author, theme }
        })
        .collect()
}

fn folder_of(name: &str) -> Option<Folder> {
    all().iter().find(|e| e.name == name).map(|e| e.folder)
}

/// Turn what someone typed into a file name.
fn slug(name: &str) -> Result<String, String> {
    let s: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '-' }).take(40).collect();
    let s = s.trim_matches('-').to_string();
    match s.as_str() {
        "" => Err("a theme needs a name".into()),
        "new" | "cover" | "install" | "remove" => Err(format!("a theme cannot be called '{s}'")),
        _ => Ok(s),
    }
}

fn save(f: Folder, name: &str, text: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir(f)).and_then(|_| std::fs::write(path(f, name), text)).map_err(|e| format!("could not save the theme: {e}"))
}

/// Make a new theme that starts as a copy of `base`. Returns its final name.
pub fn create(name: &str, base: &str) -> Result<String, String> {
    let name = slug(name)?;
    if folder_of(&name).is_some() {
        return Err(format!("there is already a theme '{name}'"));
    }
    save(Folder::Custom, &name, &write(&load(base)?))?;
    Ok(name)
}

/// Add a theme from a file or an https link to the community folder, or update it there.
/// Returns its name, which comes from the file unless given.
pub fn install(from: &str, name: Option<&str>) -> Result<String, String> {
    let from = from.trim().trim_matches(['"', '\'']);
    let text = if from.starts_with("https://") {
        download(&raw_link(from))?
    } else if from.contains("://") {
        return Err("only https links are supported".into());
    } else {
        let p = match from.strip_prefix("~/") {
            Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest),
            None => from.into(),
        };
        let m = std::fs::metadata(&p).map_err(|e| format!("{from}: {e}"))?;
        if !m.is_file() || m.len() > MAX_SIZE {
            return Err(format!("{from} is not a theme file"));
        }
        std::fs::read_to_string(&p).map_err(|e| format!("{from}: {e}"))?
    };
    // Without any setting, every text of comments would pass.
    let empty = text.lines().all(|l| l.trim().is_empty() || l.trim().starts_with('#'));
    parse(&text).and_then(|_| if empty { Err("it is empty".into()) } else { Ok(()) }).map_err(|e| format!("that is not a MuseX theme ({e})"))?;
    let last = from.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let name = slug(name.unwrap_or(last.rsplit_once('.').map_or(last, |n| n.0)))?;
    match folder_of(&name) {
        None | Some(Folder::Community) => save(Folder::Community, &name, &text)?,
        Some(f) => return Err(format!("there is already a theme '{name}' in {}; install it under another name: musex theme install LINK NAME", f.title())),
    }
    Ok(name)
}

/// The file behind a GitHub page.
fn raw_link(url: &str) -> String {
    match url.strip_prefix("https://github.com/").and_then(|p| p.split_once("/blob/")) {
        Some((repo, file)) => format!("https://raw.githubusercontent.com/{repo}/{file}"),
        None => url.into(),
    }
}

fn download(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(15))).https_only(true).build().into();
    let mut r = agent.get(url).call().map_err(|e| format!("could not download the theme: {e}"))?;
    r.body_mut().with_config().limit(MAX_SIZE).read_to_string().map_err(|e| format!("could not download the theme: {e}"))
}

/// Remove an installed theme.
pub fn remove(name: &str) -> Result<(), String> {
    match folder_of(name) {
        Some(Folder::Community) => std::fs::remove_file(path(Folder::Community, name)).map_err(|e| e.to_string()),
        Some(Folder::Custom) => Err(format!("'{name}' is your own theme; delete {} if you no longer want it", path(Folder::Custom, name).display())),
        Some(_) => Err(format!("'{name}' is built in")),
        None => Err(format!("there is no theme '{name}'")),
    }
}

// ---------------------------------------------------------------- cover art

/// Main color of a song's cover.
pub fn cover(id: &str) -> Option<(u8, u8, u8)> {
    if let Some(c) = crate::store::cover(id) {
        return Some(c);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).build().into();
    // Small, and unlike the larger ones available for every song.
    let mut r = agent.get(format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", crate::store::safe(id))).call().ok()?;
    let jpg = r.body_mut().with_config().limit(1 << 20).read_to_vec().ok()?;
    let mut d = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(jpg));
    let px = d.decode().ok()?;
    let (w, h) = d.dimensions()?;
    if px.len() != w * h * 3 {
        return None;
    }
    // The cover is a square in the middle, with plain bars beside it.
    let x0 = w.saturating_sub(h) / 2;
    let square = px.as_chunks::<3>().0.chunks_exact(w).flat_map(|row| row[x0..(x0 + h).min(w)].iter().map(|p| (p[0], p[1], p[2])));
    main_color(square)
}

/// The most common hue, favoring vivid pixels as the eye does. Gray only if there is no color.
fn main_color(px: impl Iterator<Item = (u8, u8, u8)>) -> Option<(u8, u8, u8)> {
    const BINS: usize = 24;
    // Weight and weighted color sums.
    let mut bins = [[0f32; 4]; BINS];
    let (mut gray, mut n, mut vivid) = ([0f32; 3], 0f32, 0f32);
    for p in px {
        let (h, _, _) = hsl(p);
        let v = [p.0, p.1, p.2].map(|c| c as f32);
        let (max, min) = (v[0].max(v[1]).max(v[2]), v[0].min(v[1]).min(v[2]));
        n += 1.0;
        (0..3).for_each(|i| gray[i] += v[i]);
        let chroma = (max - min) / 255.0;
        if chroma > 0.15 {
            vivid += 1.0;
            let b = &mut bins[(h / 360.0 * BINS as f32) as usize % BINS];
            b[0] += chroma;
            (0..3).for_each(|i| b[i + 1] += v[i] * chroma);
        }
    }
    if n == 0.0 {
        return None;
    }
    if vivid / n < 0.02 {
        return Some((gray.map(|g| (g / n) as u8)).into());
    }
    // Neighbors count too, or a hue on the edge of two bins would lose.
    let near = |i: usize| [bins[(i + BINS - 1) % BINS], bins[i], bins[(i + 1) % BINS]];
    let score = |i: usize| near(i).iter().map(|b| b[0]).sum::<f32>() + bins[i][0];
    let best = (0..BINS).max_by(|a, b| score(*a).total_cmp(&score(*b)))?;
    let sum = near(best).iter().fold([0f32; 4], |a, b| std::array::from_fn(|i| a[i] + b[i]));
    Some(([1, 2, 3].map(|i| (sum[i] / sum[0]) as u8)).into())
}

// ---------------------------------------------------------------- color math

/// Hue in degrees, saturation and lightness from 0 to 1.
fn hsl((r, g, b): (u8, u8, u8)) -> (f32, f32, f32) {
    let [r, g, b] = [r, g, b].map(|c| c as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) / 2.0, max - min);
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let h = if max == r { (g - b) / d } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
    ((h * 60.0).rem_euclid(360.0), d / (1.0 - (2.0 * l - 1.0).abs()), l)
}

fn rgb_of(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let a = s * l.min(1.0 - l);
    let f = |n: f32| {
        let k = (n + h.rem_euclid(360.0) / 30.0) % 12.0;
        ((l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)) * 255.0).round() as u8
    };
    (f(0.0), f(8.0), f(4.0))
}

/// Perceived brightness, as defined for web accessibility.
fn luminance((r, g, b): (u8, u8, u8)) -> f32 {
    let [r, g, b] = [r, g, b].map(|c| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_themes_are_valid_readable_and_survive_copying() {
        for (i, (_, name, text)) in BUILT_IN.iter().enumerate() {
            assert!(BUILT_IN[..i].iter().all(|t| t.1 != *name) && slug(name).as_deref() == Ok(name), "{name}");
            let t = parse(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(parse(&write(&t)).unwrap(), t, "{name}");
            readable(name, &t);
        }
    }

    fn readable(name: &str, t: &Theme) {
        let rgb = |c| if let Color::Rgb(r, g, b) = c { Some((r, g, b)) } else { None };
        let back = rgb(t.background).unwrap_or((24, 24, 24));
        for (what, c, on, min) in [
            ("accent", t.accent, back, 4.5),
            ("text", t.text, back, 7.0),
            ("soft", t.soft, back, 4.5),
            ("dim", t.dim, back, 2.5),
            ("warning", t.warning, back, 4.5),
            ("heart", t.heart, back, 3.0),
            ("selected", t.selected, rgb(t.accent).unwrap_or((255, 255, 255)), 4.5),
        ] {
            if let Some(c) = rgb(c) {
                let have = contrast(c, on);
                assert!(have >= min, "{name}: {what} has contrast {have:.1}, needs {min}");
            }
        }
    }

    #[test]
    fn the_guide_is_right() {
        let (example, guide) = (include_str!("../examples/lagoon.theme"), include_str!("../docs/THEMES.md"));
        assert!(guide.contains(example), "the example in the guide differs from its file");
        let (t, author) = parse_all(example).unwrap();
        assert_eq!(author, "PolysheepCodes");
        readable("lagoon", &t);
        for c in ["#f80", "208", "none", "cyan", "darkgray", "lightmagenta"] {
            parse(&format!("accent = {c}")).unwrap();
        }
        for (bad, message) in [("accent = #ff88", "'#ff88' is not a color"), ("acent = red", "unknown setting 'acent'"), ("bars = red", "bars needs three colors")] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains(message) && guide.contains(message), "{e}");
        }
    }

    #[test]
    fn missing_text_colors_suit_the_background() {
        for back in [(16, 16, 24), (247, 243, 233), (255, 255, 255), (0, 0, 0), (40, 60, 110)] {
            let [text, soft, dim, warning] = on_background(back).map(|c| if let Color::Rgb(r, g, b) = c { contrast((r, g, b), back) } else { 99.0 });
            assert!(text >= 7.0 && soft >= 4.5 && dim >= 2.0 && warning >= 4.5, "{back:?}: {text} {soft} {dim} {warning}");
        }
    }

    #[test]
    fn names_and_links() {
        assert_eq!(slug(" My Theme!").unwrap(), "my-theme");
        assert!(slug("../..").is_err() && slug("Install").is_err());
        assert_eq!(raw_link("https://github.com/a/b/blob/main/x/y.theme"), "https://raw.githubusercontent.com/a/b/main/x/y.theme");
        assert_eq!(parse_all("author = \"Jo\x1b[2J\"\naccent=red").unwrap().1, "Jo[2J");
        assert!(install("http://x.test/a.theme", None).unwrap_err().contains("https"));
    }

    #[test]
    fn theme_files() {
        let t = parse("# mine\n\naccent = #F80\n").unwrap();
        assert_eq!((t.accent, t.selected, t.background), (Color::Rgb(255, 136, 0), Color::Rgb(16, 16, 16), Color::Reset));
        assert!(matches!(t.bars, [Color::Rgb(..), Color::Rgb(255, 136, 0), Color::Rgb(..)]));
        assert_eq!(parse("text: \"cyan\"\nbackground = none").unwrap().text, Color::Cyan);
        for (bad, why) in [("accent = purpel", "line 1: 'purpel'"), ("\nfoo = red", "line 2: unknown"), ("bars = red blue", "three colors"), ("accent", "expected")] {
            assert!(parse(bad).unwrap_err().contains(why), "{bad}");
        }
    }

    #[test]
    fn covers_give_readable_colors() {
        // Mostly black and gray with a little gold: the gold is what one notices.
        let px = std::iter::repeat_n((0, 0, 0), 700).chain(std::iter::repeat_n((120, 122, 125), 200)).chain(std::iter::repeat_n((200, 150, 40), 100));
        let (h, ..) = hsl(main_color(px).unwrap());
        assert!((30.0..55.0).contains(&h), "{h}");
        assert_eq!(main_color(std::iter::repeat_n((90, 90, 90), 9)), Some((90, 90, 90)));
        for (name, back) in [("purple", (24, 24, 24)), ("nord", (0x2e, 0x34, 0x40)), ("paper", (0xf7, 0xf3, 0xe9))] {
            for c in [(10, 10, 80), (255, 255, 0), (90, 0, 0), (0, 0, 0), (255, 255, 255), (40, 90, 200)] {
                let Color::Rgb(r, g, b) = load(name).unwrap().with_cover(c).accent else { panic!() };
                assert!(contrast((r, g, b), back) >= 4.4, "{name} {c:?} -> {:?}", (r, g, b));
            }
        }
        for c in [(255, 0, 0), (12, 200, 99), (200, 201, 202)] {
            let (h, s, l) = hsl(c);
            let d = rgb_of(h, s, l);
            assert!(c.0.abs_diff(d.0) + c.1.abs_diff(d.1) + c.2.abs_diff(d.2) <= 2);
        }
    }
}
