# kinetty

Watch video in a terminal that supports Kitty graphics. kinetty uses libmpv for playback and draws the controls as terminal text.

```sh
kinetty movie.mkv
kinetty 'https://example.org/stream.m3u8'
yt-dlp -o - URL | kinetty -
kinetty --check          # terminal and libmpv, no media
```

## Requirements

- A terminal that speaks the Kitty graphics protocol and reports its pixel size. Tested in kitty 0.51; shared memory is used locally and direct transport over SSH.
- libmpv 2.x (mpv 0.38 or later) and a Rust toolchain (1.88 or later) to build.

When the terminal cannot show graphics, the player says so and exits before reading any media. It never opens a window.

## Build and install

```sh
cargo build --locked --release
install -m 755 target/release/kinetty ~/.local/bin/
```

Uninstalling is removing that file; settings live in `~/.config/kinetty/`.

## Keys

| Key | Action |
| --- | --- |
| Space | play or pause |
| h l, ← → | seek 5 s; H L 60 s |
| j k, ↓ ↑ | volume |
| m | mute |
| / | search the selected external subtitle file |
| n N | next or previous dialogue match |
| M then a–z | save the current time under a letter |
| ' then a–z | jump to a saved mark |
| v | set loop start, set end, clear loop |
| , . | step one frame backward or forward |
| e | browse episodes supplied by the caller |
| a s | next audio track, next subtitles |
| z x | subtitle delay |
| [ ] | previous or next chapter |
| < > | previous or next item |
| Tab | skip the opening or ending under the play head |
| t o i | tracks, settings, statistics |
| ? | keys and commands |
| : | command line |
| f | switch between filling the terminal and fitting the entire picture |
| Esc | close the top layer |
| q | quit |

Click the picture to pause or scroll to change the volume. Hover over the timeline to preview a frame, then click or drag to seek. Press `?` for the key list.

Search reads local VTT, SRT and ASS files on demand. Embedded and burned-in subtitles cannot be searched. A mark lasts for the current file. A program that launches the player can receive changed marks in the result file.

## Commands

`:` opens a command line with completion (Tab) and a live preview of what Enter will do. Enter closes the prompt and runs the command. If the command fails, the error appears on the same line. Esc cancels. Up and Down recall earlier commands and restore your draft.

```
:seek +30   :seek -1:30   :seek 12:34   :seek 50%
:speed 1.25   :volume 80   :sub-delay +0.2
:chapter 3   :audio jpn   :sub off
:episodes   :theme   :settings   :stats   :help   :reload   :profile cinema   :quit
```

## Settings

Edit `~/.config/kinetty/config.toml` and run `:reload` during playback. For example, add these shortcuts for skipping ahead and returning to normal speed.

```toml
[aliases]
intro = "seek +90"
normal = "speed 1"
```

Type `:intro` to jump ahead 90 seconds. Aliases appear in `?` and Tab completion. Each runs one complete built-in command. Names must be unique and cannot replace built-ins.

`kinetty --sample-config` prints the defaults. The selected profile overrides the file, and `--set section.key=value` takes precedence over both. Use `--print-config` to see which layer supplied each setting.

On Linux, try `KINETTY_ANIME=1 kinetty episode.mkv` for slightly crisper lines. The experimental OpenGL filter adjusts brightness near strong edges only when upscaling. Leave the variable unset for normal playback.

Software decoding uses four threads below 4K. UHD and tracks with unknown dimensions use mpv’s automatic thread selection. Set `vd-lavc-threads` under `[engine.options]` to override this per-file choice.

Playback fills the terminal by default. Controls appear over the video. Press `f` or double-click to show the entire frame without cropping. Set `full_terminal = false` under `[ui]` to start in fit mode.

Open `:theme` or choose Theme in settings. Preview palettes with `j` and `k`. Enter applies the highlighted theme for this session. Esc restores the previous one. To keep a theme across launches, put its name in `config.toml`.

```toml
[theme]
name = "tokyo-night"
```

A colour file at `~/.config/kinetty/themes/NAME.toml` takes precedence over a bundled palette of the same name. `NO_COLOR` uses reverse video for focus.

`:reload` reads the file again. A broken file keeps the working settings and names the key and line.

## Callers

Programs that browse media can hand playback to this player through a versioned contract: `--capabilities` prints it, `--session MANIFEST` plays a private JSON manifest, events stream to the caller's Unix socket, and a result file appears atomically when playback ends. See `src/session.rs` for the fields.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --release
```

The PTY tests in `tests/pty.rs` run the real binary against a fake terminal and need `ffmpeg` for their fixtures. Read CONVENTIONS.md before a change and ARCHITECTURE.md for the map.

## License

MIT; see [LICENSE](LICENSE).
