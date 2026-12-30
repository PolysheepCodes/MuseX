//! Types shared by the daemon and its clients, including the socket protocol.
//! The protocol is newline-delimited JSON: clients send `Cmd`, the daemon sends `Msg`.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Song,
    Album,
    Artist,
    Playlist,
    /// Section title; not selectable.
    Header,
    /// "Show all" link to another browse page.
    Link,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Like {
    #[default]
    None,
    Liked,
    Disliked,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub kind: Kind,
    /// videoId for songs, browseId for everything else.
    pub id: String,
    pub title: String,
    /// Artist names for songs, descriptive subtitle otherwise.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sub: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album: String,
    /// Seconds; 0 when unknown.
    pub dur: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub artist_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album_id: String,
    /// Identifies one occurrence of a song inside a playlist (needed to remove it).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub set_id: String,
    /// Playable playlist id for albums, `params` for links.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub list_id: String,
}

impl Item {
    pub fn header(title: impl Into<String>) -> Self {
        Item { kind: Kind::Header, title: title.into(), ..Default::default() }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub track: Option<Item>,
    pub pos_ms: u64,
    pub playing: bool,
    pub loading: bool,
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    /// Plays are reported to the YouTube Music history.
    pub history: bool,
    pub like: Like,
    pub index: usize,
    pub queue_len: usize,
    /// e.g. "opus 141k"; shown so Premium quality is verifiable.
    pub quality: String,
    /// Songs still to be downloaded, and a number that changes whenever the downloads do.
    pub downloading: usize,
    pub downloads: u64,
    /// Device the music plays on; empty for this computer.
    pub cast: String,
    /// Phones can play here, the code to link one, and the connected one.
    pub receive: bool,
    pub code: String,
    pub phone: String,
    /// Name of the color theme, and whether covers change its colors.
    pub theme: String,
    pub cover_colors: bool,
    /// Songs are shown on Discord, and how that is going.
    pub discord: bool,
    pub discord_status: String,
}

/// A Chromecast, Google TV or similar.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub model: String,
    pub addr: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Cmd {
    Play { items: Vec<Item>, index: usize },
    Enqueue { items: Vec<Item>, next: bool },
    Jump(usize),
    Remove(usize),
    Clear,
    Toggle,
    Next,
    Prev,
    SeekBy(i64),
    SeekTo(u64),
    VolumeBy(i32),
    Volume(u8),
    Shuffle,
    Repeat,
    Autoplay,
    /// Set, or with `None` toggle, history reporting.
    History(Option<bool>),
    /// Toggle like / dislike on the current track.
    Rate(Like),
    /// Start (or stop) receiving visualizer frames on this connection.
    Viz(bool),
    /// Receive the queue whenever it changes.
    WatchQueue,
    /// Credentials changed on disk.
    ReloadAuth,
    /// Keep songs offline, optionally as an album or playlist.
    Download { list: Option<Item>, songs: Vec<Item> },
    /// Remove a downloaded song, album or playlist by id.
    Undownload(String),
    /// Continue on another device; `None` returns to this computer.
    Cast(Option<Device>),
    /// Set, or with `None` toggle, whether phones can play here.
    Receive(Option<bool>),
    /// Get a code for linking a phone; it arrives in the state.
    PairCode,
    Theme(String),
    /// Set, or with `None` toggle, colors that follow the cover art.
    CoverColors(Option<bool>),
    /// Show songs on Discord. `true` also connects again.
    Discord(bool),
    Quit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Msg {
    State(State),
    Queue(Vec<Item>),
    /// One 0-100 level per frequency band.
    Viz(Vec<u8>),
    Toast(String),
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback))
        .join("musex")
}

pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}
pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state")
}
pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}
pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").join("songs")
}
/// Socket, lock and short-lived cookie copies: tmpfs readable only by the user.
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("musex"),
        None => state_dir().join("run"),
    }
}

/// Create a directory only the user can enter.
pub fn private_dir(p: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))
}

/// Atomically write a file only the user can read.
pub fn private_write(p: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    drop(f);
    std::fs::rename(tmp, p)
}

pub fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}
