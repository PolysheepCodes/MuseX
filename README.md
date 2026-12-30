# MuseX

A lightweight YouTube Music player for the terminal. Music plays in a small background
process, so you can close the window and it keeps going.

It has your library and playlists, synced lyrics, a visualizer, downloads, themes, mouse
support, a mini player for a tmux corner, and casting in both directions.

MuseX is an unofficial project, not affiliated with or endorsed by Google or YouTube. It uses
the same undocumented interface as the YouTube Music website, which can change at any time.
Whether using it fits YouTube's terms of service is for you to judge.

## Install

    sudo pacman -S yt-dlp yt-dlp-ejs     # finds the audio streams; also needs node or deno
    cargo install --git https://github.com/PolysheepCodes/MuseX    # puts `musex` in ~/.cargo/bin
    musex doctor                         # checks the setup

MuseX is developed on Arch Linux. Building needs Rust 1.89 or newer, a C compiler, cmake and the
PulseAudio client library; sound works through PulseAudio or PipeWire.

ffmpeg is optional: it is only used for the rare song without an AAC stream.

## Sign in

    musex login

This opens a separate browser window on Google's own sign-in page. Sign in with your email
and password, wait for YouTube Music to load, then close the window. MuseX keeps only the
YouTube session cookies, in `~/.config/musex/cookies.txt` (readable only by you). Treat that
file like a password. The temporary browser profile is deleted.

Alternatives: `musex login --from firefox` reuses a browser you are already signed in with,
and `musex login --paste` takes request headers copied from the browser's developer tools.

If your library lives on a brand account, pick it when `musex login` asks, or later with
`musex account` (lists your channels) and `musex account NAME` (switches).

Search and playback also work without signing in.

## Use

    musex                    full player; press ? for all keys
    musex tmux [corner]      pin the mini player to a corner of the current tmux window
    musex mini               mini player for any small terminal

    musex toggle | next | prev | like | dislike | shuffle | loop | autoplay
    musex cast NAME | receive on | cache
    musex volume +5 | seek -10 | status | quit

The one-line commands suit window manager hotkeys and status bars, for example in tmux:

    bind m run-shell "musex tmux"
    set -g status-right "#(musex status)"

`q` closes the window and leaves the music on, `Q` stops everything. After 30 minutes paused
with no window open the background process exits; the next command resumes where you were.

## Mouse

Click to select, double click to play or open, right click for a menu of actions. The player
buttons, progress bar and volume bar can be clicked or dragged, the wheel scrolls lists and
changes the volume over the player bar, and clicking a lyric line jumps there. Hold shift to
select text, or press `M` to turn the mouse off.

## Lyrics

Lyrics follow the song using the same line timings as the YouTube Music phone app. If a song
has none, MuseX searches [LRCLIB](https://lrclib.net) and NetEase Cloud Music by title,
artist and length, then accepts plain text from those or lyrics.ovh. These sites receive the
song's title and artist.

`y` lists other versions to choose from, and `<` / `>` shift the timing. Both are remembered
per song in `~/.local/state/musex/lyrics`.

Japanese, Chinese and Korean text needs a font: `sudo pacman -S noto-fonts-cjk`.

## History

When signed in, songs you listen to for 30 seconds (or half of a shorter song) are added to
your YouTube Music history. Skipped songs are not. Turn it off with `musex history off`.

## Downloads and cache

`d` downloads the selected song, album or playlist, with lyrics, for offline listening.
Downloads have their own entry in the sidebar; `x` there removes one. Pressing `d` on a
downloaded playlist again fetches songs added since. Files are in `~/.local/share/musex/songs`.

Streamed songs are also kept in a cache, so playing them again starts at once. It holds 1 GB
and drops what was not played for longest: `musex cache` shows it, `musex cache 500` sets the
limit in MB, `musex cache 0` turns it off.

## Other devices

`C` (or `musex cast NAME`) continues the music on a Chromecast or Google TV on your network.
MuseX stays in charge of the queue and has to keep running, because the TV fetches the songs
from it. If a firewall is active, it must let the TV connect to this computer. The visualizer
only works for sound played here.

`musex receive on` lets the YouTube Music phone app play to MuseX. Choose "MuseX - <computer
name>" from the app's cast button when on the same network, or link with the TV code that is shown. While on, anyone
on your network can do the same. The setting is remembered, but phones only find MuseX while
its background process runs, so add `musex receive on` to your autostart if you want it always.

## Discord

`musex discord on` shows what you play on your Discord profile: song, artist, album, cover and how
far you are, with a link to the song. It disappears when you pause. It is off until you turn it
on, needs the Discord app (or Vesktop, Legcord and similar) running on the same computer, and
*Share my activity* must be enabled in Discord's activity privacy settings. Everyone who can see
your profile sees the song. `musex discord` shows whether it works, `musex discord off` stops it.

If it asks for an application id, it tells you how to get one; `musex discord id NUMBER` stores it.

## Themes

`T` opens the theme picker, with a live preview as you move through it. Themes are in folders;
Enter, a click or the left and right arrows open and close them:

- **Defaults**: well-known terminal color schemes (catppuccin, dracula, gruvbox, nord, tokyo-night)
- **MuseX Official**: made for MuseX, such as purple, retro, arcade, vaporwave and five cyberpunk ones
- **Community**: made by others and installed by you
- **Custom**: your own

The first row turns on colors from the cover art, which change with every song and go on top of
any theme. The same from the command line: `musex theme`, `musex theme nord`,
`musex theme cover on`.

To make your own, press `n` in the picker on the theme to start from. This creates a text file in
`~/.config/musex/themes/`, and an open player shows changes each time you save it. One line is
enough, the rest is chosen to match:

    accent = #ff8800

To install a theme someone shared, press `i` and paste its link, or run
`musex theme install LINK`. Themes contain only colors, so installing one cannot run anything.

**[The theme guide](docs/THEMES.md)** has all colors, a full example, and how to share your themes
so that others can install them.

## How it works

| File | Role |
| --- | --- |
| `daemon.rs` | background process: queue, playback state, client connections |
| `decode.rs`, `audio.rs` | streaming and AAC decoding, output, spectrum |
| `resolve.rs` | runs yt-dlp to get a song's stream URL, one song ahead |
| `store.rs` | downloads and song cache |
| `cast.rs`, `receive.rs` | playing on a TV; being played to by a phone |
| `ytm.rs`, `lyrics.rs` | YouTube Music API and lyrics |
| `tui.rs`, `mini.rs`, `now.rs` | full window, mini player, shared widgets |
| `discord.rs` | current song on the Discord profile |
| `theme.rs` | color themes and cover art colors |
| `auth.rs`, `client.rs`, `main.rs` | login, daemon connection, command line |

YouTube Music has no public API, so MuseX talks to the one its website uses. If songs stop
playing after a YouTube change, updating yt-dlp is usually the fix.

`cargo test` runs offline tests; `cargo test -- --include-ignored` adds live API tests.

[HANDOFF.md](HANDOFF.md) describes the internals, the testing tools and the state of the project
in detail.

## License

Copyright 2026 PolysheepCodes. Licensed under
[Creative Commons Attribution-NonCommercial 4.0](LICENSE) (CC BY-NC 4.0): you may use, change
and share MuseX and build it into other works as long as you credit PolysheepCodes, link to
this repository and the license, and say what you changed. Commercial use is not allowed.
