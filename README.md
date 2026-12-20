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
| a s | next audio track, next subtitles |
| z x | subtitle delay |
| [ ] | previous or next chapter |
| < > | previous or next item |
| Tab | skip the opening or ending under the play head |
| t o i | tracks, settings, statistics |
| ? | keys and commands |
| : | command line |
| f | use the whole terminal |
| Esc | close the top layer |
| q | quit |

Click the picture to pause or scroll to change the volume. Hover over the timeline to preview a frame, then click or drag to seek. You can also click any shortcut below the timeline.

## Commands

`:` opens a command line with completion (Tab) and a live preview of what Enter will do. Esc closes it without doing anything.

```
:seek +30   :seek -1:30   :seek 12:34   :seek 50%
:speed 1.25   :volume 80   :sub-delay +0.2
:chapter 3   :audio jpn   :sub off
:settings   :stats   :help   :reload   :profile cinema   :quit
```

## Settings

`kinetty --sample-config > ~/.config/kinetty/config.toml` writes every setting with its default. Layers apply in this order: built-in defaults, the file, the selected profile, then `--set section.key=value`. `--print-config` shows the result and where each value came from.

Software decoding uses four threads below 4K. UHD and tracks with unknown dimensions use mpv’s automatic thread selection. Set `vd-lavc-threads` under `[engine.options]` to override this per-file choice.

Themes are TOML files with colours only, in `~/.config/kinetty/themes/NAME.toml`, chosen with `[theme] name = "NAME"`. `NO_COLOR` turns colour off; focus then shows as reverse video.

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
