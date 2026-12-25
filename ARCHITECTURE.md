# Architecture

kinetty decodes with libmpv in-process and draws each frame into the terminal with the Kitty graphics protocol. Text, input and layout belong to the player; mpv only decodes, keeps time and renders subtitles into the frame.

## Threads and who owns what

| Thread | Owns | Talks to |
| --- | --- | --- |
| main (`app.rs`) | all state: media observations, layers, layout, settings | sends mpv commands, draws text through the writer |
| `mpv-events` (`engine.rs`) | the only caller of `mpv_wait_event` | typed `EngineEvent`s to main |
| `render` (`render.rs`) | libmpv's render context | frames to the writer; never calls the client API |
| `tty-writer` (`term.rs`) | every byte written to the terminal | nothing; coalesces frames |
| `input` | crossterm's reader on `/dev/tty` | key, mouse, paste and resize events to main |
| `thumbnails` (`thumbs.rs`) | a second, silent mpv core | preview pictures to main |

## Codemap

- `mpv.rs`: the libmpv FFI. Other `unsafe` calls stand beside what they need: `gl.rs`, `kitty.rs` (shared memory), `term.rs` (modes and signals) and a few descriptors in `app.rs` and `session.rs`.
- `engine.rs`: options, observed properties, track and cache parsing.
- `inspector.rs` samples mpv and process memory while the statistics menu is open. The writer counts flushed and replaced video images.
- `render.rs`: render loop and target geometry. The terminal writer alternates image IDs after coalescing frames.
- `kitty.rs`: the probe (transport, usage hints, the terminal's colours), shared-memory and direct frame transport.
- `term.rs`: process signals, terminal modes (`Session`), job control, size, the writer.
- `text.rs`: display text. It cleans metadata, names streams and cuts credentials out of addresses.
- `dialogue.rs` reads local subtitles on a worker and owns the optional FFmpeg extraction process.
- `cues.rs` parses SRT, WebVTT and ASS into rows with a start and an end. A row's index identifies it until the track changes.
- `navigation.rs` holds per-file marks, loop points and the filtered cue list. It finds the line spoken at a given time.
- `timeline.rs` maps media time to terminal columns and tracks jumps and pending seeks.
- `schedule.rs` chooses the next redraw and wake-up deadlines.
- `watch.rs` saves standalone local playback under the XDG state directory. Caller sessions bypass this store.
- `app.rs`: the event loop, actions, the command line, mouse handling.
- `ui.rs`: the ruler, the status line and the panels. An open panel is a split: the picture gets the cells beside or above it. `layout` builds a list of positioned items; `draw` paints it and `Layout::hit` answers clicks from the same list.
- `actions.rs`: the action registry used by bindings, help and the config sample.
- `command.rs`: `:` command parsing, completion and the line editor.
- `playlist.rs`: standalone playlist snapshots, selection and edits through libmpv.
- `config.rs`: settings layers (defaults, file, profile, command line), themes and key maps.
- `session.rs`: the caller contract (manifest, events socket, result file).

## Invariants

- One writer. No other code writes to the terminal while a session runs, so graphics escapes never interleave with text.
- Text stands on solid cells and never blends into the picture, so it reads the same on a white frame as on a black one. Frames leave mpv unshaded.
- The previous frame stays until its replacement is placed: frames alternate between image ids 1 and 2, and the old id is deleted after the new placement.
- Shared memory is used again only after the terminal has reached a later picture: it reads in order and removes each name as it goes. A lock on every buffer lets the next start sweep what a killed player left.
- A finished picture waits for the time mpv gave it. A new target or a new frame ends the wait.
- When the GPU renderer fails, the software one takes over and the main loop selects the video track again, because mpv drops it with the old renderer.
- Teardown order: thumbnails, input, render context, event thread, mpv core, then the screen. The render context holds an `Arc<Mpv>`, so it can never outlive the core.
- mpv owns the clock. The UI shows the last observed time, or a pending seek target that is cleared when mpv confirms or rejects the seek.
- Paste and typed text in the command line never reach key bindings.
- Settings and themes are data. Nothing in them is executed; mpv options that would take the screen, input or scripting are refused.
- Metadata is cleaned of control characters before display. Headers, credentials and URL query strings never reach the screen or a trace: `text::trace`, `say` and the error paths redact what they are given, and stream titles come from `text::media_name`.
- `Session::enter` takes the installed `Signals`, so a signal during the graphics probe still restores the terminal.
