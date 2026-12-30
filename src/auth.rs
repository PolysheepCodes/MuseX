//! Login. Google offers no password API, so credentials are browser cookies, stored in
//! Netscape format because both our API client and yt-dlp can use the same file.
use crate::model::*;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use crate::ytm::Ytm;
use std::process::{Command, Stdio};

/// Comment line in the cookie file; yt-dlp ignores it.
const PAGE: &str = "# musex-channel: ";

pub fn cookie_file() -> PathBuf {
    config_dir().join("cookies.txt")
}

#[derive(Clone, Default)]
pub struct Auth {
    pub cookie: String,
    pub sapisid: String,
    /// Which signed-in Google account to use, for multi-account sessions.
    pub user: String,
    /// Brand account (channel) to act as; empty for the Google account's own channel.
    pub page: String,
}

/// A channel this login can act as.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub name: String,
    pub detail: String,
    pub page: String,
}

pub fn load() -> Option<Auth> {
    parse(&std::fs::read_to_string(cookie_file()).ok()?)
}

fn parse(text: &str) -> Option<Auth> {
    let mut auth = Auth { user: "0".into(), ..Default::default() };
    let mut jar: Vec<(&str, &str)> = vec![];
    for line in text.lines() {
        if let Some(u) = line.strip_prefix("# musex-authuser: ") {
            auth.user = u.trim().into();
        }
        if let Some(p) = line.strip_prefix(PAGE) {
            auth.page = p.trim().into();
        }
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        let f: Vec<&str> = line.split('\t').collect();
        if line.starts_with('#') || f.len() < 7 || !is_youtube(f[0]) {
            continue;
        }
        jar.push((f[5], f[6].trim_end()));
    }
    let find = |n: &str| jar.iter().find(|c| c.0 == n).map(|c| c.1.to_string());
    auth.sapisid = find("__Secure-3PAPISID").or_else(|| find("SAPISID"))?;
    auth.cookie = jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    Some(auth)
}

fn is_youtube(domain: &str) -> bool {
    matches!(domain, ".youtube.com" | "youtube.com" | "music.youtube.com" | ".music.youtube.com")
}

/// Keep only YouTube cookies: we have no business storing the rest of the browser's jar.
fn filter_jar(text: &str) -> String {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for l in text.lines() {
        let bare = l.strip_prefix("#HttpOnly_").unwrap_or(l);
        if !bare.starts_with('#') && is_youtube(bare.split('\t').next().unwrap_or("")) {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// Convert request headers copied from browser devtools into a cookie file.
fn from_headers(text: &str) -> Option<String> {
    let mut cookie = None;
    let mut user = "0".to_string();
    let mut page = String::new();
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    for (i, l) in lines.iter().enumerate() {
        // Chrome copies "name:\nvalue" or "name: value"; "Copy as cURL" gives -H 'name: value'.
        let l = l.trim_start_matches("-H ").trim_start_matches("-b ").trim_start_matches(['\'', '"', '$']);
        let low = l.to_ascii_lowercase();
        let value = |name: &str| -> Option<String> {
            let rest = &l[low.strip_prefix(name).map(|r| l.len() - r.len())?..];
            let rest = rest.trim_start_matches(':').trim();
            let v = if rest.is_empty() { lines.get(i + 1).copied().unwrap_or("") } else { rest };
            Some(v.trim_end_matches('\\').trim().trim_end_matches(['\'', '"']).to_string())
        };
        if let Some(v) = value("cookie") {
            cookie = Some(v);
        } else if let Some(v) = value("x-goog-authuser") {
            user = v;
        } else if let Some(v) = value("x-goog-pageid") {
            page = v;
        } else if l.contains("APISID=") && cookie.is_none() {
            cookie = Some(l.trim_end_matches('\\').trim().trim_end_matches(['\'', '"']).to_string());
        }
    }
    let mut out = format!("# Netscape HTTP Cookie File\n# musex-authuser: {user}\n");
    if !page.is_empty() {
        out.push_str(&format!("{PAGE}{page}\n"));
    }
    for c in cookie?.split(';') {
        if let Some((k, v)) = c.trim().split_once('=') {
            out.push_str(&format!(".youtube.com\tTRUE\t/\tTRUE\t2147483647\t{k}\t{v}\n"));
        }
    }
    Some(out)
}

fn have(bin: &str) -> bool {
    which(bin).is_some()
}

pub fn which(bin: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(bin)).find(|p| p.is_file())
}

/// Let yt-dlp decrypt a browser's cookie store and return the YouTube part.
fn export(spec: &str) -> Result<String, String> {
    let dir = runtime_dir();
    private_dir(&dir).map_err(|e| e.to_string())?;
    let out = dir.join(format!("login-{}.txt", std::process::id()));
    private_write(&out, b"# Netscape HTTP Cookie File\n").map_err(|e| e.to_string())?;
    // yt-dlp exits non-zero because no URL is given, but the jar is still written.
    let res = Command::new(crate::resolve::ytdlp()?)
        .args(["--ignore-config", "--cookies-from-browser", spec, "--cookies"])
        .arg(&out)
        .stdin(Stdio::null())
        .output();
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    let res = res.map_err(|e| format!("could not run yt-dlp: {e}"))?;
    let jar = filter_jar(&text);
    if parse(&jar).is_none() {
        let err = String::from_utf8_lossy(&res.stderr);
        let why = err.lines().find(|l| l.contains("ERROR")).unwrap_or("no signed-in YouTube session found there");
        return Err(why.to_string());
    }
    Ok(jar)
}

/// Open a throwaway browser profile on Google's own sign-in page.
/// Using a separate profile that is discarded afterwards also keeps the session stable:
/// Google rotates cookies of sessions that stay open in a browser.
fn browser_login() -> Result<String, String> {
    let profile = state_dir().join("login-profile");
    let _ = std::fs::remove_dir_all(&profile);
    private_dir(&profile).map_err(|e| e.to_string())?;
    let url = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
    let chromes = ["chromium", "google-chrome-stable", "google-chrome", "brave", "vivaldi-stable"];
    let (mut cmd, spec) = if let Some(b) = chromes.iter().find(|b| have(b)) {
        let mut c = Command::new(b);
        c.arg(format!("--user-data-dir={}", profile.display()))
            .args(["--password-store=basic", "--no-first-run", "--no-default-browser-check", url]);
        (c, format!("chromium+basictext:{}", profile.display()))
    } else if have("firefox") {
        let mut c = Command::new("firefox");
        c.args(["--no-remote", "--profile"]).arg(&profile).arg(url);
        (c, format!("firefox:{}", profile.display()))
    } else {
        return Err("no supported browser found; use `musex login --paste`".into());
    };
    println!("A separate browser window is opening on Google's sign-in page.\n");
    println!("  1. Sign in with your email and password (MuseX never sees them).");
    println!("  2. Wait until YouTube Music has loaded.");
    println!("  3. Close that window.\n\nWaiting for the window to close...");
    let status = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let jar = status.map_err(|e| e.to_string()).and_then(|_| export(&spec));
    let _ = std::fs::remove_dir_all(&profile);
    jar
}

fn paste() -> Result<String, String> {
    println!("1. Open https://music.youtube.com in your browser, signed in.");
    println!("2. Press F12, open the Network tab, and click around until a `browse` request shows up.");
    println!("3. Copy its request headers (or \"Copy as cURL\") and paste them here.");
    println!("4. Press Ctrl-D. (Nothing is shown while pasting, because this is your login.)\n");
    std::io::stdout().flush().ok();
    // Read a cookie line longer than the tty's 4096-byte canonical limit.
    let _raw = NonCanonical::enable();
    let mut text = vec![];
    for b in std::io::stdin().lock().bytes() {
        match b.map_err(|e| e.to_string())? {
            4 => break, // Ctrl-D is an ordinary character in this mode
            b => text.push(b),
        }
    }
    let text = String::from_utf8_lossy(&text);
    from_headers(&text).ok_or_else(|| "no cookie header found in the pasted text".into())
}

/// Turns off line-buffered tty input, which would truncate long pasted cookie headers.
struct NonCanonical(libc::termios);
impl NonCanonical {
    fn enable() -> Option<Self> {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let old = t;
            // Echo is off too: these are secrets.
            t.c_lflag &= !(libc::ICANON | libc::ECHO);
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Some(NonCanonical(old))
        }
    }
}
impl Drop for NonCanonical {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

pub fn login(args: &[String]) -> Result<(), String> {
    let jar = match args.first().map(String::as_str) {
        None => browser_login()?,
        Some("--from") => export(args.get(1).ok_or("usage: musex login --from <firefox|chromium|brave|...>")?)?,
        Some("--paste") => paste()?,
        Some(a) => return Err(format!("unknown option {a}; try --from <browser> or --paste")),
    };
    let auth = parse(&jar).ok_or("those cookies are not from a signed-in session (SAPISID is missing)")?;
    let yt = Ytm::with_auth(Some(auth.clone()));
    let name = yt.account_name()?;
    save(&cookie_file(), &jar)?;
    // The login is good at this point; failing to list channels must not undo it.
    let channels = yt.channels().unwrap_or_default();
    if auth.page.is_empty() && channels.len() > 1 {
        println!("This login has several channels:");
        list(&channels, "");
        print!("Which one has your music? [1-{}, enter for 1] ", channels.len());
        std::io::stdout().flush().ok();
        let mut l = String::new();
        std::io::stdin().read_line(&mut l).ok();
        let pick = if l.trim().is_empty() { "1" } else { l.trim() };
        return switch(&choose(&channels, pick)?);
    }
    reload()?;
    println!("Signed in as {name}. Run `musex` to start.");
    Ok(())
}

fn reload() -> Result<(), String> {
    if crate::client::running() {
        crate::client::send_once(&[Cmd::ReloadAuth])?;
    }
    Ok(())
}

fn list(channels: &[Channel], current: &str) {
    for (i, c) in channels.iter().enumerate() {
        let mark = if c.page == current { "*" } else { " " };
        println!("{mark} {}. {}  {}", i + 1, c.name, c.detail);
    }
}

/// Pick by list number or by (part of the) name.
fn choose(channels: &[Channel], pick: &str) -> Result<Channel, String> {
    let p = pick.to_lowercase();
    if let Some(c) = channels.iter().find(|c| c.name.to_lowercase() == p) {
        return Ok(c.clone());
    }
    if let Some(c) = pick.parse::<usize>().ok().and_then(|n| channels.get(n.checked_sub(1)?)) {
        return Ok(c.clone());
    }
    let hits: Vec<_> = channels.iter().filter(|c| c.name.to_lowercase().contains(&p)).collect();
    match hits[..] {
        [c] => Ok(c.clone()),
        [] => Err(format!("no channel matches '{pick}' (see `musex account`)")),
        _ => Err(format!("'{pick}' matches several channels; use its number from `musex account`")),
    }
}

/// `musex account [number | name | --id ID]`
pub fn account(args: &[String]) -> Result<(), String> {
    let auth = load().ok_or("sign in first: run `musex login`")?;
    // Asked as the Google account itself, which always sees every channel.
    let channels = || Ytm::with_auth(Some(Auth { page: String::new(), ..auth.clone() })).channels();
    match args {
        [] => {
            let c = channels()?;
            if c.is_empty() {
                return Err("YouTube listed no channels; use `musex account --id ID` (youtube.com/account_advanced or the x-goog-pageid request header shows it)".into());
            }
            list(&c, &auth.page);
            println!("\nSwitch with `musex account <number or name>`.");
            Ok(())
        }
        [flag, id] if flag == "--id" => {
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return Err("the id is a long number".into());
            }
            switch(&Channel { name: String::new(), detail: String::new(), page: id.clone() })
        }
        _ => switch(&choose(&channels()?, &args.join(" "))?),
    }
}

/// Check that YouTube accepts the channel, then make it the active one.
fn switch(c: &Channel) -> Result<(), String> {
    let auth = load().ok_or("sign in first: run `musex login`")?;
    let name = Ytm::with_auth(Some(Auth { page: c.page.clone(), ..auth })).account_name()?;
    if !c.name.is_empty() && name != c.name {
        return Err(format!("YouTube answered as '{name}' instead of '{}'; nothing was changed", c.name));
    }
    let jar = std::fs::read_to_string(cookie_file()).map_err(|e| e.to_string())?;
    save(&cookie_file(), &with_page(&jar, &c.page))?;
    reload()?;
    println!("Now using {name}. Reopen any MuseX window that is already open.");
    Ok(())
}

fn with_page(jar: &str, page: &str) -> String {
    let mut out: String = jar.lines().filter(|l| !l.starts_with(PAGE)).map(|l| format!("{l}\n")).collect();
    if !page.is_empty() {
        out.push_str(&format!("{PAGE}{page}\n"));
    }
    out
}

fn save(path: &Path, jar: &str) -> Result<(), String> {
    private_dir(&config_dir()).and_then(|_| private_write(path, jar.as_bytes())).map_err(|e| e.to_string())
}

pub fn logout() -> Result<(), String> {
    match std::fs::remove_file(cookie_file()) {
        Ok(()) => println!("Signed out (saved session deleted)."),
        Err(_) => println!("Not signed in."),
    }
    if crate::client::running() {
        crate::client::send_once(&[Cmd::ReloadAuth])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_in_every_copy_format() {
        for text in [
            "accept: */*\ncookie: A=1; __Secure-3PAPISID=abc/def; B=x=y\nx-goog-authuser: 2",
            "Cookie:\nA=1; __Secure-3PAPISID=abc/def; B=x=y\nX-Goog-AuthUser:\n2",
            "curl 'https://x' \\\n  -H 'x-goog-authuser: 2' \\\n  -b 'A=1; __Secure-3PAPISID=abc/def; B=x=y' \\",
        ] {
            let a = parse(&from_headers(text).unwrap()).unwrap();
            assert_eq!((a.sapisid.as_str(), a.user.as_str()), ("abc/def", "2"), "{text}");
            assert_eq!(a.cookie, "A=1; __Secure-3PAPISID=abc/def; B=x=y");
        }
    }

    #[test]
    fn channel_selection() {
        let jar = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tq\n";
        let brand = with_page(&with_page(jar, "111"), "222");
        let a = parse(&brand).unwrap();
        assert_eq!((a.page.as_str(), a.cookie.as_str()), ("222", "SAPISID=q"));
        assert_eq!(with_page(&brand, ""), jar);
        assert_eq!(parse(&from_headers("cookie: SAPISID=q\nx-goog-pageid: 333").unwrap()).unwrap().page, "333");
        let c = |n: &str| Channel { name: n.into(), detail: String::new(), page: n.into() };
        let all = [c("Me"), c("My Music"), c("My Other")];
        assert_eq!(choose(&all, "2").unwrap().name, "My Music");
        assert_eq!(choose(&all, "music").unwrap().name, "My Music");
        assert_eq!(choose(&all, "me").unwrap().name, "Me");
        assert!(choose(&all, "my").is_err() && choose(&all, "0").is_err() && choose(&all, "9").is_err());
    }

    #[test]
    fn jar_keeps_only_youtube() {
        let jar = filter_jar(
            "# c\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tq\n.bank.com\tTRUE\t/\tTRUE\t0\tS\tsecret\n.notyoutube.com\tTRUE\t/\tTRUE\t0\tS\tsecret\n",
        );
        assert!(!jar.contains("secret"));
        assert_eq!(parse(&jar).unwrap().cookie, "SAPISID=q");
    }
}
