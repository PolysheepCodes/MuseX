//! Minimal YouTube Music (InnerTube) client. Parsing searches for renderers by name rather
//! than by exact path, which survives most of YouTube's frequent layout changes.
use crate::auth::{Auth, Channel};
use crate::lyrics::Lyrics;
use crate::model::*;
use serde_json::{Map, Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ORIGIN: &str = "https://music.youtube.com";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";

/// YouTube Music's own limit on playlist length.
pub const MAX_ITEMS: usize = 5000;

type Res<T> = Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Songs,
    Videos,
    Albums,
    Artists,
    Playlists,
}

impl Filter {
    pub const ALL: [Filter; 6] = [Filter::All, Filter::Songs, Filter::Videos, Filter::Albums, Filter::Artists, Filter::Playlists];

    fn params(self) -> Option<String> {
        let code = match self {
            Filter::All => return None,
            Filter::Songs => "II",
            Filter::Videos => "IQ",
            Filter::Albums => "IY",
            Filter::Artists => "Ig",
            Filter::Playlists => "Io",
        };
        Some(format!("EgWKAQ{code}AWoMEA4QChADEAQQCRAF"))
    }
}

#[derive(Clone, Debug)]
pub struct Cont {
    token: String,
    /// Older style, sent as query parameters along with the original request.
    ctoken: bool,
}

/// Something that yields a page of items, kept so it can be continued or reloaded.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Search(String, Filter),
    Browse { id: String, params: String },
    /// A downloaded album or playlist; all downloads if empty.
    Local(String),
}

impl Source {
    pub fn browse(id: &str) -> Self {
        Source::Browse { id: id.into(), params: String::new() }
    }
    /// Songs here belong together, so playing one queues the rest.
    pub fn is_collection(&self) -> bool {
        matches!(self, Source::Local(_)) || matches!(self, Source::Browse { id, .. } if id.starts_with("VL") || id.starts_with("MPREb") || id == "FEmusic_liked_videos")
    }
    fn body(&self) -> (&'static str, Value) {
        match self {
            Source::Search(q, f) => ("search", match f.params() {
                Some(p) => json!({"query": q, "params": p}),
                None => json!({"query": q}),
            }),
            Source::Browse { id, params } if params.is_empty() => ("browse", json!({"browseId": id})),
            Source::Browse { id, params } => ("browse", json!({"browseId": id, "params": params})),
            Source::Local(_) => ("", Value::Null),
        }
    }
}

#[derive(Debug, Default)]
pub struct Page {
    pub title: String,
    pub items: Vec<Item>,
    pub cont: Option<Cont>,
    /// The signed-in user owns this playlist.
    pub editable: bool,
    /// Album or playlist id usable for saving to the library.
    pub list_id: String,
}

#[derive(Clone)]
pub struct Ytm {
    agent: ureq::Agent,
    auth: Option<Auth>,
}

impl Ytm {
    pub fn new() -> Self {
        Self::with_auth(crate::auth::load())
    }

    pub fn with_auth(auth: Option<Auth>) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .max_idle_connections(2)
            .build()
            .into();
        Ytm { agent, auth }
    }

    pub fn signed_in(&self) -> bool {
        self.auth.is_some()
    }

    fn post(&self, endpoint: &str, query: &str, body: Value, mobile: bool) -> Res<Value> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let client = if mobile {
            json!({"clientName": "ANDROID_MUSIC", "clientVersion": "8.50.51", "hl": "en"})
        } else {
            json!({"clientName": "WEB_REMIX", "clientVersion": format!("1.{}.01.00", ymd(now)), "hl": "en"})
        };
        let mut full: Map<String, Value> = body.as_object().cloned().unwrap_or_default();
        // The mobile client is only used for public data and rejects cookie auth.
        let auth = self.auth.as_ref().filter(|_| !mobile);
        let page = auth.map(|a| a.page.as_str()).filter(|p| !p.is_empty());
        let user = page.map_or(json!({}), |p| json!({"onBehalfOfUser": p}));
        full.insert("context".into(), json!({"client": client, "user": user}));
        let url = format!("{ORIGIN}/youtubei/v1/{endpoint}?prettyPrint=false{query}");
        let mut req = self.agent.post(&url).header("Origin", ORIGIN).header("User-Agent", UA);
        for (k, v) in auth.into_iter().flat_map(auth_headers) {
            req = req.header(k, v);
        }
        let mut resp = req.send_json(Value::Object(full)).map_err(net_err)?;
        let status = resp.status().as_u16();
        let v: Value = resp.body_mut().with_config().limit(32 << 20).read_json().unwrap_or(Value::Null);
        let expired = "session expired or rejected; run `musex login` again";
        match status {
            200 => {}
            401 | 403 if auth.is_some() => return Err(expired.into()),
            401 | 403 => return Err("sign in first: run `musex login`".into()),
            _ => {
                let m = v["error"]["message"].as_str().unwrap_or("request failed");
                return Err(format!("YouTube Music: {m} (HTTP {status})"));
            }
        }
        if auth.is_some() && logged_in(&v) == Some(false) {
            return Err(expired.into());
        }
        Ok(v)
    }

    pub fn get_json(&self, url: &str, query: &[(&str, &str)]) -> Res<Value> {
        let mut r = self.agent.get(url).header("User-Agent", "musex");
        for (k, v) in query {
            r = r.query(*k, *v);
        }
        let mut resp = r.call().map_err(net_err)?;
        if resp.status() != 200 {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.body_mut().read_json().map_err(net_err)
    }

    /// Register a play in the account's history, as the website does when a song starts.
    pub fn report_play(&self, video: &str) -> Res<Tracking> {
        self.need_auth()?;
        let days = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86400);
        let v = self.post("player", "", json!({
            "videoId": video,
            "playbackContext": {"contentPlaybackContext": {"signatureTimestamp": days.saturating_sub(1)}},
        }), false)?;
        let url = |k: &str| {
            let u = v["playbackTracking"][k]["baseUrl"].as_str()?;
            // These get our cookies, so insist on the host.
            ["https://s.youtube.com/", "https://www.youtube.com/", "https://music.youtube.com/"].iter().any(|h| u.starts_with(h)).then(|| u.to_string())
        };
        let start = url("videostatsPlaybackUrl").ok_or("YouTube Music offered no tracking for this song")?;
        let t = Tracking { watch: url("videostatsWatchtimeUrl"), nonce: nonce() };
        self.ping(&start, &[("ver", "2"), ("c", "WEB_REMIX"), ("cpn", &t.nonce)])?;
        Ok(t)
    }

    /// Add listening time to a play reported earlier.
    pub fn report_time(&self, t: &Tracking, secs: u64) -> Res<()> {
        let Some(url) = &t.watch else { return Ok(()) };
        let s = secs.to_string();
        self.ping(url, &[("ver", "2"), ("c", "WEB_REMIX"), ("cpn", &t.nonce), ("st", "0"), ("et", &s), ("cmt", &s)])
    }

    fn ping(&self, url: &str, query: &[(&str, &str)]) -> Res<()> {
        let mut r = self.agent.get(url).header("User-Agent", UA).header("Origin", ORIGIN);
        for (k, v) in query {
            r = r.query(*k, *v);
        }
        for (k, v) in self.auth.iter().flat_map(auth_headers) {
            r = r.header(k, v);
        }
        let status = r.call().map_err(net_err)?.status().as_u16();
        if (200..300).contains(&status) { Ok(()) } else { Err(format!("HTTP {status}")) }
    }

    fn need_auth(&self) -> Res<()> {
        self.auth.as_ref().map(|_| ()).ok_or_else(|| "sign in first: run `musex login`".into())
    }

    pub fn account_name(&self) -> Res<String> {
        let v = self.post("account/account_menu", "", json!({}), false)?;
        find(&v, "activeAccountHeaderRenderer")
            .map(|h| text(&h["accountName"]))
            .filter(|n| !n.is_empty())
            .ok_or_else(|| "YouTube Music did not accept this session".into())
    }

    /// The Google account's own channel and its brand accounts.
    pub fn channels(&self) -> Res<Vec<Channel>> {
        let mask = json!({"accountReadMask": {"returnOwner": true, "returnBrandAccounts": true}});
        Ok(parse_channels(&self.post("account/accounts_list", "", mask, false)?))
    }

    pub fn page(&self, src: &Source, cont: Option<&Cont>) -> Res<Page> {
        match src {
            Source::Local(id) => crate::store::page(id).ok_or("this download was removed".into()),
            // Downloaded albums and playlists stay usable without a connection.
            Source::Browse { id, .. } if cont.is_none() => self.online(src, None).or_else(|e| crate::store::page(id).filter(|_| !id.is_empty()).ok_or(e)),
            _ => self.online(src, cont),
        }
    }

    fn online(&self, src: &Source, cont: Option<&Cont>) -> Res<Page> {
        let (endpoint, body) = src.body();
        let is_library = matches!(src, Source::Browse { id, .. } if id.starts_with("FEmusic_l") || id == "VLLM");
        if is_library {
            self.need_auth()?;
        }
        let v = match cont {
            None => self.post(endpoint, "", body, false)?,
            Some(c) if c.ctoken => {
                let q = format!("&ctoken={0}&continuation={0}&type=next", c.token);
                self.post(endpoint, &q, body, false)?
            }
            Some(c) => self.post(endpoint, "", json!({"continuation": c.token}), false)?,
        };
        Ok(parse_page(&v))
    }

    /// Every item of a collection, following continuations.
    pub fn all(&self, src: &Source) -> Res<Vec<Item>> {
        let mut p = self.page(src, None)?;
        let mut items = std::mem::take(&mut p.items);
        while let Some(c) = p.cont.take().filter(|_| items.len() < MAX_ITEMS) {
            p = self.page(src, Some(&c))?;
            if p.items.is_empty() {
                break;
            }
            items.append(&mut p.items);
        }
        Ok(items)
    }

    /// Details of songs known only by id, in the same order.
    pub fn songs(&self, ids: &[String]) -> Res<Vec<Item>> {
        let mut out = vec![];
        for part in ids.chunks(100) {
            let v = self.post("music/get_queue", "", json!({"videoIds": part}), false)?;
            let mut known: Vec<Item> = v["queueDatas"].as_array().into_iter().flatten().filter_map(|q| parse_queue_row(find(q, "playlistPanelVideoRenderer")?)).collect();
            out.extend(part.iter().map(|id| match known.iter().position(|k| k.id == *id) {
                Some(i) => known.swap_remove(i),
                None => Item { id: id.clone(), title: "Unknown song".into(), ..Default::default() },
            }));
        }
        Ok(out)
    }

    /// Tracks similar to `video`, starting with itself.
    pub fn radio(&self, video: &str) -> Res<Vec<Item>> {
        let v = self.post("next", "", json!({
            "videoId": video, "playlistId": format!("RDAMVM{video}"), "params": "wAEB",
            "isAudioOnly": true, "enablePersistentPlaylistPanel": true,
        }), false)?;
        Ok(parse_page(&v).items)
    }

    pub fn like_status(&self, video: &str) -> Res<Like> {
        let v = self.post("next", "", json!({"videoId": video, "isAudioOnly": true}), false)?;
        Ok(match find(&v, "likeButtonRenderer").and_then(|l| l["likeStatus"].as_str()) {
            Some("LIKE") => Like::Liked,
            Some("DISLIKE") => Like::Disliked,
            _ => Like::None,
        })
    }

    pub fn rate_song(&self, video: &str, like: Like) -> Res<()> {
        self.rate(json!({"videoId": video}), like)
    }

    fn rate(&self, target: Value, like: Like) -> Res<()> {
        self.need_auth()?;
        let ep = match like {
            Like::Liked => "like/like",
            Like::Disliked => "like/dislike",
            Like::None => "like/removelike",
        };
        self.post(ep, "", json!({"target": target}), false).map(|_| ())
    }

    /// Save or remove an album, playlist or artist from the library.
    pub fn save(&self, item: &Item, on: bool) -> Res<()> {
        let like = if on { Like::Liked } else { Like::None };
        match item.kind {
            Kind::Song => self.rate_song(&item.id, like),
            Kind::Artist => {
                self.need_auth()?;
                let ep = if on { "subscription/subscribe" } else { "subscription/unsubscribe" };
                // Library entries prefix the channel id with MPLA.
                let ch = item.id.trim_start_matches("MPLA");
                self.post(ep, "", json!({"channelIds": [ch]}), false).map(|_| ())
            }
            Kind::Playlist => self.rate(json!({"playlistId": bare(&item.id)}), like),
            Kind::Album => {
                let mut id = item.list_id.clone();
                if id.is_empty() {
                    id = self.page(&Source::browse(&item.id), None)?.list_id;
                }
                if id.is_empty() {
                    return Err("this album cannot be saved".into());
                }
                self.rate(json!({"playlistId": id}), like)
            }
            _ => Err("nothing to save here".into()),
        }
    }

    pub fn create_playlist(&self, title: &str, videos: &[String]) -> Res<()> {
        self.need_auth()?;
        let v = self.post("playlist/create", "", json!({
            "title": title, "description": "", "privacyStatus": "PRIVATE", "videoIds": videos,
        }), false)?;
        find(&v, "playlistId").map(|_| ()).ok_or_else(|| "YouTube Music refused to create the playlist".into())
    }

    pub fn delete_playlist(&self, id: &str) -> Res<()> {
        self.need_auth()?;
        self.post("playlist/delete", "", json!({"playlistId": bare(id)}), false).map(|_| ())
    }

    fn edit(&self, playlist: &str, action: Value) -> Res<()> {
        self.need_auth()?;
        let v = self.post("browse/edit_playlist", "", json!({"playlistId": bare(playlist), "actions": [action]}), false)?;
        match v["status"].as_str() {
            Some("STATUS_SUCCEEDED") => Ok(()),
            _ => Err("YouTube Music refused the change (is this playlist yours?)".into()),
        }
    }

    pub fn playlist_add(&self, playlist: &str, video: &str) -> Res<()> {
        self.edit(playlist, json!({"action": "ACTION_ADD_VIDEO", "addedVideoId": video}))
    }

    pub fn playlist_remove(&self, playlist: &str, item: &Item) -> Res<()> {
        self.edit(playlist, json!({"action": "ACTION_REMOVE_VIDEO", "setVideoId": item.set_id, "removedVideoId": item.id}))
    }

    pub fn playlist_rename(&self, playlist: &str, name: &str) -> Res<()> {
        self.edit(playlist, json!({"action": "ACTION_SET_PLAYLIST_NAME", "playlistName": name}))
    }

    pub fn lyrics(&self, video: &str) -> Res<Option<Lyrics>> {
        let v = self.post("next", "", json!({"videoId": video, "isAudioOnly": true}), false)?;
        let Some(id) = find_str(&v, "browseId", &|s| s.starts_with("MPLY")) else { return Ok(None) };
        // The mobile client gets line timings; the web client only plain text.
        for mobile in [true, false] {
            if let Ok(v) = self.post("browse", "", json!({"browseId": id}), mobile)
                && let Some(l) = crate::lyrics::parse_native(&v)
            {
                return Ok(Some(l));
            }
        }
        Ok(None)
    }
}

/// Handle for adding listening time to a reported play.
pub struct Tracking {
    watch: Option<String>,
    nonce: String,
}

/// Random id that ties the reports of one play together.
pub fn nonce() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    const ABC: &[u8; 64] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    (0..16).map(|_| ABC[(RandomState::new().build_hasher().finish() & 63) as usize] as char).collect()
}

fn auth_headers(a: &Auth) -> Vec<(&'static str, String)> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let hash = sha1_smol::Sha1::from(format!("{now} {} {ORIGIN}", a.sapisid)).digest().to_string();
    let mut h = vec![
        ("Cookie", a.cookie.clone()),
        ("Authorization", format!("SAPISIDHASH {now}_{hash}")),
        ("X-Goog-AuthUser", a.user.clone()),
    ];
    if !a.page.is_empty() {
        h.push(("X-Goog-PageId", a.page.clone()));
    }
    h
}

fn net_err(e: ureq::Error) -> String {
    format!("network: {e}")
}

fn bare(id: &str) -> &str {
    id.strip_prefix("VL").unwrap_or(id)
}

/// Days-to-civil conversion, to avoid a date dependency.
fn ymd(unix: u64) -> String {
    let z = (unix / 86400) as i64 + 719468;
    let era = z / 146097;
    let doe = z % 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}{m:02}{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

fn logged_in(v: &Value) -> Option<bool> {
    v["responseContext"]["serviceTrackingParams"]
        .as_array()?
        .iter()
        .filter_map(|s| s["params"].as_array())
        .flatten()
        .find(|p| p["key"] == "logged_in")
        .map(|p| p["value"] == "1")
}

// ---------------------------------------------------------------- parsing

pub fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key).or_else(|| o.values().find_map(|c| find(c, key))),
        Value::Array(a) => a.iter().find_map(|c| find(c, key)),
        _ => None,
    }
}

fn find_str(v: &Value, key: &str, ok: &dyn Fn(&str) -> bool) -> Option<String> {
    match v {
        Value::Object(o) => o
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| ok(s))
            .map(String::from)
            .or_else(|| o.values().find_map(|c| find_str(c, key, ok))),
        Value::Array(a) => a.iter().find_map(|c| find_str(c, key, ok)),
        _ => None,
    }
}

pub fn text(v: &Value) -> String {
    match v["runs"].as_array() {
        Some(r) => r.iter().filter_map(|r| r["text"].as_str()).collect(),
        None => v["simpleText"].as_str().unwrap_or("").into(),
    }
}

fn seconds(s: &str) -> Option<u32> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    parts.iter().try_fold(0u32, |a, p| Some(a.checked_mul(60)? + p.parse::<u32>().ok()?))
}

fn parse_channels(v: &Value) -> Vec<Channel> {
    fn walk(v: &Value, out: &mut Vec<Channel>) {
        match v {
            Value::Object(o) => {
                for (k, c) in o {
                    if k == "accountItem" || k == "accountItemRenderer" {
                        let detail = [&c["channelHandle"], &c["accountByline"]].into_iter().map(text).filter(|t| !t.is_empty()).collect::<Vec<_>>();
                        let page = find_str(&c["serviceEndpoint"], "pageId", &|s| !s.is_empty()).unwrap_or_default();
                        let ch = Channel { name: text(&c["accountName"]), detail: detail.join(" · "), page };
                        // Entries without a name are things like "add account".
                        if !ch.name.is_empty() && out.iter().all(|x| x.page != ch.page) {
                            out.push(ch);
                        }
                    } else {
                        walk(c, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    walk(v, &mut out);
    out
}

fn endpoint_kind(browse: &Value) -> Option<Kind> {
    let page = browse["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"].as_str().unwrap_or("");
    let id = browse["browseId"].as_str()?;
    Some(match page {
        "MUSIC_PAGE_TYPE_ALBUM" => Kind::Album,
        "MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_LIBRARY_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL" => Kind::Artist,
        "MUSIC_PAGE_TYPE_PLAYLIST" => Kind::Playlist,
        _ if id.starts_with("MPREb") => Kind::Album,
        _ if id.starts_with("VL") => Kind::Playlist,
        _ if id.starts_with("UC") || id.starts_with("MPLAUC") => Kind::Artist,
        _ => return None,
    })
}

/// Fill artist, album and duration from the text runs that follow a song's title.
fn credits(it: &mut Item, runs: &[&Value]) {
    let mut artists: Vec<&str> = vec![];
    let mut loose: Vec<&str> = vec![];
    for r in runs {
        let t = r["text"].as_str().unwrap_or("");
        let b = &r["navigationEndpoint"]["browseEndpoint"];
        match endpoint_kind(b) {
            Some(Kind::Artist) => {
                if it.artist_id.is_empty() {
                    it.artist_id = b["browseId"].as_str().unwrap_or("").into();
                }
                artists.push(t);
            }
            Some(Kind::Album) => {
                it.album = t.into();
                it.album_id = b["browseId"].as_str().unwrap_or("").into();
            }
            _ => match seconds(t) {
                Some(d) => it.dur = d,
                None => loose.push(t),
            },
        }
    }
    it.sub = if artists.is_empty() {
        // Artists without a channel are plain text among type labels and play counts.
        let junk = |s: &&str| {
            let l = s.to_lowercase();
            let count = [" plays", " views", " play", " view"].iter().any(|x| l.ends_with(x));
            !(l.is_empty() || count || ["song", "video", "•", "&", ",", "e"].contains(&l.as_str()) || (l.len() == 4 && l.parse::<u16>().is_ok()))
        };
        loose.iter().map(|s| s.trim()).find(junk).unwrap_or("").into()
    } else {
        artists.join(", ")
    };
}

fn parse_row(r: &Value) -> Option<Item> {
    let cols: Vec<&Value> = r["flexColumns"].as_array()?.iter().map(|c| &c["musicResponsiveListItemFlexColumnRenderer"]["text"]).collect();
    let title = text(cols.first()?);
    let rest: Vec<&Value> = cols[1..].iter().filter_map(|c| c["runs"].as_array()).flatten().collect();
    let browse = &r["navigationEndpoint"]["browseEndpoint"];
    if browse.is_object() {
        return Some(Item {
            kind: endpoint_kind(browse)?,
            id: browse["browseId"].as_str()?.into(),
            title,
            sub: rest.iter().filter_map(|r| r["text"].as_str()).collect(),
            list_id: play_list(r),
            ..Default::default()
        });
    }
    let id = r["playlistItemData"]["videoId"]
        .as_str()
        .or_else(|| cols[0]["runs"][0]["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str())
        .or_else(|| find(&r["overlay"], "watchEndpoint")?["videoId"].as_str())?;
    let mut it = Item { id: id.into(), title, ..Default::default() };
    credits(&mut it, &rest);
    if let Some(d) = r["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"].as_object() {
        it.dur = seconds(&text(&Value::Object(d.clone()))).unwrap_or(it.dur);
    }
    it.set_id = r["playlistItemData"]["playlistSetVideoId"].as_str().unwrap_or("").into();
    Some(it)
}

fn play_list(r: &Value) -> String {
    let overlay = if r["overlay"].is_object() { &r["overlay"] } else { &r["thumbnailOverlay"] };
    find(overlay, "playlistId").and_then(Value::as_str).unwrap_or("").into()
}

fn parse_tile(r: &Value) -> Option<Item> {
    let nav = &r["navigationEndpoint"];
    let title = text(&r["title"]);
    if let Some(id) = nav["watchEndpoint"]["videoId"].as_str() {
        let mut it = Item { id: id.into(), title, ..Default::default() };
        credits(&mut it, &r["subtitle"]["runs"].as_array()?.iter().collect::<Vec<_>>());
        return Some(it);
    }
    let b = &nav["browseEndpoint"];
    Some(Item {
        kind: endpoint_kind(b)?,
        id: b["browseId"].as_str()?.into(),
        title,
        sub: text(&r["subtitle"]),
        list_id: play_list(r),
        ..Default::default()
    })
}

fn parse_queue_row(r: &Value) -> Option<Item> {
    let mut it = Item { id: r["videoId"].as_str()?.into(), title: text(&r["title"]), ..Default::default() };
    credits(&mut it, &r["longBylineText"]["runs"].as_array()?.iter().collect::<Vec<_>>());
    it.dur = seconds(&text(&r["lengthText"])).unwrap_or(0);
    Some(it)
}

/// Prominent top search result.
fn parse_card(r: &Value) -> Option<Item> {
    let mut it = parse_tile(&json!({
        "title": r["title"], "subtitle": r["subtitle"],
        "navigationEndpoint": r["title"]["runs"][0]["navigationEndpoint"],
    }))?;
    if it.kind == Kind::Album {
        it.list_id = find(&r["buttons"], "playlistId").and_then(Value::as_str).unwrap_or("").into();
    }
    Some(it)
}

fn link(e: &Value) -> Option<Item> {
    let b = if e["browseEndpoint"].is_object() { &e["browseEndpoint"] } else { return None };
    Some(Item {
        kind: Kind::Link,
        id: b["browseId"].as_str()?.into(),
        list_id: b["params"].as_str().unwrap_or("").into(),
        title: "Show all".into(),
        ..Default::default()
    })
}

fn collect(v: &Value, out: &mut Vec<Item>) {
    match v {
        Value::Array(a) => a.iter().for_each(|c| collect(c, out)),
        Value::Object(o) => {
            for (k, c) in o {
                match k.as_str() {
                    "musicResponsiveListItemRenderer" => out.extend(parse_row(c)),
                    "musicTwoRowItemRenderer" => out.extend(parse_tile(c)),
                    "playlistPanelVideoRenderer" => out.extend(parse_queue_row(c)),
                    // Video counterpart of a song: `primaryRenderer` is the one to play.
                    "playlistPanelVideoWrapperRenderer" => collect(&c["primaryRenderer"], out),
                    "musicCardShelfRenderer" => {
                        out.push(Item::header("Top result"));
                        out.extend(parse_card(c));
                        collect(&c["contents"], out);
                    }
                    "musicShelfRenderer" | "musicCarouselShelfRenderer" => {
                        let head = &c["header"]["musicCarouselShelfBasicHeaderRenderer"];
                        let (title, more) = if head.is_object() {
                            (text(&head["title"]), link(&head["title"]["runs"][0]["navigationEndpoint"]))
                        } else {
                            (text(&c["title"]), link(&c["title"]["runs"][0]["navigationEndpoint"]))
                        };
                        let mut rows = vec![];
                        collect(&c["contents"], &mut rows);
                        if !rows.is_empty() {
                            if !title.is_empty() {
                                out.push(Item::header(title));
                            }
                            out.append(&mut rows);
                            out.extend(more);
                        }
                    }
                    "menu" | "header" | "background" => {}
                    _ => collect(c, out),
                }
            }
        }
        _ => {}
    }
}

fn continuation(v: &Value) -> Option<Cont> {
    if let Some(c) = v["contents"].as_array().or_else(|| v.as_array()).and_then(|a| a.last()).filter(|c| c["continuationItemRenderer"].is_object()) {
        // Can be nested next to unrelated commands.
        let token = find(c, "continuationCommand")?["token"].as_str()?;
        return Some(Cont { token: token.into(), ctoken: false });
    }
    let token = v["continuations"][0]["nextContinuationData"]["continuation"].as_str()?;
    Some(Cont { token: token.into(), ctoken: true })
}

fn parse_page(v: &Value) -> Page {
    let mut p = Page::default();
    let head = ["musicResponsiveHeaderRenderer", "musicDetailHeaderRenderer", "musicImmersiveHeaderRenderer", "musicVisualHeaderRenderer", "musicHeaderRenderer"]
        .iter()
        .find_map(|h| find(v, h));
    if let Some(h) = head {
        p.title = text(&h["title"]);
        p.list_id = find(&h["buttons"], "watchPlaylistEndpoint").and_then(|w| w["playlistId"].as_str()).unwrap_or("").into();
    }
    p.editable = find(v, "musicEditablePlaylistDetailHeaderRenderer").is_some();

    // The list that matters, most specific first: a playlist page also carries suggestions.
    let appended = v["onResponseReceivedActions"][0]["appendContinuationItemsAction"]["continuationItems"].as_array();
    let shelf = ["musicPlaylistShelfRenderer", "musicPlaylistShelfContinuation", "musicShelfContinuation", "gridContinuation", "sectionListContinuation"]
        .iter()
        .find_map(|k| find(v, k));
    if let Some(items) = appended {
        let items = Value::Array(items.clone());
        collect(&items, &mut p.items);
        p.cont = continuation(&items);
    } else if let Some(s) = shelf {
        collect(s, &mut p.items);
        p.cont = continuation(s);
    } else {
        collect(v, &mut p.items);
        p.cont = ["musicShelfRenderer", "gridRenderer", "sectionListRenderer"].iter().find_map(|k| find(v, k).and_then(continuation));
    }

    // Album rows omit what the page header already says.
    if let Some(h) = head.filter(|_| p.list_id.starts_with("OLAK")) {
        let by = &h["straplineTextOne"]["runs"][0];
        for it in p.items.iter_mut().filter(|i| i.kind == Kind::Song) {
            if it.sub.is_empty() {
                it.sub = text(&h["straplineTextOne"]);
                it.artist_id = by["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str().unwrap_or("").into();
            }
            if it.album.is_empty() {
                it.album = p.title.clone();
            }
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(ymd(0), "19700101");
        assert_eq!(ymd(1709164800), "20240229");
        assert_eq!(ymd(1798588800), "20261230");
    }

    #[test]
    fn channels() {
        let item = |name: &str, tokens: Value| json!({"accountItem": {
            "accountName": {"simpleText": name}, "accountByline": {"simpleText": "5 subscribers"}, "channelHandle": {"runs": [{"text": "@x"}]},
            "serviceEndpoint": {"selectActiveIdentityEndpoint": {"supportedTokens": tokens}}}});
        let v = json!({"contents": [{"accountSectionListRenderer": {"contents": [{"accountItemSectionRenderer": {"contents": [
            item("Me", json!([{"accountStateToken": {"hasChannel": true}}])),
            item("Brand", json!([{"accountStateToken": {}}, {"pageIdToken": {"pageId": "123"}}])),
        ]}}]}}]});
        let c = parse_channels(&v);
        assert_eq!(c.iter().map(|c| (c.name.as_str(), c.page.as_str())).collect::<Vec<_>>(), [("Me", ""), ("Brand", "123")]);
        assert_eq!(c[1].detail, "@x · 5 subscribers");
    }

    /// Point MUSEX_FIXTURES at ytmusicapi's `tests/data` to check recorded signed-in pages.
    #[test]
    #[ignore]
    fn recorded_pages() {
        let Ok(dir) = std::env::var("MUSEX_FIXTURES") else { return eprintln!("MUSEX_FIXTURES not set, skipped") };
        for f in std::fs::read_dir(dir).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "json")) {
            let v: Value = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
            let v = if v["contents"].is_object() { v } else { v.get("response").cloned().unwrap_or(v) };
            let p = parse_page(&v);
            let songs = count(&p, Kind::Song);
            let ids = p.items.iter().filter(|i| !i.set_id.is_empty()).count();
            eprintln!("{:?}: {:?} own={} songs={songs} set_ids={ids} items={} more={}", f.file_name(), p.title, p.editable, p.items.len(), p.cont.is_some());
        }
    }

    // The tests below talk to YouTube Music anonymously: `cargo test -- --ignored`.
    fn yt() -> Ytm {
        Ytm::with_auth(None)
    }
    fn count(p: &Page, k: Kind) -> usize {
        p.items.iter().filter(|i| i.kind == k).count()
    }

    #[test]
    #[ignore]
    fn live_search_filters() {
        std::thread::scope(|s| {
            for (f, k) in [(Filter::Songs, Kind::Song), (Filter::Videos, Kind::Song), (Filter::Albums, Kind::Album), (Filter::Artists, Kind::Artist), (Filter::Playlists, Kind::Playlist)] {
                s.spawn(move || {
                    let src = Source::Search("daft punk".into(), f);
                    let p = yt().page(&src, None).unwrap();
                    assert!(count(&p, k) >= 3, "{f:?} {:?}", p.items);
                    for i in p.items.iter().filter(|i| i.kind == Kind::Song) {
                        assert!(!i.sub.is_empty() && i.dur > 0, "{f:?} {i:?}");
                    }
                    if f == Filter::Songs {
                        let more = yt().page(&src, p.cont.as_ref()).unwrap();
                        assert!(count(&more, k) >= 10);
                        assert_ne!(more.items[0], p.items[0]);
                    }
                });
            }
            s.spawn(|| {
                let p = yt().page(&Source::Search("daft punk".into(), Filter::All), None).unwrap();
                assert_eq!(p.items[0].title, "Top result");
                assert!(count(&p, Kind::Artist) > 0 && count(&p, Kind::Song) > 0);
            });
        });
    }

    #[test]
    #[ignore]
    fn live_pages() {
        std::thread::scope(|s| {
            s.spawn(|| {
                let p = yt().page(&Source::browse("MPREb_K8qWMWVqXGi"), None).unwrap();
                assert_eq!(p.title, "Random Access Memories");
                assert!(p.list_id.starts_with("OLAK"));
                let songs: Vec<_> = p.items.iter().filter(|i| i.kind == Kind::Song).collect();
                assert_eq!(songs.len(), 13);
                assert!(songs.iter().all(|i| i.sub.starts_with("Daft Punk") && i.dur > 0 && !i.album.is_empty()), "{songs:?}");
            });
            s.spawn(|| {
                let src = Source::browse("VLPLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI");
                let p = yt().page(&src, None).unwrap();
                assert!(p.items.len() >= 95 && p.items.iter().all(|i| !i.set_id.is_empty()), "{}", p.items.len());
                let more = yt().page(&src, p.cont.as_ref()).unwrap();
                assert!(more.items.len() > 50);
            });
            s.spawn(|| {
                let p = yt().page(&Source::browse("UCRr1xG_2WIDs18a6cIiCxeA"), None).unwrap();
                assert_eq!(p.title, "Daft Punk");
                assert!(count(&p, Kind::Song) >= 5 && count(&p, Kind::Album) >= 5);
                let l = p.items.iter().find(|i| i.kind == Kind::Link && i.id.starts_with("MPAD")).expect("links");
                let all = yt().page(&Source::Browse { id: l.id.clone(), params: l.list_id.clone() }, None).unwrap();
                assert!(all.items.len() > 5, "{l:?}");
            });
            s.spawn(|| {
                // Signed out, Home has a single page, so continuing it is not covered here.
                let p = yt().page(&Source::browse("FEmusic_home"), None).unwrap();
                assert!(count(&p, Kind::Header) >= 1 && p.items.len() > 5);
            });
            s.spawn(|| {
                let r = yt().radio("lYBUbBu4W08").unwrap();
                assert!(r.len() > 20 && r.iter().all(|i| i.dur > 0 && !i.sub.is_empty()), "{r:?}");
                assert_eq!(r[0].id, "lYBUbBu4W08");
            });
            s.spawn(|| {
                let l = yt().lyrics("lYBUbBu4W08").unwrap().unwrap();
                assert!(l.synced && l.lines.len() > 20);
                assert_eq!(l.at(19_000).map(|i| l.lines[i].1.as_str()), Some("We're no strangers to love"));
            });
            s.spawn(|| {
                let e = yt().page(&Source::browse("VLLM"), None).unwrap_err();
                assert!(e.contains("musex login"));
            });
        });
    }
}
