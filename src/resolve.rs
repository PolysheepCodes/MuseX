//! Turns a videoId into a direct audio URL by running yt-dlp once and letting it exit,
//! so its Python interpreter costs memory only for the few seconds it is needed.
use crate::auth;
use crate::model::*;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Stream {
    pub url: String,
    pub user_agent: String,
    pub dur: u32,
    pub quality: String,
    pub expires: Instant,
    /// Without Premium, URLs are refused for the few seconds an ad would have played.
    pub ready: Instant,
    /// Plain AAC in MP4 over HTTPS, which we can decode ourselves.
    pub native: bool,
    /// Local copy, complete or being filled.
    pub disk: Option<Arc<crate::store::Disk>>,
}

pub fn ytdlp() -> Result<PathBuf, String> {
    std::env::var_os("MUSEX_YTDLP")
        .map(PathBuf::from)
        .or_else(|| Some(data_dir().join("yt-dlp")).filter(|p| p.is_file()))
        .or_else(|| auth::which("yt-dlp"))
        .ok_or_else(|| "yt-dlp is not installed (Arch: sudo pacman -S yt-dlp yt-dlp-ejs)".into())
}

/// Cookie copies of interrupted runs. Only for the daemon, which is the only one making them.
pub fn remove_jars() {
    for e in std::fs::read_dir(runtime_dir()).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("jar-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A cancellable yt-dlp run.
#[derive(Clone, Default)]
pub struct Job(Arc<Mutex<(bool, Option<Child>)>>);

impl Job {
    pub fn cancel(&self) {
        let mut j = self.0.lock().unwrap();
        j.0 = true;
        if let Some(c) = &mut j.1 {
            let _ = c.kill();
        }
    }

    /// Blocks. `None` means cancelled.
    pub fn run(&self, id: &str) -> Option<Result<Stream, String>> {
        // Skipping quickly through a queue must not launch an interpreter per track.
        std::thread::sleep(Duration::from_millis(150));
        let signed_in = auth::load().is_some();
        let mut res = self.attempt(id, signed_in)?;
        if res.is_err() && signed_in {
            // Expired cookies break even public tracks; those still play anonymously.
            res = self.attempt(id, false)?.or(res);
        }
        Some(res)
    }

    fn attempt(&self, id: &str, cookies: bool) -> Option<Result<Stream, String>> {
        let bin = match ytdlp() {
            Ok(b) => b,
            Err(e) => return Some(Err(e)),
        };
        let mut cmd = Command::new(bin);
        cmd.args(["--ignore-config", "--no-playlist", "--no-warnings", "--no-progress", "--js-runtimes", "deno", "--js-runtimes", "node"])
            .args(["--socket-timeout", "15"])
            // 141 is Premium's 256k AAC and 140 the standard 128k one; the rest needs ffmpeg.
            .args(["-f", "141/140/774/251/bestaudio/best"])
            .args(["-O", "%(url)s\n%(duration)s\n%(acodec)s\n%(abr)s\n%(protocol)s:%(ext)s\n%(available_at)s\n%(http_headers)j"]);
        // yt-dlp rewrites its cookie file on exit, so give it a disposable copy.
        let mut jar = None;
        if cookies {
            let p = runtime_dir().join(format!("jar-{}-{id}.txt", std::process::id()));
            if std::fs::read(auth::cookie_file()).and_then(|d| private_write(&p, &d)).is_ok() {
                cmd.arg("--cookies").arg(&p);
                cmd.args(["--extractor-args", "youtube:player_client=default,web_music"]);
                jar = Some(p);
            }
        }
        cmd.arg("--").arg(format!("https://music.youtube.com/watch?v={id}"));
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let out = self.exec(cmd);
        if let Some(p) = jar {
            let _ = std::fs::remove_file(p);
        }
        let (ok, out, err) = match out? {
            Ok(o) => o,
            Err(e) => return Some(Err(e)),
        };
        if !ok {
            let line = err.lines().find(|l| l.starts_with("ERROR")).unwrap_or("yt-dlp failed");
            let msg = line.trim_start_matches("ERROR: ").trim_start_matches(&format!("[youtube] {id}: "));
            return Some(Err(msg.chars().take(160).collect()));
        }
        Some(parse(&out).ok_or_else(|| "unexpected yt-dlp output".to_string()))
    }

    fn exec(&self, mut cmd: Command) -> Option<Result<(bool, String, String), String>> {
        let (mut so, mut se);
        {
            let mut j = self.0.lock().unwrap();
            if j.0 {
                return None;
            }
            let mut c = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return Some(Err(format!("could not run yt-dlp: {e}"))),
            };
            so = c.stdout.take().unwrap();
            se = c.stderr.take().unwrap();
            j.1 = Some(c);
        }
        let errs = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = se.read_to_end(&mut s);
            s
        });
        let mut out = Vec::new();
        let _ = so.read_to_end(&mut out);
        let err = errs.join().unwrap_or_default();
        let mut j = self.0.lock().unwrap();
        let ok = j.1.take().and_then(|mut c| c.wait().ok()).is_some_and(|s| s.success());
        if j.0 {
            return None;
        }
        Some(Ok((ok, String::from_utf8_lossy(&out).into(), String::from_utf8_lossy(&err).into())))
    }
}

fn parse(out: &str) -> Option<Stream> {
    let mut l = out.lines();
    let url = l.next().filter(|u| u.starts_with("http"))?.to_string();
    let dur = l.next()?.parse::<f64>().unwrap_or(0.0) as u32;
    let codec = l.next()?.split('.').next()?.replace("mp4a", "aac");
    let abr = l.next()?.parse::<f64>().unwrap_or(0.0).round();
    let container = l.next()?;
    let native = codec == "aac" && container == "https:m4a";
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let ad = l.next()?.parse::<u64>().map_or(0, |t| t.saturating_sub(now)).min(30);
    let headers: serde_json::Value = serde_json::from_str(l.next()?).ok()?;
    let left = url
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("expire=")?.parse::<u64>().ok())
        .and_then(|e| e.checked_sub(now))
        .unwrap_or(3600);
    Some(Stream {
        url,
        dur,
        user_agent: headers["User-Agent"].as_str().unwrap_or("Mozilla/5.0").into(),
        ready: Instant::now() + Duration::from_secs(ad),
        native,
        disk: None,
        quality: format!("{codec} {abr}k"),
        // Leave enough margin to finish the song on this URL.
        expires: Instant::now() + Duration::from_secs(left.saturating_sub(900)),
    })
}
