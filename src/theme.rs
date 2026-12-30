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

const BUILT_IN: &[(&str, &str)] = &[
    (DEFAULT, "accent=magenta\nbars=#5a6eff #c850f0 #ff5a78"),
    ("ocean", "accent=#4cc2ff\nbars=#2563eb #22b8e6 #7ff0dc"),
    ("forest", "accent=#7bd88f\nbars=#1f8a5b #7bd88f #e3e86b"),
    ("sunset", "accent=#ff9d5c\nbars=#d6336c #ff7a45 #ffd45e"),
    ("rose", "accent=#ff8fb8\nbars=#a855f7 #ff6fa5 #ffc2d4"),
    ("mint", "accent=#5eead4\nbars=#0e7490 #2dd4bf #bbf7d0"),
    ("mono", "accent=#e6e6e6\nheart=#e6e6e6\nwarning=#e6e6e6\nbars=#6b6b6b #a8a8a8 #f2f2f2"),
    ("catppuccin", "accent=#cba6f7\ntext=#cdd6f4\nsoft=#a6adc8\ndim=#6c7086\nbackground=#1e1e2e\nwarning=#f9e2af\nheart=#f38ba8\nbars=#89b4fa #cba6f7 #f5c2e7"),
    ("dracula", "accent=#ff79c6\ntext=#f8f8f2\nsoft=#bfc3d9\ndim=#6272a4\nbackground=#282a36\nwarning=#f1fa8c\nheart=#ff5555\nbars=#8be9fd #bd93f9 #ff79c6"),
    ("gruvbox", "accent=#fabd2f\ntext=#ebdbb2\nsoft=#bdae93\ndim=#7c6f64\nbackground=#282828\nwarning=#fe8019\nheart=#fb4934\nbars=#8ec07c #fabd2f #fb4934"),
    ("nord", "accent=#88c0d0\ntext=#eceff4\nsoft=#d8dee9\ndim=#66718a\nbackground=#2e3440\nwarning=#ebcb8b\nheart=#bf616a\nbars=#5e81ac #88c0d0 #a3be8c"),
    ("tokyo-night", "accent=#7aa2f7\ntext=#c0caf5\nsoft=#a9b1d6\ndim=#565f89\nbackground=#1a1b26\nwarning=#e0af68\nheart=#f7768e\nbars=#7dcfff #7aa2f7 #bb9af7"),
    ("paper", "accent=#9a3fb5\ntext=#2b2b2b\nsoft=#5a5a5a\ndim=#9a958a\nbackground=#f7f3e9\nwarning=#a85b00\nheart=#c62839\nbars=#3b6fd4 #9a3fb5 #d6336c"),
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

fn bars_from(c: (u8, u8, u8)) -> [Color; 3] {
    let (h, s, l) = hsl(c);
    [rgb_of(h - 45.0, s, l * 0.72), c, rgb_of(h + 35.0, s, (l * 1.12).min(0.88))].map(color)
}

// ---------------------------------------------------------------- text format

/// `name = color` per line. Lines starting with # are comments.
fn parse(text: &str) -> Result<Theme, String> {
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
        if k == "bars" {
            let c = val.split_whitespace().map(one).collect::<Result<Vec<_>, _>>()?;
            bars = Some(<[Color; 3]>::try_from(c).map_err(|_| bad("bars needs three colors, from bottom to top".into()))?);
        } else {
            let i = KEYS.iter().position(|x| *x == k).ok_or_else(|| bad(format!("unknown setting '{k}'; there are {}, bars", KEYS.join(", "))))?;
            v[i] = Some(one(val.trim())?);
        }
    }
    let accent = v[0].unwrap_or(Color::Magenta);
    let rgb = if let Color::Rgb(r, g, b) = accent { Some((r, g, b)) } else { None };
    Ok(Theme {
        accent,
        text: v[1].unwrap_or(Color::Reset),
        soft: v[2].unwrap_or(Color::Gray),
        dim: v[3].unwrap_or(Color::DarkGray),
        selected: v[4].unwrap_or(rgb.map_or(Color::Black, readable_on)),
        background: v[5].unwrap_or(Color::Reset),
        warning: v[6].unwrap_or(Color::Yellow),
        heart: v[7].unwrap_or(Color::Red),
        bars: bars.unwrap_or(rgb.map_or([accent; 3], bars_from)),
    })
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
        "# A MuseX theme. Save this file to see changes at once in an open player.\n# Colors: #rrggbb, a terminal color such as cyan or lightred, or none.\n# Delete any line to have that color chosen for you; accent alone is enough.\n",
    );
    for (k, v, about) in rows {
        s += &format!("\n# {about}\n{k} = {v}\n");
    }
    s
}

// ---------------------------------------------------------------- the user's themes

fn dir() -> PathBuf {
    config_dir().join("themes")
}

/// File of a theme the user made.
pub fn file(name: &str) -> Option<PathBuf> {
    let ok = !name.is_empty() && !name.starts_with('.') && !name.contains('/');
    Some(dir().join(format!("{name}.theme"))).filter(|p| ok && p.is_file())
}

pub fn load(name: &str) -> Result<Theme, String> {
    let name = if name.is_empty() { DEFAULT } else { name };
    if let Some((_, t)) = BUILT_IN.iter().find(|t| t.0 == name) {
        return parse(t);
    }
    let p = file(name).ok_or_else(|| format!("there is no theme '{name}'"))?;
    std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| parse(&t)).map_err(|e| format!("theme {name}, {e}"))
}

/// Built-in themes, then the user's.
pub fn names() -> Vec<String> {
    let files = std::fs::read_dir(dir()).into_iter().flatten().flatten();
    let mut own: Vec<String> = files.filter_map(|f| f.file_name().to_str()?.strip_suffix(".theme").map(String::from)).filter(|n| file(n).is_some()).collect();
    own.sort();
    BUILT_IN.iter().map(|t| t.0.to_string()).chain(own).collect()
}

/// Make a new theme that starts as a copy of `base`. Returns its final name.
pub fn create(name: &str, base: &str) -> Result<String, String> {
    let name: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '-' }).collect();
    let name = name.trim_matches('-').to_string();
    if name.is_empty() {
        return Err("a theme needs a name".into());
    }
    if names().contains(&name) || matches!(name.as_str(), "new" | "cover") {
        return Err(format!("the name '{name}' is taken"));
    }
    let t = load(base)?;
    std::fs::create_dir_all(dir()).and_then(|_| std::fs::write(dir().join(format!("{name}.theme")), write(&t))).map_err(|e| format!("could not write the theme: {e}"))?;
    Ok(name)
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
    fn built_in_themes_are_valid_and_survive_copying() {
        for (name, _) in BUILT_IN {
            let t = load(name).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(parse(&write(&t)).unwrap(), t, "{name}");
            if let (Color::Rgb(a, b, c), Color::Rgb(x, y, z)) = (t.accent, t.background) {
                assert!(contrast((a, b, c), (x, y, z)) > 4.5, "{name}");
            }
        }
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
