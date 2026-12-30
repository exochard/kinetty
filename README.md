# kinetty

kinetty is a video player that lives in your terminal. The picture is real pixels, drawn between your other splits, and the controls are text.

<img src="docs/images/demo.webp" width="960" alt="A terminal with the film Sintel playing in the upper split and Neovim open on notes.md in the lower one. Typing /dark past jumps the film to the line This blade has a dark past. The time of that line is copied, then pasted into the notes, while the film keeps playing.">

Above, `/dark past` finds the line and `y` copies its time, ready to paste into the notes. The film keeps playing.

mpv can draw in the terminal too, with `--vo=kitty`. kinetty uses mpv's library for the decoding and adds the player around the picture: Vim keys, a timeline with previews, and dialogue you can search.

```sh
kinetty movie.mkv
kinetty ~/Videos/
kinetty https://example.org/a.m3u8
```

With `yt-dlp` installed, the address of a video page works as well. `kinetty -` plays standard input.

## Install

You need a terminal that speaks the [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/). kinetty is developed on Linux and tested in kitty 0.51. Other terminals and macOS are untested. tmux, Zellij and GNU Screen keep the pictures to themselves, so play outside them.

To build it, install Rust 1.88 or later and libmpv from mpv 0.38 or later. On Arch, libmpv is in the `mpv` package. Ubuntu 26.04 and Debian 13 have it in `libmpv-dev`. Debian's Rust is too old, so get that from [rustup](https://rustup.rs).

```sh
cargo install --locked --git https://github.com/exochard/kinetty
kinetty --check
```

From a clone, `make install` builds kinetty and puts it in `~/.local/bin`, with Tab completion for bash, zsh and fish. Run it again after `git pull` to update; set `PREFIX` to install somewhere else.

`--check` tests your terminal and libmpv without playing anything. Install FFmpeg too if you want to search subtitles embedded in a video.

In a clone of this repository, `bash examples/demo.sh` makes a 30-second clip with subtitles and plays it.

## Drive it like Vim

| Key | Action |
| --- | --- |
| `Space` | play or pause |
| `h` `l` | seek 5 seconds, or 60 with `H` `L` |
| `3l` `35%` | seek three steps, go to 35% |
| `gg` `G` | beginning, end |
| `Alt-h` `Alt-l` | back and forward through your jumps |
| `j` `k` | volume |
| `,` `.` | step one frame |
| `p` | preview another moment, then Enter to go there |
| `/` `n` `N` | search the dialogue |
| `D` | list the dialogue |
| `r` | hear the line again |
| `S` | second subtitles, at the top |
| `V` | hide or show subtitles |
| `y` | copy the playback time |
| `Ma` `'a` | set mark `a` (capital M), return to it |
| `v` | loop a section |
| `c` | cut a clip |
| `w` | save the picture |
| `e` | playlist |
| `Ctrl-Z` | back to the shell; `fg` returns |
| `?` | everything else |

`:` opens a command line that previews the result as you type. `:12:34` jumps to that time, `:+30` skips ahead and `:1.25x` sets the speed.

```
:12:34     :+30      :50%      :1.25x
:au jpn    :sub off  :vol 80   :theme
:sub2 jpn  :w        :clip
```

Tab completes commands, and then the languages, chapters or files they take.

`w` or `:w` saves the frame as a PNG at the film's own size, with the subtitles that are on it.

## Look before you seek

<img src="docs/images/wave.webp" width="960" alt="A pointer moves along the timeline of Sintel. Under it the thin line swells a little and glides along. Above it stand the time, the chapter and the picture of that moment.">

Move the pointer over the timeline and the frame at that moment stands above it, with its time and chapter. The line swells a little where you point. Click to seek. Scrolling over the picture changes the volume.

## Read the dialogue

<img src="docs/images/dialogue.webp" width="960" alt="The dialogue list open beside the film: each line with its time, and the line being spoken lit. The lines are grouped by chapter. Under the film, the timeline with a tick wherever somebody speaks.">

`D` lists every line with its time. Move with `j` and `k`, narrow the list with `/`, and press Enter to play from there.

The same list fixes subtitles that are out of step. Pause just as someone starts to speak after a silence, move to the line they are saying and press `=`. kinetty shows the delay it worked out. Press `=` again to apply it to the whole track, or `u` to undo.

This needs text subtitles: a local SRT, VTT or ASS file, or a track inside a local video. Subtitles stored as images can't be searched.

## Keep a moment

<img src="docs/images/clip.webp" width="960" alt="The clip view with a scene from Sprite Fright: the first picture of the clip on the left and the last one on the right, each with its time and the line being spoken. Below them a strip of small pictures, bright inside the clip and dark outside, with the length of 3.750 seconds, and the keys.">

`c` cuts a clip. It starts with the line being spoken, or with your loop, and shows the first and last frame side by side. Move an end by a frame with `h` and `l`, change to the other with `Tab`, and play the result with `Space`. Enter saves an MP4 with the subtitles in the picture; `s` leaves them out. The film goes on while the clip is written, and `:cancel` stops it.

## Pick up where you stopped

Local files keep their position and marks, even if you close the terminal while they play. `kinetty -r` lists the films you played before and how far you got; `kinetty -r 2` or `kinetty -r steel` plays one on. `kinetty --resume` reopens your last playlist. `--no-history` plays without reading or saving any of it.

## Over SSH

On your own machine, frames travel through shared memory. Over SSH they go through the connection as PNG. kinetty measures how long each one takes and shrinks the next until every frame arrives; your terminal stretches it back to full size. Pause, and the picture turns sharp.

In a 1280×720 terminal, a 24 fps film plays at 23 frames a second over a 3 MB/s link, sent at 320×180. It keeps its full rate at 538×303 over 12 MB/s and at 1076×605 over 40 MB/s.

Press `i` to see the size it is sent at, the speed of the link and live frame counts.

## Themes and settings

There are sixteen built-in palettes, and `:theme` previews them over the film. Keys, aliases and mpv options go in `~/.config/kinetty/config.toml`. `kinetty --sample-config` prints a file to start from, and `:so` reloads it during playback. The theme you pick and the choices in the settings panel are saved there too.

kinetty doesn't read `mpv.conf` or load mpv scripts. If you rely on those, or want a window or HDR output, use mpv.

## Use it from a script

Mark a frame with `Ma`, quit, and save it as a PNG with `jq` and FFmpeg:

```sh
at=$(kinetty --list-marks movie.mkv | jq -er '.marks.a') &&
    ffmpeg -ss "$at" -i movie.mkv -frames:v 1 still.png
```

Another program can start kinetty from a manifest file, follow it over a Unix socket and read the result when playback ends. [`examples/review.py`](examples/review.py) does it in about 30 lines, and the [manual](docs/manual.md) covers the rest, with every key, command and setting.

## Work on it

```sh
make check
```

This runs the formatter, Clippy and the tests. The terminal tests play generated clips in a simulated terminal, so they need FFmpeg. Those for Tab completion run in bash, zsh and fish, and skip a shell you don't have. GitHub runs the same checks on Ubuntu 26.04, and compiles with Rust 1.88. `make bench` counts the frames that reach the terminal, with the time between them and the processor time and memory they cost. `make dist` packs a release build for another Linux machine; the manual has the [install steps](docs/manual.md#install-from-an-archive).

Read [ARCHITECTURE.md](ARCHITECTURE.md) for the map and [CONVENTIONS.md](CONVENTIONS.md) before a change.

## License

[MIT](LICENSE). The films in the captures are [Sintel](https://durian.blender.org/), © Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/), and [Sprite Fright](https://studio.blender.org/projects/sprite-fright/pages/about/), (CC) Blender Foundation | studio.blender.org, under the Creative Commons Attribution licence named on that page.
