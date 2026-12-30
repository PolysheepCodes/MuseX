mod audio;
mod auth;
mod cast;
mod client;
mod daemon;
mod decode;
mod discord;
mod lyrics;
mod mini;
mod model;
mod now;
mod receive;
mod resolve;
mod store;
mod theme;
mod tui;
mod ytm;

use model::*;

const HELP: &str = "\
MuseX - YouTube Music in the terminal

  musex                     open the player (? inside shows all keys)
  musex mini                mini player, fits any window from one line up
  musex tmux [corner]       pin the mini player to a tmux corner
                            (top-left, top-right, bottom-left, bottom-right)

Account
  musex login               sign in through a browser window
  musex login --from NAME   reuse the session of firefox, chromium, brave, ...
  musex login --paste       paste request headers from the browser's devtools
  musex account             list your channels, including brand accounts
  musex account NAME        switch to one of them (name or list number)
  musex logout              delete the saved session

Control (for scripts and hotkeys)
  musex toggle | next | prev | like | dislike | shuffle | loop | autoplay
  musex volume 60 | +5 | -5
  musex seek 90 | +10 | -10     seconds
  musex history on | off    add played songs to your YouTube Music history
  musex cast                list Chromecast and Google TV devices
  musex cast NAME | off     continue the music there, or here again
  musex receive on | off    let the YouTube Music phone app play here
  musex theme [NAME]        list color themes, or switch to one
  musex theme new NAME [BASE]   make your own, starting from a copy of BASE
  musex theme install FILE|LINK [NAME]   add a theme someone else made
  musex theme remove NAME   remove an installed theme
  musex theme cover on|off  take the colors from the cover art
  musex discord on | off    show what you play on your Discord profile
  musex discord id NUMBER   use your own Discord application for that
  musex cache [MB | clear]  size limit of the song cache (0 turns it off)
  musex status              one line, usable in a status bar
  musex quit                stop the music and the background player
  musex doctor              check that everything needed is installed";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("musex: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let rest = args.get(1..).unwrap_or(&[]);
    let one = |c: Cmd| client::send_once(&[c]).map(|s| println!("{}", status(&s)));
    match args.first().map(String::as_str) {
        None => tui::run(),
        Some("mini") => mini::run(),
        Some("tmux") => mini::tmux(rest),
        Some("daemon") => daemon::run(),
        Some("login") => auth::login(rest),
        Some("account") => auth::account(rest),
        Some("logout") => auth::logout(),
        Some("toggle") => one(Cmd::Toggle),
        Some("next") => one(Cmd::Next),
        Some("prev") => one(Cmd::Prev),
        Some("like") => one(Cmd::Rate(Like::Liked)),
        Some("dislike") => one(Cmd::Rate(Like::Disliked)),
        Some("shuffle") => one(Cmd::Shuffle),
        Some("loop") => one(Cmd::Repeat),
        Some("autoplay") => one(Cmd::Autoplay),
        Some("history") => {
            let on = match rest.first().map(String::as_str) {
                Some("on") => Some(true),
                Some("off") => Some(false),
                None => None,
                _ => return Err("use `musex history on` or `musex history off`".into()),
            };
            let cmds: Vec<Cmd> = on.map(|o| Cmd::History(Some(o))).into_iter().collect();
            let s = client::send_once(&cmds)?;
            println!("history reporting is {}", if s.history { "on" } else { "off" });
            Ok(())
        }
        Some("cast") => match rest.join(" ").as_str() {
            "" => {
                let all = cast::discover(std::time::Duration::from_secs(4))?;
                if all.is_empty() {
                    println!("no Chromecast or Google TV found on this network");
                }
                all.iter().for_each(|d| println!("{}  ({}, {})", d.name, d.model, d.addr));
                Ok(())
            }
            "off" => one(Cmd::Cast(None)),
            name => {
                let d = cast::pick(name)?;
                println!("playing on {}", d.name);
                one(Cmd::Cast(Some(d)))
            }
        },
        Some("receive") => receive(rest.first().map(String::as_str)),
        Some("theme") => theme_cmd(&rest.iter().map(String::as_str).collect::<Vec<_>>()),
        Some("discord") => discord_cmd(&rest.iter().map(String::as_str).collect::<Vec<_>>()),
        Some("cache") => cache(rest.first().map(String::as_str)),
        Some("volume") => one(match amount(rest)? {
            (n, true) => Cmd::VolumeBy(n as i32),
            (n, false) => Cmd::Volume(n.clamp(0, 100) as u8),
        }),
        Some("seek") => one(match amount(rest)? {
            (n, true) => Cmd::SeekBy(n * 1000),
            (n, false) => Cmd::SeekTo(n.max(0) as u64 * 1000),
        }),
        Some("status") => {
            // Must not start a daemon: status bars poll this.
            let s = if client::running() { client::send_once(&[])? } else { State::default() };
            println!("{}", status(&s));
            Ok(())
        }
        Some("quit") => {
            if client::running() {
                client::send_once(&[Cmd::Quit]).ok();
            }
            Ok(())
        }
        Some("doctor") => doctor(),
        Some("help" | "-h" | "--help") => {
            println!("{HELP}");
            Ok(())
        }
        Some("-V" | "--version") => {
            println!("musex {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(c) => Err(format!("unknown command '{c}' (see musex --help)")),
    }
}

fn receive(arg: Option<&str>) -> Result<(), String> {
    match arg {
        Some("off") => {
            client::send_once(&[Cmd::Receive(Some(false))])?;
            println!("phones can no longer play here");
            return Ok(());
        }
        Some("on") => _ = client::send_once(&[Cmd::Receive(Some(true))])?,
        None if !(client::running() && client::send_once(&[])?.receive) => {
            println!("off (musex receive on)");
            return Ok(());
        }
        None => {}
        _ => return Err("use `musex receive on` or `musex receive off`".into()),
    }
    println!("On this network: tap the cast button in the YouTube Music app and choose \"{}\".", receive::title());
    let s = client::connect()?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(20))).ok();
    client::send(&s, &Cmd::PairCode)?;
    let mut code = Err("no code from YouTube; try again".to_string());
    // The first state may still hold an old code.
    let mut cleared = false;
    client::listen(s, |m| {
        match m {
            Msg::State(s) if s.code.is_empty() => cleared = true,
            Msg::State(s) if cleared => code = Ok(s.code),
            Msg::Toast(t) => code = Err(t),
            _ => {}
        }
        code.is_err()
    });
    println!("Otherwise: choose \"Link with TV code\" there and enter {}  (valid for a few minutes)", code?);
    Ok(())
}

fn theme_cmd(args: &[&str]) -> Result<(), String> {
    match args {
        [] => {
            let s = if client::running() { client::send_once(&[])? } else { State::default() };
            let now = if s.theme.is_empty() { theme::DEFAULT } else { &s.theme };
            let all = theme::all();
            for f in theme::Folder::ALL {
                println!("{}", f.title());
                for t in all.iter().filter(|t| t.folder == f) {
                    let by = if t.author.is_empty() { String::new() } else { format!(" by {}", t.author) };
                    let note = t.theme.as_ref().err().map(|e| format!("  ({e})")).unwrap_or_default();
                    println!("  {} {}{by}{note}", if t.name == now { "●" } else { " " }, t.name);
                }
            }
        }
        ["cover", on @ ("on" | "off")] => {
            client::send_once(&[Cmd::CoverColors(Some(*on == "on"))])?;
            println!("colors from the cover art are {on}");
        }
        ["cover", ..] => return Err("use `musex theme cover on` or `musex theme cover off`".into()),
        ["install", from, name @ ..] => {
            let n = theme::install(from, name.first().copied())?;
            println!("installed {n}; use it with: musex theme {n}");
        }
        ["remove", name] => {
            theme::remove(name)?;
            println!("removed {name}");
            if client::running() && client::send_once(&[])?.theme == *name {
                client::send_once(&[Cmd::Theme(String::new())])?;
            }
        }
        ["install" | "remove", ..] => return Err("use `musex theme install FILE|LINK [NAME]` or `musex theme remove NAME`".into()),
        ["new"] => return Err("give it a name: musex theme new NAME".into()),
        ["new", name, base @ ..] => {
            let n = theme::create(name, base.first().copied().unwrap_or(theme::DEFAULT))?;
            client::send_once(&[Cmd::Theme(n.clone())])?;
            let p = theme::file(&n).unwrap_or_default();
            println!("{}\nEdit and save it; an open player shows the change at once.", p.display());
        }
        [name, ..] => {
            theme::load(name)?;
            client::send_once(&[Cmd::Theme(name.to_string())])?;
            println!("theme: {name}");
        }
    }
    Ok(())
}

const NO_ID: &str = "Discord needs an application id, which also sets the name it shows:
  1. open https://discord.com/developers/applications and create an application called MuseX
  2. copy its Application ID
  3. run: musex discord id NUMBER";

fn discord_cmd(args: &[&str]) -> Result<(), String> {
    match args {
        [] if !(client::running() && client::send_once(&[])?.discord) => {
            println!("off (musex discord on)");
            return Ok(());
        }
        [] => {}
        ["off"] => {
            client::send_once(&[Cmd::Discord(false)])?;
            println!("your songs are no longer shown on Discord");
            return Ok(());
        }
        ["id", n] => {
            discord::set_app_id(n)?;
            client::send_once(&[Cmd::Discord(true)])?;
        }
        ["on"] if discord::app_id().is_empty() => return Err(NO_ID.into()),
        ["on"] => _ = client::send_once(&[Cmd::Discord(true)])?,
        _ => return Err("use `musex discord on`, `musex discord off` or `musex discord id NUMBER`".into()),
    }
    for _ in 0..30 {
        match client::send_once(&[])?.discord_status.as_str() {
            "" => std::thread::sleep(std::time::Duration::from_millis(200)),
            discord::CONNECTED => {
                println!("on: Discord shows the song while one is playing");
                return Ok(());
            }
            _ if discord::app_id().is_empty() => return Err(NO_ID.into()),
            e => {
                println!("on, but {e}");
                return Ok(());
            }
        }
    }
    println!("on, but Discord does not answer");
    Ok(())
}

fn cache(arg: Option<&str>) -> Result<(), String> {
    match arg {
        None => {}
        Some("clear") => store::clear_cache(),
        Some(n) => store::set_cache_limit(n.parse().map_err(|_| "use a size in MB, or `clear`")?)?,
    }
    let [c, d] = store::usage().map(|(n, b)| format!("{n} songs, {} MB", b >> 20));
    println!("cache: {c} (limit {} MB)\ndownloads: {d}", store::cache_limit());
    Ok(())
}

/// A number, and whether it is relative (explicit sign).
fn amount(a: &[String]) -> Result<(i64, bool), String> {
    let s = a.first().ok_or("a number is required, e.g. 60, +5 or -5")?;
    let n = s.parse::<i32>().map_err(|_| format!("'{s}' is not a number"))?;
    Ok((n as i64, s.starts_with(['+', '-'])))
}

fn status(s: &State) -> String {
    let Some(t) = &s.track else { return "nothing playing".into() };
    let icon = if s.playing { "▶" } else { "⏸" };
    let by = if t.sub.is_empty() { String::new() } else { format!(" – {}", t.sub) };
    format!("{icon} {}{by} {}/{}", t.title, clock(s.pos_ms / 1000), clock(t.dur as u64))
}

fn doctor() -> Result<(), String> {
    let mut ok = true;
    let mut check = |name: &str, good: bool, yes: String, no: &str| {
        println!("{} {name}: {}", if good { "✓" } else { "✗" }, if good { &yes } else { no });
        ok &= good;
    };
    let y = resolve::ytdlp();
    check("yt-dlp", y.is_ok(), y.as_ref().map(|p| p.display().to_string()).unwrap_or_default(), "missing (Arch: sudo pacman -S yt-dlp yt-dlp-ejs)");
    let js = auth::which("deno").or_else(|| auth::which("node"));
    check("JavaScript runtime", js.is_some(), js.map(|p| p.display().to_string()).unwrap_or_default(), "missing; yt-dlp needs deno or node");
    let ff = auth::which("ffmpeg");
    check("ffmpeg", ff.is_some(), ff.map(|p| p.display().to_string()).unwrap_or_default(), "missing; only needed for the rare song without an AAC stream");
    let who = ytm::Ytm::new();
    if who.signed_in() {
        let n = who.account_name();
        check("account", n.is_ok(), n.clone().unwrap_or_default(), &n.err().unwrap_or_default());
    } else {
        println!("- account: not signed in (musex login)");
    }
    if ok { Ok(()) } else { Err("some requirements are missing".into()) }
}
