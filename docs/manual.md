# kinetty manual

Every key, command and setting. The [README](../README.md) covers building from source.

## Keys

| Key | Action |
| --- | --- |
| Space | play or pause |
| h l, ← → | seek 5 s; H L 60 s |
| gg, G | beginning, end |
| Alt-h, Alt-l | go back or forward through jumps in this file |
| 35% | jump to 35 percent |
| @: | repeat the last accepted command |
| j k, ↓ ↑ | volume |
| m | mute |
| { }, Backspace | slower, faster, normal speed |
| D | browse dialogue in the selected track |
| r | play the spoken line again, or the one before when it has just begun |
| / | search dialogue |
| p | preview a position without seeking |
| y, Y | request a clipboard copy of the time or loop endpoints |
| n N | next or previous dialogue match |
| M then a–z | save the current time under a letter |
| ' then a–z | jump to a saved mark |
| v | set loop start, set end, clear loop |
| c | [cut a clip](#cut-a-clip) and save it as MP4 |
| w | save the picture as PNG, as `:w` does |
| , . | step one frame backward or forward |
| e | playlist or episode list |
| a s S | next audio track, next subtitles, next second subtitles |
| V | hide the subtitles, or show them again |
| z x | subtitle delay |
| u | undo a subtitle delay change |
| [ ] | previous or next chapter |
| < > | previous or next item |
| Tab | skip the opening or ending under the play head; where one begins, the controls come up with the key |
| t o i | tracks, settings, playback inspector |
| ? | keys and commands |
| : | command line |
| f | switch between filling the terminal and fitting the entire picture |
| Esc | close the top layer |
| q | quit |
| ctrl-z | stop the job and return to the shell; `fg` resumes |
| ctrl-c | quit, after five seconds even when the player no longer answers |

Prefix a step with a count. With the default bindings, `3l` seeks forward
15 seconds and `2k` raises the volume by two steps. `3r` plays the last three lines again. Counts also work with
long seeks, speed and subtitle delay. Esc cancels a prefix. A digit bound
in `[keys.playback]` keeps its assigned action.

The controls stand under the film: a timeline that fills as the file plays, with a gap where each chapter starts and marks as their letter. The play head carries the state and the time above the line and the chapter below it. What differs from normal, such as the volume, the speed or a loop, stands at the far end. The name of the film and its tracks are above the picture; a window of fewer than 12 rows, or one with a panel under the film, leaves them out, and `t` still lists the tracks. Panels open beside the picture, or below it in a terminal narrower than 100 columns.

Click the picture to pause or scroll to change the volume. Hover over the timeline to preview a frame, then click or drag to seek. The line swells a little under the pointer. With `NO_COLOR` or ASCII characters the line stays flat and a mark shows where you point. Press `?` for the key list.

Press `D` to open the dialogue at the line being spoken, or at the next one during a silence. Type `/` and a phrase to narrow the list as you type. The phrase is marked in every line, the lines are grouped by chapter, and ticks on the timeline show where they are spoken. In a film full of talk only the busiest places get a tick. Enter keeps the filter and Esc brings back the previous one. Move with `j` and `k`, then press Enter to play the line or Esc to return. From the picture, `/` jumps straight to a match. Both paths respect subtitle delay. Select a local VTT, SRT or ASS file, or install FFmpeg to search embedded text in a local video. Files in an older encoding use the text mpv decoded, which needs a libmpv with the `sub-lines` property. Image subtitles and text burned into the picture have no searchable cues.

If a matching track is out of sync, pause at the first voice after a silence. Press D, select the line that should start there and press = to sync the subtitles to it. The heading shows the resulting delay. Press = again to apply it to the whole track, or Esc to take it back. Press u to go back. Use z for earlier or x for later. The command :delay 0 restores the original timing. If the lines describe another scene throughout the episode, switch tracks or sources.

Press `p` to preview. The picture at that place appears above the timeline, and captions of the film move up to stay clear of it. Move one timeline cell with `h` or `l`. Zoom in with `k` and out with `j`. Zoomed in, the timeline shows the times it begins and ends at. Comma and period move by the nominal frame duration when available, so variable frame rates can give uneven steps. Enter seeks to the preview. Esc leaves playback alone. Pause first to keep the picture still while you look around.

Press `v` at each end of a selection to start looping. A third press clears it, and so does opening another item. Use `y` for the preview or playback time and `Y` for both loop endpoints separated by a space. The player sends an OSC 52 request. Your terminal decides whether to allow it.

A program that launches the player through a session can receive changed marks in the result file when playback ends.

Press `i` or enter `:stats` to inspect playback. Use `j` and `k` to scroll,
`l` to page forward and `h` to close. Measured video bitrate comes from
mpv between keyframes. A caller can supply a declared stream rate in
bits per second with the optional `stream_bps` manifest field. A dash
means the value is unavailable.

Encode + flush averages the time the writer spends sending each batch that includes video. It includes time waiting for the terminal to accept bytes.

Written counts video images flushed to the terminal, including redraws.
Replaced counts waiting images superseded by newer ones. The terminal
does not report when a display shows an image. Render time includes
any wait inside libmpv. With OpenGL, Readback shows the part spent copying the picture from the GPU, including any wait for drawing to finish. Player RSS excludes the terminal process.

## Commands

`:` opens a command line with completion (Tab) and a live preview of what Enter will do. Enter closes the prompt and runs the command. If the command fails, the error appears on the same line. Esc cancels. Up and Down recall earlier commands and restore your draft. Type part of a command and press Ctrl-R to search backward. Press it again for an older match. Repeating a relative seek with `@:` uses the current playback time.

Tab also completes what some commands take: a track or a language for `:au`, `:sub` and `:sub2`, a number for `:ch`, a name for `:profile`, and folders and files for `:w` and `:clip`. When several fit, it lists them behind the cursor.

A sign moves relative to the playhead. A clock time or percentage picks a position. An `x` changes speed, so `:1x` always returns to the original rate.

```
:+30       :-1:30       :12:34      :50%
:1x        :1.25x       :+0.1x
:vol 80    :sd +0.2     :au ja      :sub off
:sub2 ja   :w           :w! shot.png
:clip      :clip ~/Videos/
```

`:sub2` shows a second track of subtitles at the top of the picture. It takes the same words as `:sub`: a language, a track number, `next` or `off`. A language can be written with two letters or three, so `ja` and `jpn` pick the same track. The track panel has a row for it. A track shows in one place at a time, so picking it with `:sub` frees the top.

`V` takes both off the picture and leaves them chosen: `D`, `/` and `r` still know the lines, and `subs hidden` stands at the end of the row under the timeline. Another `V` brings them back, and so does picking a track.

`:w` saves the frame as a PNG at the size of the film, with the subtitles that are on it. Without a name, the file goes to the folder you started in and is called after the film and the time, as in `film-00.12.34.567.png`. A folder with a `/` at the end gets the same name. A file that exists stays as it is unless you write `:w!`. Quitting waits for a picture or a clip on its way: the film stands still, a second `q` leaves without the file, and Esc goes back to the film.

The key for it, `w`, is called `screenshot` in `[keys.playback]`.

Use `:ls` to browse files in playback order, including directories and playlists
opened by mpv. Press `j` or `k` to select an item and Enter to play it. Move
the selected item with `J` or `K`. Press `d` to remove a nonplaying item
from the queue. Editing the queue leaves the source files untouched.
Use `:b 3` to play the third item directly.

With an episode list, `:ls` opens it and `:b 3` plays episode 3. Use `:n` for the next episode and `:N` for the previous one. Within an episode, `:ch 3` goes to chapter 3.

Most commands have a short form, which `:h` lists: `:cl` is `:clip`, `:pro` is `:profile`. `:profile cinema` changes to the settings under `[profiles.cinema]` while the film plays, and `--profile cinema` starts with them.

`:set` opens settings. To change one value during playback, use `:set vol=80` or `:set sub=eng`. Choose a theme with `:colo`, open help with `:h` and quit with `:q`. Long commands such as `:seek +30` and `:speed 1` still work.

## Cut a clip

Press `c` and the film gives way to the first and last pictures of a clip, side by side, each with its time and the line spoken there. The strip below shows the film around them, bright where it belongs to the clip.

| Key | Action |
| --- | --- |
| h l, ← → | move the chosen end one frame |
| H L, Shift-← Shift-→ | move it one second |
| Tab, Shift-Tab, j k, ↓ ↑ | choose the other end |
| Space | play the clip, or stop |
| s | subtitles in the clip or not |
| y, Y | copy the time of the chosen end, or both times |
| Enter | save |
| ! | save, and replace a file of that name |
| Esc | back to the film, where it was |

A click on a picture chooses that end, and the strip takes a click or a drag. The clip begins as the loop you set with `v`. Without a loop it is the line being spoken, and in a silence the next five seconds. The first frame is in the clip; the time of the end is where the film would go on, so a clip from 1:00 to 1:05 lasts five seconds.

Enter saves an MP4 with H.264 video at the film's own size and AAC sound, in the audio track you hear and with the subtitles you see, first and second, drawn into the picture. A sound delay you have set is kept. The film goes on meanwhile and the row under the timeline counts up. When something else has to be said there, `saving 40%` stands at its end until the count is back. `:cancel` stops the file you began last and leaves nothing of it. The file is named after the film and both times, as in `film-00.03.28.750-00.03.34.667.mp4`, in the folder you started in. `:clip NAME` opens the view with a name or a folder of your own, and `:clip! NAME` may replace a file, as `!` does in the view. Quitting waits for a clip on its way; a second `q` leaves without it, and no half of it stays behind.

A clip needs a film with a length that can seek, and a window of at least 40 columns and 12 rows. Music with a cover has no film to cut. An HDR film is saved as 10-bit H.264 in its own colours, which only an HDR player shows right.

## Install from an archive

`make dist` writes a native archive and a SHA-256 file to `target/dist`, using Python 3 and the release build. The machine that receives it needs the same libmpv runtime and system libraries, and no Rust. From a directory holding one trusted archive and its checksum, run

```sh
sha256sum -c kinetty-*.tar.gz.sha256
tar -xzf kinetty-*.tar.gz
install -Dm755 kinetty-*/bin/kinetty "$HOME/.local/bin/kinetty"
kinetty --check
```

The archive also holds a completion file for bash, zsh and fish under `completions`; the next section says where each belongs.

## Completion

`make install` puts these under `share` in its `PREFIX`:

| Shell | File |
| --- | --- |
| bash | `share/bash-completion/completions/kinetty` |
| zsh | `share/zsh/site-functions/_kinetty` |
| fish | `share/fish/vendor_completions.d/kinetty.fish` |

bash (with the bash-completion package) and fish look in `~/.local/share` by themselves. zsh needs `fpath=(~/.local/share/zsh/site-functions $fpath)` before `compinit` in `.zshrc`. After `kinetty -r`, Tab completes the names of the films you played. A title needs no quotes: `kinetty -r night tr` and Tab give the rest of Night Train.

## Resume local playback

Open a local file again to continue where you left off. When you reach the end, the next play starts from the beginning. Letter marks survive both quitting and finishing. Use `--start 0` to start at the beginning without losing your marks.

Run `kinetty -r` for a table of the films you played, the latest first, with how far you got in each. Add its number to play one on, as in `kinetty -r 2`, or any part of its title or file name, as in `kinetty -r steel`. When several fit, the table shows those, with the same numbers. Two films with one title go by their file names. A terminal gets as many rows as it has room for; `kinetty -r | less` has them all, with their whole names. Films that were moved, changed or deleted are left out. A disk that does not answer within half a second keeps its films in the table, marked so. Tab completion does not look at the films at all, so it may still offer one that is gone.

Run `kinetty --resume` to reopen the last local queue with your edits. Missing files are skipped. If the current file is gone, playback starts with the next available item or the last remaining one.

The queue contains absolute paths. Kinetty writes it on exit under `$XDG_STATE_HOME/kinetty` (default `~/.local/state/kinetty`). Each local file has a separate record for its marks and position, its path, title and length. Replacing the file or changing its modification time starts a fresh record.

Use `--no-history` to leave saved playback state untouched and start without it. URLs and standard input on the command line disable history for that run. Caller sessions keep their own state.

## Settings

Edit `~/.config/kinetty/config.toml` and run `:so` during playback. Give a repeated action a name that describes its purpose.

```toml
[aliases]
op = "+90"
subs_en = "sub eng"
```

`:op` jumps ahead 90 seconds even if the opening ends sooner. Use `:sk` to follow the episode’s opening or ending markers. `:subs_en` selects English subtitles.

Aliases appear in `?` and Tab completion. Each runs one complete built-in command. An existing alias takes precedence over a new abbreviation.

`kinetty --sample-config` prints the defaults. The selected profile overrides the file, and `--set section.key=value` takes precedence over both. Use `--print-config` to see which layer supplied each setting.

On Linux, try `KINETTY_ANIME=1 kinetty episode.mkv` for slightly crisper lines. The experimental OpenGL filter adjusts brightness near strong edges only when upscaling. Leave the variable unset for normal playback.

With a GPU renderer, decoded frames stay on the GPU when mpv supports it. Set `hwdec` under `[engine.options]` to choose another way; a video filter (`vf`) needs the copy in main memory and gets it.

Without a GPU renderer mpv scales in software, which softens the picture. `sharpen = 0.45` under `[engine]`, from 0 to 1, takes some of that back. It does nothing when the GPU draws.

Software decoding uses four threads below 4K. UHD and tracks with unknown dimensions use mpv’s automatic thread selection. Set `vd-lavc-threads` under `[engine.options]` to override this per-file choice.

Playback fits the entire picture by default, keeping its aspect ratio as you resize. The controls use the space a wide film leaves free. Where there is none they stand on its lowest rows and never change its size. Their text is light there, and a film too bright for it gets darker around the letters, only as much as they need. With `NO_COLOR` set, three rows below and one above are kept free of the picture. Press `f` or double-click to fill the terminal by cropping the edges. Press again to fit. Set `full_terminal = true` under `[ui]` to start in fill mode.

In a small window the captions grow until they are about as tall as the terminal's own text. The size you choose counts from there. A `sub-scale` or `sub-font-size` under `[engine.options]` turns this off.

Open `:theme` or choose Theme in settings. Preview palettes with `j` and `k`. Enter applies the highlighted theme and saves it to `config.toml`, so the next launch opens with it. Esc restores the previous one.

```toml
[theme]
name = "tokyo-night"
```

The settings panel saves its choices the same way: theme, characters, controls, previews, fill mode, subtitle size, position and style, preferred languages and automatic skips. Choosing default, auto or the bottom position removes the line again. Only the changed value is rewritten, and the comments around it stay. Volume, speed, subtitle delay, track picks and the `f` key apply to what is playing and are not saved. When a profile or `--set` gives a value, a change to it lasts for the run and the player says so. During a caller session the player never writes the file.

A colour file at `~/.config/kinetty/themes/NAME.toml` takes precedence over a bundled palette of the same name. `NO_COLOR` uses reverse video for focus.

The default look stands on the terminal's own background, takes its text colour and adds one violet accent. It follows a light terminal too. On the film every colour is made bright enough to read and keeps its hue. Amber marks waiting, red an error. A theme or a single colour under `[theme]` replaces any of them; `"terminal"` leaves that one to the terminal.

`:reload` reads the file again and applies what changed to the playing item. Volume and captions you adjusted by hand stay unless the file asks for something new. Options under `[engine]` need a restart. A broken file keeps the working settings and names the key and line.

## Terminal compatibility

| Environment | What to check |
| --- | --- |
| Local Linux with kitty | Run `kinetty --check` for graphics support and pixel dimensions. |
| SSH | Pictures use the shell connection, see below. The terminal has to read PNG, as kitty does; without it they go whole and uncompressed, about 90 MB/s for 1280×720 at 24 frames a second. |
| A multiplexer or another terminal | Run the check inside the pane. Graphics replies and pixel dimensions must reach the player, which refuses to start without them. tmux, Zellij and GNU Screen keep the pictures to themselves, so play outside them. Clipboard requests depend on OSC 52 support. |
| A script without a controlling terminal | Use `--capabilities` or `--list-marks FILE`. Playback requires a terminal. |

`kinetty --report` prints the versions of the player, the session contract and libmpv, whether the settings are valid and what the terminal answers. It names no film and no folder, so it can go into a bug report.

`kinetty --list-marks FILE` reads local history without opening the player. Its JSON has the shape `{"contract":1,"marks":{"a":3.0}}`. Times are seconds. A file without saved marks returns an empty marks object. A caller can check for `list-marks` in the features array from `--capabilities`.

## Over SSH

Each picture goes out between two small graphics queries. The time between the answers shows how long the link and the terminal needed for it, and the next picture gets the size that fits between two frames of the film, down to about 320×180. The size drops within a few frames when the link slows down, and grows again after a second and a half with room to spare. Pictures wait on this side until the link is free, so a key waits behind a picture or two at most.

A paused film is sent once more, as sharp as half a second allows. `i` shows the size, the speed and the distance under Sent as and Link.

`SSH_CONNECTION` marks a remote terminal. Closing waits for the last answers, two and a half seconds at most, or three and a half in the middle of a picture, so that they do not end up at the shell's prompt. A link that stalls for longer can still leave some there.

## Remote addresses

An untitled stream shows its file name, or its host when the address names no media file. User names, passwords and query strings stay off the screen and out of messages, traces and results. Like any command-line argument, an address you type is still visible in the process list. A session manifest keeps it out.

A web page typed on the command line goes to `yt-dlp` when mpv cannot play it, and so do the videos `yt-dlp` finds there. Addresses in your own playlists do not, nor does anything a caller sends. Set `ytdl = "yes"` under `[engine.options]` if your playlists hold video pages.

An entry of a playlist or a folder may be a file, a folder, another playlist or an address on the network. Devices, pipes and mpv's own schemes are skipped. A file that is played this way opens nothing else: edit lists, cue sheets, archives and stream lists saved to disk do not play from a list. Type the name of one yourself and it plays, unless it has a film's ending such as `.mkv`. Captions, sound and cover art beside a film are read as that and nothing else. In a folder with a pipe or a device in it they stay closed. A folder with the names of a disc in it, `VIDEO_TS` or `BDMV`, opens only when it holds nothing but files, also when you type its name. An index of picture captions opens the `.sub` beside it, and only there.

Two things reach further. A Matroska film with linked chapters finds the parts in its own folder, unless that folder holds a pipe, a device, or a folder with the name of captions or sound, such as `film.srt`. A stream or a list from the network may name more addresses there, but no file on your machine and none that waits for a sender.

An address that waits for somebody to send, rather than asking for the film, plays only when you type it. That is `srt://` as a listener, every `rist://`, and every `udp://` and `rtp://`, except that a list may name a plain IPv4 multicast group such as `rtp://239.1.1.1:5004` and a caller one of either kind. An `.sdp` file on a server only says where to wait, so it has to be typed too, with that ending. `rtsp://` out of a list or from a caller plays over TCP. With `rtsp-transport` under `[engine.options]` it may use UDP, but a transmission to a multicast group has to be typed, because there the server chooses the port.

After `--resume` or `-r`, whatever came out of a list or a folder keeps these limits.

## Callers

Programs that browse media can hand playback to this player through a versioned contract: `--capabilities` prints it, `--session MANIFEST` plays a private JSON manifest, events stream to the caller's Unix socket, and a result file appears atomically when playback ends. See [`src/session.rs`](../src/session.rs) for the fields.

A stream that breaks off more than ten seconds before its end counts as an error, not as its end. Once the manifest is read, every end leaves a result, including a setting that stops the player before it starts and a file that never answers. A signal ends the player within ten seconds. A manifest that others can read, or that speaks another contract, gets none.

`options` takes the mpv options listed in [`src/session.rs`](../src/session.rs), such as `hwdec`, `cache`, `sid` and the caption style. Others are left out, and the player names them on the screen. Filters (`vf`, `af`) are among those, because they can load plug-ins and run scripts. Tracks in `audio_files` and `sub_files` must be files or network addresses. Captions on the network are listed after those on this machine, in the order the servers answer. The source and the tracks have the limits of an [entry of a playlist](#remote-addresses), each its own: a stream list, for one, has to come from a server. `-` needs a standard input that is not the terminal.

When the manifest lists captions in `sub_files`, the player opens those and looks for no others beside the file.

Callers with a connected Unix socket on standard output can set `"events":"-"` when `--capabilities` lists `events-stdout`. This avoids creating a socket file. The terminal still uses `/dev/tty` and standard input remains available for media.
