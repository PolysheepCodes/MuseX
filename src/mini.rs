//! Mini player that adapts to whatever size it is given, from one line up.
use crate::model::*;
use crate::now::*;
use crate::theme;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::process::Command;
use std::sync::mpsc;

/// What the area above the fixed lines shows.
#[derive(Clone, Copy, PartialEq)]
enum Show {
    Viz,
    Lyrics,
}

pub fn run() -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let mut now = Now::new(tx.clone(), false)?;
    let mut show = Show::Viz;
    let mut term = start_terminal()?;
    read_input(tx);
    let mut res = Ok(());
    'run: loop {
        let h = term.size().map_or(0, |s| s.height);
        now.want(show == Show::Viz && h >= 5, h >= 4);
        if let Err(e) = term.draw(|f| draw(f, &now, show)) {
            res = Err(e.to_string());
            break;
        }
        let mut ev = now.wait(&rx, true);
        while let Some(e) = ev {
            match e {
                Ui::Key(k) => match k.code {
                    KeyCode::Char('q') | KeyCode::Esc => break 'run,
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break 'run,
                    KeyCode::Char('v') => show = if show == Show::Viz { Show::Lyrics } else { Show::Viz },
                    KeyCode::Char('<') => now.nudge(-250),
                    KeyCode::Char('>') => now.nudge(250),
                    KeyCode::Char('J') => now.scroll += 1,
                    KeyCode::Char('K') => now.scroll = now.scroll.saturating_sub(1),
                    _ => {
                        if let Some(c) = player_key(k) {
                            now.send(c);
                        }
                    }
                },
                Ui::Mouse(m) => {
                    let hit = now.hit(&m);
                    // The wheel means volume everywhere except on lyrics.
                    let hit = hit.or_else(|| Some((Rect::default(), Hit::Bar)));
                    now.mouse(&m, &hit);
                }
                Ui::Daemon(Msg::State(s)) => now.on_state(s),
                Ui::Daemon(Msg::Viz(v)) => now.viz = v,
                Ui::Daemon(Msg::Toast(t)) => now.say(t),
                Ui::Cover(id, c) => now.on_cover(id, c),
                Ui::ThemeFile => now.load_theme(),
                Ui::Lost => now.lost(),
                Ui::Lyrics(id, d, l) => now.on_lyrics(id, d, l),
                Ui::InputClosed => break 'run,
                _ => {}
            }
            ev = rx.try_recv().ok();
        }
    }
    stop_terminal();
    res
}

fn draw(f: &mut Frame, now: &Now, show: Show) {
    now.clear_zones();
    let a = f.area();
    now.paint(f, a);
    let w = a.width as usize;
    let (title, artist) = now.st.track.as_ref().map_or(("Nothing playing", ""), |t| (t.title.as_str(), t.sub.as_str()));
    let toast = now.toast.as_ref().map(|t| t.0.clone());
    let row = |i: u16| Rect { x: a.x, y: a.y + i, width: a.width, height: 1 };
    if a.height == 0 {
        return;
    }
    if a.height <= 2 {
        let time = format!(" {}", clock(now.pos() / 1000));
        let name = toast.unwrap_or_else(|| if artist.is_empty() { title.into() } else { format!("{title} – {artist}") });
        let l = Line::from(vec![Span::raw(now.icon()).fg(accent()), " ".into(), fit(&name, w.saturating_sub(2 + time.len())).into(), time.fg(dim())]);
        f.render_widget(Paragraph::new(l), row(0));
        now.zone(row(0), Hit::Cmd(Cmd::Toggle));
        if a.height == 2 {
            now.draw_progress(f, row(1));
        }
        return;
    }
    let flags = now.flags(true);
    let used: usize = flags.iter().map(|s| s.0.width()).sum();
    let mut second: Vec<Segment> = vec![("  ".into(), None), (Span::raw(fit(artist, w.saturating_sub(used + 3))).fg(dim()), None), (" ".into(), None)];
    second.extend(flags);
    let top = vec![
        (Span::raw(now.icon()).fg(accent()), Some(Hit::Cmd(Cmd::Toggle))),
        (" ".into(), None),
        (Span::raw(fit(title, w.saturating_sub(6))).bold(), Some(Hit::Cmd(Cmd::Toggle))),
        (" «".into(), Some(Hit::Cmd(Cmd::Prev))),
        (" »".into(), Some(Hit::Cmd(Cmd::Next))),
    ];
    now.segments(f, row(0), top);
    match toast {
        Some(t) => f.render_widget(Paragraph::new(fit(&t, w)).fg(theme::current().warning), row(1)),
        None => now.segments(f, row(1), second),
    }
    let bottom = a.height - 1;
    now.draw_progress(f, row(bottom));
    let lyric = |f: &mut Frame, i| f.render_widget(Paragraph::new(fit(&now.lyric_line(), w)).fg(accent()).italic(), row(i));
    let mid = Rect { x: a.x, y: a.y + 2, width: a.width, height: a.height - 3 };
    match show {
        _ if mid.height == 0 => {}
        Show::Lyrics => now.draw_lyrics(f, mid),
        Show::Viz if mid.height == 1 => lyric(f, 2),
        Show::Viz => {
            now.draw_viz(f, Rect { height: mid.height - 1, ..mid });
            lyric(f, bottom - 1);
        }
    }
}

/// `musex tmux [corner]`: pin the mini player to a corner of the current tmux window.
pub fn tmux(args: &[String]) -> Result<(), String> {
    if std::env::var_os("TMUX").is_none() {
        return Err("not inside tmux; use `musex mini` in any small terminal instead".into());
    }
    let corner = args.first().map_or("bottom-right", String::as_str);
    let (top, left) = match corner {
        "top-left" => (true, true),
        "top-right" => (true, false),
        "bottom-left" => (false, true),
        "bottom-right" => (false, false),
        _ => return Err("corner must be top-left, top-right, bottom-left or bottom-right".into()),
    };
    let tmux = |args: &[&str]| -> Result<String, String> {
        let o = Command::new("tmux").args(args).output().map_err(|e| format!("tmux: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
        }
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let run = format!("'{}' mini", exe.display().to_string().replace('\'', r"'\''"));
    let size = tmux(&["display-message", "-p", "#{window_width} #{window_height}"])?;
    let mut it = size.split(' ').filter_map(|n| n.parse::<u16>().ok());
    let (ww, wh) = (it.next().unwrap_or(80), it.next().unwrap_or(24));
    let (w, h) = (38.min(ww), 8.min(wh));
    let x = if left { 0 } else { ww.saturating_sub(w + 1) };
    let y = if top { 0 } else { wh.saturating_sub(h + 1) };
    // Floating panes exist since tmux 3.7; older versions get a small regular pane.
    let (sw, sh, sx, sy) = (w.to_string(), h.to_string(), x.to_string(), y.to_string());
    if tmux(&["new-pane", "-d", "-x", &sw, "-y", &sh, "-X", &sx, "-Y", &sy, &run]).is_ok() {
        return Ok(());
    }
    let mut split = vec!["split-window", "-d", "-h", "-l", &sw];
    if left {
        split.push("-b");
    }
    split.extend(["-P", "-F", "#{pane_id}", &run]);
    let pane = tmux(&split)?;
    // Give the rest of that column back to a shell so the player only takes the corner.
    let rest = wh.saturating_sub(h + 1).to_string();
    let mut fill = vec!["split-window", "-d", "-v", "-l", &rest, "-t", &pane];
    if !top {
        fill.push("-b");
    }
    tmux(&fill).map(|_| ())
}
