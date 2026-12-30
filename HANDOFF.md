# MuseX handoff

For whoever continues this project, human or AI agent. It says what exists, why it is built
this way, how to test it, what is known to work, and what is not.

**Keep this file current.** Update it in the same commit as any change to structure, protocol,
behavior, tools or known problems, and add an entry to the [progress log](#progress-log). The
file is public: never put account data, device or network names, or home paths in it.

Last updated: 2026-12-30.

Contents: [Summary](#summary) · [Goals](#goals-and-owner-preferences) ·
[Architecture](#architecture) · [Files](#files) · [How things work](#how-things-work) ·
[Data on disk](#data-on-disk) · [Protocol](#client-daemon-protocol) ·
[Testing](#testing) · [What was verified](#what-was-verified) ·
[Known limits](#known-limits-and-risks) · [Lessons](#lessons-learned) ·
[Recipes](#recipes) · [Ideas](#ideas-not-started) · [Progress log](#progress-log)

## Summary

MuseX is a terminal player for YouTube Music, written in Rust (edition 2024) for Linux. One
binary, `musex`, is both a background player (the daemon) and its user interfaces. About 9,000
lines, no async runtime. All requested features are done; there is no half-finished work.

Quick start:

    cargo build --release
    cargo test                          # offline, under a second once built
    cargo test -- --include-ignored     # adds tests against the live services
    target/release/musex doctor         # checks yt-dlp, JavaScript runtime, ffmpeg, account

After changing code, `musex quit` before starting the new build: a running daemon keeps the
old code, and windows talk to whichever daemon is running.

## Goals and owner preferences

- YouTube Music first. The owner has Premium and uses a brand account.
- Light on resources. This is why it exists instead of a browser tab. Avoid polling, idle
  threads, and dependencies that are large at run time.
- Music continues when the window closes; `q` closes the window, `Q` stops everything.
- Mouse support of the quality of btop or tmux; everything clickable, nothing mouse-only.
- New visual options are welcome, but the purple look stays the default, and anything that
  changes the look by itself is off by default.
- Tests on real accounts are read-only: no likes, playlist edits or history entries.
- Before testing on a real Cast device, ask the owner which one may be used.
- Plain wording in the interface and documents. Errors say what to do next.

## Architecture

    musex (window) ─┐                          ┌─ yt-dlp (short-lived, finds stream URLs)
    musex mini ─────┼─ Unix socket ── daemon ──┼─ audio thread ── PulseAudio/PipeWire
    musex next, … ──┘  (JSON lines)            ├─ Cast connection ── TV
                                               ├─ phone receiver ── YouTube "lounge" servers
                                               └─ download workers

- **Daemon** (`musex daemon`, started automatically by any client). One thread owns all
  player state and handles `Ev` events from a channel. Blocking work runs on short-lived
  threads that send an event back. There is no shared mutable player state, so a new feature
  usually means: a `Cmd` or `Ev` variant, a handler in `Player`, and a field in `State`.
- **Clients** connect to the socket, send `Cmd` and receive `Msg`. They browse YouTube Music
  directly (the daemon only plays) and advance the playback position themselves between states.
- **Numbering against stale events.** Decoder sessions (`gen_id`), Cast connections
  (`cast_no`), phone receivers (`phones_no`), phone queues (`handoff`) and plays (`play_no`)
  are numbered. An event with an old number is ignored. Follow this pattern for new threads.
- **`panic = "abort"`** in release builds: any panic in any thread ends the process. Do not
  `unwrap` anything that comes from the network or from files.
- The daemon exits after 30 minutes paused with no client, no downloads and no phone receiver.
- `trim_heap()` returns memory after large JSON responses. Keep calling it after API work.

## Files

| File | Contents |
| --- | --- |
| `src/main.rs` | command line, help text, `status`, `doctor` |
| `src/model.rs` | types shared by all: `Item`, `State`, `Cmd`, `Msg`, `Device`; XDG paths; `private_dir`/`private_write` (atomic, 0600) |
| `src/client.rs` | connecting to, and starting, the daemon |
| `src/daemon.rs` | `Player`: queue, shuffle, loop, autoplay, likes, history, downloads queue, Cast and phone events, saving state, visualizer thread |
| `src/resolve.rs` | runs yt-dlp for one song (`Job`, cancellable) and yields a `Stream` |
| `src/decode.rs` | `get()` reads any byte range of a song from disk or network; MP4 segment index; AAC through symphonia; ffmpeg fallback |
| `src/audio.rs` | `Output` (volume, pause, samples for the visualizer), `Session` (one decoder run), FFT, `Meter` |
| `src/store.rs` | `Disk` (a song file filled in any order), cache with size limit, downloads and their `Index` |
| `src/cast.rs` | device discovery, Cast v2 protocol, web server that hands songs to the device |
| `src/receive.rs` | being a "TV" for phones: lounge connection, pairing codes, DIAL discovery |
| `src/ytm.rs` | YouTube Music API (InnerTube): search, browse, playlists, likes, radio, history, timed lyrics; `Source`, `Page` |
| `src/lyrics.rs` | lyrics sources, matching, per-song choices and timing |
| `src/auth.rs` | login in three ways, cookie filtering, account and brand channel choice |
| `src/discord.rs` | current song on the Discord profile |
| `src/theme.rs` | themes, theme file format, cover art color |
| `src/now.rs` | what the window and the mini player share: `Now` (connection, state, lyrics, colors), widgets, mouse zones (`Hit`), player keys, text fitting |
| `src/tui.rs` | the full window: `App`, views, popups, keys, mouse |
| `src/mini.rs` | the mini player and `musex tmux` |
| `docs/THEMES.md` | guide for theme creators; keep it in step with `theme.rs`, including the messages it quotes |
| `examples/lagoon.theme` | the guide's example, checked by a test. Its link is public, so do not move it |
| `tools/harness.sh` | drives the real player in isolation, see [Testing](#testing) |
| `tools/fake-discord.py` | stands in for Discord and prints what it is told to show |
| `tools/cast-status.py` | shows whether a Cast device is in use |

## How things work

### Finding and playing a song

1. `Player::load` looks for a usable `Stream`: in memory, then on disk (`store::find`), else
   it starts a yt-dlp `Job`. That takes about 5 seconds, so the next song is always resolved
   ahead (`prefetch`). Only one playback job runs at a time; a new one cancels the old.
2. yt-dlp gets `-f 141/140/774/251/bestaudio/best`: 141 is Premium's 256k AAC, 140 the 128k
   one. Cookies are passed as a temporary copy (`jar-*` in the runtime directory), because
   yt-dlp rewrites its cookie file. If it fails signed in, it is retried without cookies.
3. AAC in MP4 over HTTPS (`Stream.native`) is decoded in the process. Everything else goes
   through ffmpeg, which costs about 60 MB while running.
4. The first 64 KB contain the segment index (`sidx`), so a seek goes straight to the right
   byte. Then 512 KB parts are read ahead, about a minute or two of audio.
5. If a stream breaks off, a fresh URL is resolved and playback continues at the same place,
   up to three times.

Things YouTube does that shaped this:

- Downloads without a `Range` header are throttled to about 32 KB/s. Always use ranges.
- Without Premium, new URLs answer 403 until `available_at`. `fetch` keeps retrying until
  shortly after that; later 403s mean the URL expired.
- URLs contain an expiry time; `Stream.expires` leaves 15 minutes of margin.

### Cache and downloads

`Disk` records which byte ranges are present. Playback writes what it fetches, so a song that
was heard completely (in any order) becomes a finished cache file; unfinished `.part` files
are deleted when dropped and at daemon start. Songs that need ffmpeg are not cached by
playing, but can be downloaded.

A finished song is `<id>.m4a` (or `.webm`) with `<id>.json` (`Meta`), which is written last and
marks the song as present. Downloads add `<id>.lyrics` and `<id>.color`. Downloading a cached
song moves it. `downloads.json` (`Index`) lists what the user wants; files missing from it are
fetched at daemon start, two at a time. Removing an item deletes only songs that nothing else
in the index refers to. Only the daemon writes the index; windows re-read it when
`State.downloads` changes. If a downloaded album or playlist cannot be loaded online, its
local copy is shown (`Ytm::page`).

### API access

`Ytm::post` talks to `music.youtube.com/youtubei/v1` as the website does (`WEB_REMIX`), signing
requests with a `SAPISIDHASH` made from the cookies. Brand accounts need both `X-Goog-PageId`
and `context.user.onBehalfOfUser`. The parsers search responses for renderers by name instead
of following exact paths, which has survived layout changes well. Timed lyrics are only given
to the `ANDROID_MUSIC` client, used without login.

### History

A play counts after 30 seconds of actual sound, or half of a shorter song (`until_play`), so
skips do not affect recommendations. `report_play` asks the `player` endpoint for tracking URLs
and calls the playback one; `report_time` sends the listened time when the song ends. Tracking
URLs are only called on YouTube hosts, since cookies go along.

### Lyrics

Order: the user's saved choice, the copy saved with a download, YouTube's timed lyrics, LRCLIB,
NetEase, plain text from any of these, lyrics.ovh, then same title and length with any artist.
Timings are used only if the length differs by 3 seconds or less; otherwise just the words are.
Genius refuses automated access (403), so it is not used.

### Casting to a TV (`cast.rs`)

The device runs Google's Default Media Receiver (`CC1AD845`), and MuseX keeps the queue. For
each song it sends `LOAD` with a URL of its own small web server, which serves only the
device's address under a random path and reads through `decode::get`. This gives Premium
quality without the TV being signed in. The protocol is length-prefixed protobuf over TLS on
port 8009; the one message type is packed by hand. Device certificates are self-signed, so they
are not verified.

- Many TVs report `controlType: fixed` and ignore volume changes. Then the player's own stream
  volume is used. It starts anew with each song, so songs load paused, get their volume, then
  start. Do not simplify this: it would make a TV blast at full volume.
- Status messages sent before a command took effect would undo it, so for 1.5 seconds after a
  command, play/pause changes from the device are ignored.
- If the device goes away, playback pauses instead of suddenly continuing on the computer.

### Being played to by a phone (`receive.rs`)

MuseX registers as a YouTube "screen" and keeps a long HTTP request open to
`youtube.com/api/lounge/bc/bind`, through which commands arrive. There are two connections,
theme `cl` (YouTube) and `m` (YouTube Music); the one last used is `active`. Phones find it
through DIAL (SSDP on UDP 1900 plus a tiny web server) or with a TV code. Phones send only
song ids; titles come from `Ytm::songs`.

- **Since December 2026 a secret is required.** The screen id must be requested with
  `?enable_screen_id_secret_generation=true`, and `screenIdSecret` plus
  `enforce_screen_id_secret_validation=true` must accompany all bind and pairing requests.
  Without it, bind answers 403 "Invalid or missing screen id secret".
- Secrets reportedly stop working after about two weeks without an error (the phone then
  shows 0:00), so they are renewed after 7 days when no phone is connected. Phones linked by
  code then have to link again.
- YouTube Music now launches with `theme=cl` and `topic=music`; the topic is ignored here.
- Requests with a foreign web origin are refused, so web pages cannot start playback.
- Useful when this breaks: the issues of `patrickkfkan/yt-cast-receiver` on GitHub.

### Discord (`discord.rs`)

Speaks to the Discord app through its Unix socket `discord-ipc-N` (little-endian opcode and length,
then JSON): a handshake with the application id, then `SET_ACTIVITY`. No login or token is
involved. The socket is looked for where Discord, Vesktop, Flatpak and Snap put it, and used only
if it belongs to the user. `Player::show_on_discord` runs on every `sync` and passes a `Playing`
with a calculated start time; Discord moves the progress bar itself, so an update is sent only when
the song or that start changes (a seek). Paused means nothing is shown. The thread keeps to 5
updates in 20 seconds, sends only the latest song after quick skips, and looks for a closed
Discord every 15 seconds while a song plays. Texts must have 2 to 128 characters. Search
results often lack the album, so it is looked up (`Ev::Album`) before the song is shown.

The application id is public and decides the name shown. `APP_ID` is the built-in one; while it is
empty, users have to set their own (`~/.config/musex/discord_id`).

### Themes (`theme.rs`)

Themes are grouped by `Folder`: `Defaults` (known terminal schemes) and `Official` (made for
MuseX) are in `BUILT_IN`; `Community` is `themes/community/`, filled by `install`; `Custom` is
`themes/` itself. A name identifies one theme across all folders, since only the name is stored
in the state: `create` and `install` refuse names in use, and files that clash are not listed.
Installing takes a local file or an https link (GitHub page links are turned into raw ones),
at most 64 KB, and saves only what parses as a theme. `author` is shown in the picker with
control characters removed. In the picker, rows are computed by `theme_rows` from the list and
the open folders; `sel` counts those rows. The picker keeps a fixed height, because a centered
popup that grows would move the folders away from the mouse.

Built-in and user themes share one text format, `key = color`. Keys: `accent`, `text`, `soft`,
`dim`, `selected`, `background`, `warning`, `heart`, and `bars` with three colors. Missing keys
are derived. The current theme is a global read by all widgets; use `accent()`, `dim()`,
`soft()` or `theme::current()`, never fixed colors. `Now::colors` applies theme plus cover.
The daemon stores the choice so all windows match. A client using a theme file checks it for
changes every 0.7 seconds.

Cover color: the 320x180 thumbnail from `i.ytimg.com`, its middle square, the strongest hue
weighted by vividness, then lightness adjusted until the contrast with the background is at
least 4.5.

### Interface

Widgets register clickable areas (`Now::zone` with a `Hit`) while drawing; later zones win.
Popups are the `Popup` enum: adding one means drawing it in `draw_popup`, keys in `popup_key`,
and adding it to the `Hit::PopupRow` pattern in `mouse`. Text fields are listed in
`text_input`, and Enter in them is handled by `submit`. Keys are in `App::key`, `item_key`
(acts on the selected item) and `now::player_key` (shared with the mini player); the list shown
by `?` is `HELP` at the top of `tui.rs`. Uppercase and lowercase letters are mostly used up, so
check all three places before choosing a key.

## Data on disk

| Path (XDG variables are respected) | Contents |
| --- | --- |
| `~/.config/musex/cookies.txt` | login, 0600. Equivalent to a password. Comment lines hold the account number and brand channel |
| `~/.config/musex/themes/*.theme` | the user's own themes (Custom) |
| `~/.config/musex/themes/community/*.theme` | installed themes |
| `~/.config/musex/discord_id` | the user's own Discord application id, if any |
| `~/.config/musex/cache_mb` | cache limit; 1024 if missing |
| `~/.local/state/musex/state.json` | queue, position, volume and all settings (`Saved` in `daemon.rs`) |
| `~/.local/state/musex/lyrics/<id>.json` | chosen lyrics and timing shift |
| `~/.local/state/musex/receiver.json` | identity towards phones |
| `~/.local/share/musex/downloads.json`, `songs/` | downloads |
| `~/.local/share/musex/yt-dlp` | optional; used before the one in `PATH` |
| `~/.cache/musex/songs/` | song cache |
| `$XDG_RUNTIME_DIR/musex/` | socket, lock, temporary cookie copies |

Environment: `MUSEX_YTDLP` (path of yt-dlp), `MUSEX_TEST_URL` and `MUSEX_FIXTURES` (tests).

## Client-daemon protocol

One JSON value per line. Try it with
`(echo '"Next"'; sleep 1) | socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/musex/sock`.
Clients send `Cmd` and receive `Msg`, both in `model.rs`. A client always gets a `State` first,
then one whenever something other than the running position changes. `WatchQueue` and
`Viz(true)` subscribe to more. Closing the write side makes the daemon finish all commands,
answer with a final state and hang up; `client::send_once` relies on that. All fields of
`State` and `Saved` have defaults, so adding fields is safe.

## Testing

**Unit tests** cover parsers, formats, matching and color math without a network. Tests marked
`#[ignore]` use live services without an account. Two of those pass without checking anything
unless given data:

- `live_matches_ffmpeg` compares the decoder with ffmpeg; set `MUSEX_TEST_URL` to a stream URL
  from `yt-dlp -f 140 -g`.
- `recorded_pages` parses recorded signed-in pages; set `MUSEX_FIXTURES` to `tests/data` of a
  checkout of `sigmavirus24/ytmusicapi`.

**`tools/harness.sh`** runs the real program in a private tmux server with its own settings,
and a silent audio output. It can press keys, click, drag, wait for text and make color
screenshots. Its header shows an example. Needs bash, tmux and `pactl`, and `aha` and chromium
for screenshots. Useful variations:

- Offline: `export MUSEX_YTDLP=/bin/false HTTPS_PROXY=http://127.0.0.1:9` and restart the daemon.
- A prepared queue: write `state.json` before `start`; the format is `Saved` in `daemon.rs`.
- Signed in: copy `cookies.txt` into the harness's config directory, only with the owner's
  consent. It is deleted at exit.
- Always wait for what you expect on screen before pressing the next key. Most failures of
  test scripts here were keys sent before a list had loaded.

**`tools/cast-status.py NAME`** reads the state of a Cast device. Before playing on a real one:
have permission for that device, check that it is idle, and set a low volume first. For loud
or fixed-volume devices, make a quiet copy of a song with
`ffmpeg -i song.m4a -af volume=-35dB -c:a aac -movflags +dash+global_sidx -frag_duration 5000000 -f mp4 quiet.m4a`
and put it into the harness's download directory in place of the original.

**A phone** can be simulated with the Python library `pyytlounge` (pair with the code from
`musex receive`, then `play`, `pause`, `seek_to`, `set_volume`). This was prepared but never
completed; the real test was done with a phone.

`cargo clippy` reports only "large size difference" and "large Err-variant" lints, which are
accepted: these values are few and short-lived.

## What was verified

| Area | How |
| --- | --- |
| Playback, seeking, next/previous, loop, shuffle, autoplay, queue | in the running program |
| Decoder output equals ffmpeg's | correlation 1.0000 at three positions |
| Search, browsing, albums, lyrics sources, timing | live tests and running program |
| Mouse in window and mini player | simulated mouse events |
| Login, brand account, daily use | by the owner |
| Liked songs, playlist sidebar, like status, 256k audio | signed in, read-only |
| Downloads, cache, offline start | running program with the network disabled |
| Casting: play, pause, seek, volume, next song, handing back | real Google TV with fixed volume |
| Phone to MuseX | by the owner with a real phone |
| Discord: song, album, seek, pause, Discord restarting | running program with `tools/fake-discord.py`; **not yet with the real Discord**, and `APP_ID` is still empty |
| Themes, folders, installing from a file, live editing, cover colors | running program with screenshots |

Measured before downloads, casting and themes were added: daemon about 11 MB and 0.8% CPU
while playing, window about 6 MB and 4% with the visualizer, nothing measurable when paused.

**Not verified by the developer:** that reported plays appear in the account's history (the
requests were accepted signed out); changes to likes, library and playlists; Cast devices with
adjustable volume and speaker groups; terminals without 24-bit color; Rust versions older
than the one used (1.100), although 1.89 should do; anything but Arch Linux.

## Known limits and risks

- Everything rests on undocumented interfaces. If songs stop playing, update yt-dlp first. If
  browsing breaks, look at `ytm.rs`. If phones cannot connect, look at `receive.rs`.
- No visualizer while casting, because the sound is not decoded here.
- Casting supports Google Cast only, not Roku, AirPlay or DLNA. The computer must stay on.
- Phones find MuseX only while the daemon runs. While receiving is on, anyone on the local
  network can play to it.
- Volume from a phone and shuffle: a queue sent by a phone turns MuseX's shuffle off, as the
  phone has its own order.
- An unavailable song in a downloaded playlist is tried again at every daemon start.
- Songs opened on YouTube (not Music) use a video frame as cover, so cover colors follow that.
- tmux needs `set -as terminal-features ",*:RGB"` for exact colors in the mini player.

## Lessons learned

- yt-dlp is used only for URLs. Playing through mpv or ffmpeg was measurably heavier.
- `tmux kill-server` followed at once by `new-session` fails; wait half a second.
- zsh does not split variables into words and rejects unmatched globs; run scripts with bash.
- Lyrics have to be looked up with the real length, which is known only once a song is
  resolved; `Now::want` looks them up again if it differs from the listed one.
- When a third-party endpoint refuses a request, read the response body. The 403 of the lounge
  API stated its reason; guessing from the status code alone suggested the wrong one.
- Ratatui: a style on a `Line` does not override colors set on its spans.
- `aha` draws default-colored text on a custom background as gray blocks. That is not a MuseX bug;
  check with `tmux capture-pane -e`.

## Recipes

**Add a command:** variant in `Cmd` (`model.rs`), handler in `Player::command` (`daemon.rs`),
a key in `tui.rs` with an entry in `HELP`, and a subcommand with help text in `main.rs`.

**Add a remembered setting:** field in `Saved`, `Player` and `State`, filled in `run`, `save`
and `state`.

**Add a theme:** one line in `BUILT_IN` (`theme.rs`) with its folder. A test checks syntax, unique
names and the contrast of every color.

**Add a lyrics source:** a function returning `Vec<Found>`, used in `automatic` and `search`.

**Before a commit:** `cargo test -- --include-ignored`, `cargo clippy`, try the change with the
harness, update `README.md` and this file.

## Ideas, not started

Packaging for the AUR · MPRIS, so desktop media keys and widgets work · choosing the audio
output device · gapless playback · keeping downloaded playlists in sync automatically · album
art in terminals that can show images · continuous integration for the offline tests.

## Progress log

All of this was built on 2026-12-30 or shortly before, before the repository's first commit.

1. Player, daemon, search, library, playlists, likes, visualizer, mini player for tmux.
2. Lyrics in sync with the song. ffmpeg replaced by an own AAC pipeline, saving about 60 MB.
3. Brand accounts (`musex account`).
4. History reporting, mouse support, more lyrics sources with a picker and timing correction.
5. Downloads, song cache, casting to a TV, receiving from a phone. Fixed on the way: yt-dlp and
   its cookie copy could outlive the daemon.
6. Phone connection adapted to YouTube's new screen secret; name shown as "MuseX - hostname".
7. Themes, colors from cover art, user themes; readable highlighted row.
8. First public release: license, this file, `tools/`.
9. Theme folders, installing community themes, 15 new official themes (retro, phosphor, arcade,
   five cyberpunk ones and others); text colors derived from the background when missing.
10. Guide for theme creators and an example theme.
11. Discord activity (`musex discord`).

## Origins and license

MuseX is licensed under CC BY-NC 4.0, chosen by the owner: free to use and adapt with credit,
not commercially. Creative Commons advises against its licenses for software (they say nothing
about source code or patents); the owner may want to revisit that, for example with PolyForm
Noncommercial. Contributions and copied code must be compatible with it, so do not copy from
GPL projects.

The protocols of `cast.rs` and `receive.rs` were learned from `patrickkfkan/yt-cast-receiver`,
`FabioGNR/pyytlounge` (GPL-3.0) and `ur1katz/casttube`; the code was written for MuseX. The
YouTube Music requests follow what `sigmavirus24/ytmusicapi` documents.
