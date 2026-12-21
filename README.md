# kinetty

A video player that lives in your terminal. The picture is real pixels, the controls are text, and it never opens a window.

<img src="docs/images/demo.webp" width="960" alt="A terminal running kinetty on the film Sintel. A search for the words dark past jumps to that line of dialogue, hovering over the timeline previews a frame at 5:36, a click seeks there, and the theme menu recolours the controls while the film keeps playing.">

libmpv does the decoding, so whatever mpv can open plays here: local files, folders, streams, or a pipe. Frames reach the screen through the [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/). On your own machine they travel through shared memory; over SSH they go down the same connection as your shell.

```sh
kinetty movie.mkv
kinetty ~/Videos/
kinetty --resume
kinetty 'https://example.org/stream.m3u8'
yt-dlp -o - URL | kinetty -
```

Local files remember your position and marks. `kinetty --resume` reopens your last local queue. For a private run, use `kinetty --no-history movie.mkv`.

## Install

kinetty is developed on Linux and tested in kitty 0.51. Building it takes Rust 1.88 or later and libmpv from mpv 0.38 or later, which Arch ships in `mpv` and Debian in `libmpv-dev`.

```sh
cargo install --locked --git https://github.com/exochard/kinetty
kinetty --check
```

`--check` tests your terminal and libmpv before you play anything. Other terminals that speak the protocol and report their size in pixels may work. If yours can't show the picture, kinetty says so and exits.

### Install a local Linux build

`make dist` creates a native archive and a SHA-256 file in `target/dist` using Python 3 and the release build. A compatible Linux machine needs the same libmpv runtime and system libraries. Rust is only needed on the build machine. To install from a directory containing one trusted archive and its checksum, run

```sh
sha256sum -c kinetty-*.tar.gz.sha256
tar -xzf kinetty-*.tar.gz
install -Dm755 kinetty-*/bin/kinetty "$HOME/.local/bin/kinetty"
kinetty --check
```

For a guided clip with embedded subtitles, run `bash examples/demo.sh` from the source or extracted directory with FFmpeg and kinetty on your PATH. Press Space, then `D` to explore the lines.

## Drive it like Vim

| Key | Action |
| --- | --- |
| `Space` | play or pause |
| `h` `l` | seek 5 seconds, or 60 with `H` `L` |
| `3l` `35%` `gg` `G` | counts, percentages, beginning and end |
| `Alt-h` `Alt-l` | jump back or forward through previous positions |
| `j` `k` | volume |
| `p` | preview a seek, zoom with `j` and `k`, press Enter to jump |
| `D` | browse dialogue without leaving the picture |
| `y` `Y` | copy a timestamp or loop endpoints through OSC 52 |
| `/` `n` `N` | search the dialogue and step through matches |
| `Ma` `'a` | set a mark, then jump back to it |
| `v` | loop a section |
| `,` `.` | step one frame |
| `e` | playlist |
| `i` | playback inspector |
| `?` | everything else |

`:` opens a command line that previews what Enter will do. Type a time to go there, a signed time to move, or a number with an `x` to change speed.

```
:12:34     :+30      :50%      :1.25x
:au jpn    :sub off  :vol 80   :theme
```

The mouse works too. Hover over the timeline to preview a frame, click to seek, scroll to change the volume.

Press `D`, type `/` and a phrase, then choose a line with `j` or `k`. Enter plays it. Search reads local SRT, VTT and ASS files directly. Install FFmpeg to search embedded text in local videos.

## See what is playing

<img src="docs/images/inspector.webp" width="960" alt="The playback inspector over a playing film, listing its resolution, codec, colour space, frame rate and bitrate, then the hardware decoder, the renderer and the frames written to the terminal.">

Press `i` for the source, the decoder and the frames that reached your terminal, all measured while the film runs.

## Make it yours

Sixteen palettes come built in, and `:theme` previews each one over the film. Keys, aliases and mpv options go in `~/.config/kinetty/config.toml`; `kinetty --sample-config` prints a file to start from, and `:so` reloads it during playback.

The [manual](docs/manual.md) lists every key, command and setting. It also describes the session contract, which lets another program launch kinetty and follow its progress.

## Script a review

Save a mark with `Ma` and quit. Use the time in seconds to extract a still from the same file.

```sh
at=$(kinetty --list-marks movie.mkv | jq -er '.marks.a') &&
    ffmpeg -ss "$at" -i movie.mkv -frames:v 1 still.png
```

For a separate review session, `python3 examples/review.py movie.mkv` prints the marks you set during that run. It leaves local playback history alone.

## Work on it

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --release
```

The terminal tests run the real binary against a fake terminal and need `ffmpeg` for their fixtures. Start with [ARCHITECTURE.md](ARCHITECTURE.md) for the map and [CONVENTIONS.md](CONVENTIONS.md) before a change.

## License

[MIT](LICENSE). The film in the captures is [Sintel](https://durian.blender.org/), © Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).
