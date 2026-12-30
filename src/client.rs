//! Client side of the daemon socket.
use crate::model::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn socket() -> std::path::PathBuf {
    runtime_dir().join("sock")
}

pub fn running() -> bool {
    UnixStream::connect(socket()).is_ok()
}

/// Connect, launching the daemon first if needed.
pub fn connect() -> Result<UnixStream, String> {
    if let Ok(s) = UnixStream::connect(socket()) {
        return Ok(s);
    }
    let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    cmd.arg("daemon").current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Its own session, so closing the terminal does not take the music down.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map_err(|e| format!("could not start the player daemon: {e}"))?;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(50));
        if let Ok(s) = UnixStream::connect(socket()) {
            return Ok(s);
        }
    }
    Err(format!("the player daemon did not start; run `musex daemon` to see why ({})", socket().display()))
}

pub fn send(mut s: &UnixStream, cmd: &Cmd) -> Result<(), String> {
    let mut line = serde_json::to_vec(cmd).map_err(|e| e.to_string())?;
    line.push(b'\n');
    s.write_all(&line).map_err(|_| "lost connection to the player daemon".to_string())
}

/// Reads messages until the connection closes or `f` returns false.
pub fn listen(s: UnixStream, mut f: impl FnMut(Msg) -> bool) {
    for line in BufReader::new(s).lines() {
        let Ok(line) = line else { return };
        if let Ok(m) = serde_json::from_str(&line)
            && !f(m)
        {
            return;
        }
    }
}

/// Send commands and wait until the daemon has processed them; returns the resulting state.
pub fn send_once(cmds: &[Cmd]) -> Result<State, String> {
    let s = connect()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok();
    for c in cmds {
        send(&s, c)?;
    }
    // Half-close: the daemon handles everything sent, answers with a final state and hangs up.
    s.shutdown(std::net::Shutdown::Write).ok();
    let mut last = None;
    listen(s, |m| {
        if let Msg::State(st) = m {
            last = Some(st);
        }
        true
    });
    last.ok_or_else(|| "no answer from the player daemon".into())
}
