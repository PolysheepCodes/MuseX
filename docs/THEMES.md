# Making and sharing MuseX themes

A MuseX theme is a small text file with a list of colors. You need a text editor and nothing
else, and a single line is already a complete theme.

- [Your first theme](#your-first-theme)
- [The colors](#the-colors)
- [Ways to write a color](#ways-to-write-a-color)
- [A full example](#a-full-example)
- [Tips for a good theme](#tips-for-a-good-theme)
- [Sharing your theme](#sharing-your-theme)
- [Installing a theme](#installing-a-theme)
- [When something is wrong](#when-something-is-wrong)

## Your first theme

1. In MuseX, press `T`, move to a theme you like and press `n`. Type a name and press Enter.
   Your theme starts as a copy of that one, and MuseX switches to it.
2. Open the new file in a text editor. It is in `~/.config/musex/themes/`, named after your
   theme, for example `my-theme.theme`.
3. Change a color and save. The open player shows the change within a second.

The same from the command line, starting from the theme `retro`:

    musex theme new my-theme retro
    musex theme my-theme

You can also write a file from scratch and put it into that folder. This is a complete theme:

    accent = #ff8800

Your themes are in the picker's **Custom** folder. Names are made lowercase, with `-` in place of
spaces and symbols. Each name can exist only once, so you cannot reuse the name of a built-in or
installed theme. To delete your own theme, delete its file.

## The colors

Every line is `name = color`. The order does not matter, and every line is optional.

| Name | What it colors | If you leave it out |
| --- | --- | --- |
| `accent` | highlighted row, border of the active pane, progress and volume bars, current lyric line, song that is playing, headings, switched-on buttons | the terminal's magenta |
| `text` | song titles and all normal text | suits `background` |
| `soft` | artists, playlists in the sidebar, upcoming lyrics | suits `background` |
| `dim` | other borders, times, albums, hints, switched-off buttons, lyrics already sung | suits `background` |
| `selected` | text on the highlighted row, which has `accent` behind it | black or white, whichever suits `accent` |
| `background` | behind everything | the terminal's own background |
| `warning` | messages, and the ✖ of disliked songs | yellow, or amber suiting `background` |
| `heart` | the ♥ of liked songs | red |
| `bars` | the visualizer: three colors for bottom, middle and top, blended in between | made from `accent` |

"Suits `background`" means: if you set `background` to a `#rrggbb` color, MuseX picks a light or
dark color that is readable on it. Otherwise it uses the terminal's own text colors. The automatic
`selected` and `bars` need a `#rrggbb` accent too; with a named accent they are black and the
accent itself.

One more line is not a color:

| Name | Meaning |
| --- | --- |
| `author` | your name or nickname, up to 40 characters, shown next to the theme in the picker |

## Ways to write a color

| Form | Example | Notes |
| --- | --- | --- |
| Hex | `#ff8800` | the same in every terminal; recommended for themes you share |
| Short hex | `#f80` | the same as `#ff8800` |
| Name | `cyan`, `lightred` | looks different in each terminal, following its settings |
| Number | `208` | one of the 256 terminal colors, 0 to 255 |
| Nothing | `none` | the terminal's default; mostly useful for `background` |

The names are `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `gray`, `darkgray`,
`lightred`, `lightgreen`, `lightyellow`, `lightblue`, `lightmagenta`, `lightcyan` and `white`.

Lines that start with `#` are comments. A comment needs a line of its own; it cannot follow a color.

## A full example

This is [`examples/lagoon.theme`](../examples/lagoon.theme), with every color set:

```ini
# Lagoon: warm coral on deep water. The example from docs/THEMES.md.
author = PolysheepCodes

# highlights, selection, progress bar
accent = #ff8f70

# normal text
text = #e6f4f1

# artists and other secondary text
soft = #9cc5c9

# borders, hints, times
dim = #4f7f8c

# text on the highlighted row
selected = #101010

# none would keep the terminal's own
background = #0b1f2a

# messages
warning = #ffd47a

# liked songs
heart = #ff5d73

# visualizer: bottom, middle, top
bars = #1b7f8c #3fd0c9 #ff8f70
```

Try it:

    musex theme install https://github.com/PolysheepCodes/MuseX/blob/main/examples/lagoon.theme
    musex theme lagoon

## Tips for a good theme

- **Start with `background` and `accent`.** Together they make most of the look. Add other lines
  only where you want something different from what MuseX picks.
- **Keep three steps of text.** `text` should stand out most, then `soft`, then `dim`. If they are
  too similar, lists become hard to scan.
- **Check the contrast** with any online contrast checker. MuseX's built-in themes keep at least
  these ratios:

  | Color | Against | At least |
  | --- | --- | --- |
  | `text` | `background` | 7 |
  | `accent`, `soft`, `warning` | `background` | 4.5 |
  | `selected` | `accent` | 4.5 |
  | `heart` | `background` | 3 |
  | `dim` | `background` | 2.5 |

- **Set `text` and `background` together, or neither.** Light text without a background cannot
  be read in a light terminal.
- **Look at it in use**: play a song with lyrics and the visualizer, open the help with `?`, and
  try the mini player with `musex mini`.
- **Turn off colors from the cover art** while you work (the first row of the picker). They
  replace `accent`, `selected` and `bars` while a song plays.
- The picker's stripes show, from left to right, `accent`, the three `bars`, `soft` and `dim`.

## Sharing your theme

1. Add a line with your name: `author = YOUR NAME`.
2. Give the file the name the theme should have, ending in `.theme`. People who install
   `neon-dream.theme` get a theme called `neon-dream`. Choose a name that is not built in, as
   those cannot be replaced; `musex theme` lists them.
3. Put the file online in one of the ways below.
4. Test your link as others will use it. If you have the theme in your Custom folder, install the
   link under another name, since the original name is taken:

       musex theme install LINK test-copy
       musex theme remove test-copy

5. Share the link together with the command, so that people can copy it:

       musex theme install LINK

### On GitHub

This is the best choice for several themes, or if you plan to improve them.

1. Create a **public** repository, for example `musex-themes`.
2. Choose *Add file*, then *Upload files*, and add your `.theme` files.
3. Click a theme file and copy the address from your browser. It looks like this, and works as
   it is:

       https://github.com/YOU/musex-themes/blob/main/neon-dream.theme

Useful extras: a README with a screenshot and the install command of each theme, the topic
`musex-theme` on the repository so that others can find it, and a license that says how others
may use your theme.

### As a GitHub gist

This is quick for a single theme. Create a gist at <https://gist.github.com> with a file name
ending in `.theme`, then press **Raw** and share *that* address. The address of the gist page
itself does not work.

### Anywhere else

Any link works if it starts with `https://`, needs no login, and opens the plain text of the file
rather than a page around it. On GitLab or Codeberg, use the *Raw* button. If the address does not
end in the file's name, add a name to the command: `musex theme install LINK neon-dream`.

You can also send the file itself, for example in a chat. `musex theme install` takes a file path
as well.

### Updates

Change the file behind your link. MuseX does not update installed themes by itself: people get the
new version by running the same install command again. Avoid renaming or moving the file, which
breaks links you have shared.

## Installing a theme

Press `T`, then `i`, paste the link or the path of a file, and press Enter. MuseX switches to the
theme. Or use the command line:

    musex theme install LINK          # add it, or update it
    musex theme install LINK NAME     # add it under a name you choose
    musex theme neon-dream            # use it
    musex theme remove neon-dream     # remove it

Installed themes are in the picker's **Community** folder and in
`~/.config/musex/themes/community/`. To change one, highlight it in the picker and press `n`: that
makes your own copy, which updates will not overwrite. The copy does not keep the author line, so
please credit the author if you share it.

A theme can only contain colors and an author name. MuseX refuses anything else, so installing a
theme cannot run a program on your computer.

## When something is wrong

| Message | What to do |
| --- | --- |
| `line 4: '#ff88' is not a color` | Use three or six digits after `#`, and nothing after the color |
| `line 2: unknown setting 'acent'` | Check the spelling; the message lists the valid names |
| `line 7: bars needs three colors` | Write exactly three colors with spaces between them |
| `that is not a MuseX theme` | The link probably opens a web page. Use the *Raw* link of the file |
| `could not download the theme` | Open the link in a private browser window to see if it is public |
| `there is already a theme '…'` | Install it under another name: `musex theme install LINK NAME` |
| `only https links are supported` | Use a link that starts with `https://` |

If you make a mistake while editing, the player keeps the last working colors and shows which line
to fix.

**The colors look rough or wrong.** Your terminal may not support 24-bit color. In tmux, add
`set -as terminal-features ",*:RGB"` to `~/.tmux.conf` and restart tmux.
