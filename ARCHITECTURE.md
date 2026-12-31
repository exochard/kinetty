# Architecture

kinetty decodes with libmpv in-process and draws each frame into the terminal with the Kitty graphics protocol. Text, input and layout belong to the player; mpv only decodes, keeps time and renders subtitles into the frame.

## Threads and who owns what

| Thread | Owns | Talks to |
| --- | --- | --- |
| main (`app.rs`) | all state: media observations, layers, layout, settings | sends mpv commands, draws text through the writer |
| `mpv-events` (`engine.rs`) | the only caller of `mpv_wait_event` | typed `EngineEvent`s to main |
| `render` (`render.rs`) | libmpv's render context | frames to the writer; of the client API it calls only the clock |
| `tty-writer` (`term.rs`) | every byte written to the terminal | nothing; coalesces frames |
| `input` (`input.rs`) | reading `/dev/tty` and the resize signal | key, mouse, paste and resize events to main; the terminal's answers to the link |
| `thumbnails` (`thumbs.rs`) | a second, silent mpv core | preview pictures and the strip of a clip, to main |
| `thumbnails`, a second one while a clip is cut | a core that decodes with full care | the two ends of the clip, to main |
| `settings` (`config.rs`) | writes to the settings file | failures to main |
| `save` (`save.rs`), one for each picture or clip | the file it writes, and for a clip the mpv core that encodes it (`clip.rs`) | how far it is, and the end of it, to main |
| `dialogue` (`dialogue.rs`) | reading one subtitle track | its text to main |
| `rescue` (`term.rs`) | nothing until a request to end goes unanswered or closing takes too long | restores the terminal, says what may be lost, writes the result as far as the disk answers and ends the process |

## Codemap

- `mpv.rs`: the libmpv FFI. Other `unsafe` calls stand beside what they need: `gl.rs`, `kitty.rs` (shared memory), `term.rs` (modes and signals) and a few descriptors in `app/run.rs` and `session.rs`.
- `engine.rs`: options, observed properties, track and cache parsing.
- `opening.rs`: which items may open and what each may open in turn. Its `Gate` answers mpv's hooks before, between and after. A `Door` does it for a second core.
- `inspector.rs` samples mpv and process memory while the statistics menu is open. The writer counts flushed and replaced video images.
- `render.rs`: render loop and target geometry. The terminal writer alternates image IDs after coalescing frames.
- `kitty.rs`: the probe (transport, usage hints, PNG, the terminal's colours), shared-memory and direct frame transport.
- `link.rs`: how large a picture a remote terminal gets and when the next may leave, from the time the last ones took.
- `png.rs`: the PNG encoder. Strips of rows are compressed on several threads and joined into one stream.
- `input.rs`: decodes what the terminal sends into crossterm's event types and the ids of answered graphics queries.
- `term.rs`: process signals, terminal modes (`Session`), job control, size, the writer.
- `save.rs`: files somebody asked for. It finds the name, or the names Tab offers, writes under another one beside its place and renames at the end. For `:w` the render thread draws the picture at the size of the film, once mpv has answered what was asked of it before, such as to hide the subtitles.
- `disk.rs`: asks the disk for those names on a thread of its own, since one on a server that is gone may never answer. Typing waits 0.3 s, saving 4 s, and then the player says so.
- `clip.rs`: a clip and its two ends, the window of its strip, and the silent mpv core that encodes it.
- `text.rs`: display text. It cleans metadata, names streams and cuts credentials out of addresses. `from_bytes` and `to_path` carry file names that are not UTF-8.
- `dialogue.rs` reads local subtitles on a worker and owns the optional FFmpeg extraction process, which hands SRT, ASS and WebVTT over as they are. A file and that output count up to 64 MiB.
- `cues.rs` parses SRT, WebVTT and ASS into rows with a start and an end. A row's index identifies it until the track changes.
- `navigation.rs` holds per-file marks, loop points and the filtered cue list. It finds the line spoken at a given time.
- `timeline.rs` maps media time to terminal columns and tracks jumps and pending seeks.
- `halo.rs`: text on the film. `Place::measure` tells how bright the picture is behind each cell, and `Halo` makes of that how dark it has to be there.
- `wave.rs`: the timeline under a cursor. `Wave` moves its swell on with time and draws it as a small picture in steps of a cell, `Swell`.
- `schedule.rs` chooses the next redraw and wake-up deadlines.
- `watch.rs` saves standalone local playback under the XDG state directory. Caller sessions bypass this store.
- `recent.rs` prints the films of that store for `kinetty -r`, picks one by number or name, and feeds the shell completions in `completions/`. Titles come out of film files: every reader treats them as text and never lets a shell evaluate one.
- `app.rs`: the state of a session and the event loop. What the loop calls lives in `app/`, one job to a file:
  - `run.rs`: a session from the first query to the restored terminal.
  - `playback.rs`: what mpv reports, and the properties and commands it is sent. `seeking.rs`, `tracks.rs`, `dialogue.rs` and `skips.rs` hold what a viewer does with a film.
  - `keys.rs`: keys and the mouse. `commands.rs` carries out actions and the command line, `menus.rs` the rows of a panel.
  - `settings.rs`: settings and themes while the player runs. `saves.rs`: files on their way to the disk, and leaving meanwhile.
  - `previews.rs`: the picture over the timeline. `draw.rs`: layout, drawing and suspending.
  - `cutting.rs`: the view a clip is cut in: its keys and mouse, the pictures it asks for, and the way to the file.
- `ui.rs`: the layout of the screen: the controls under the film, the panels and the view a clip is cut in. `Place` says where the timeline goes, and all else is laid out from that. An open panel is a split: the picture gets the cells beside or above it. `layout` builds a list of positioned items; `draw` paints it and `Layout::hit` answers clicks from the same list.
  - `ui/controls.rs`, `ui/menu.rs` and `ui/clip.rs` lay out the three of them. `ui/palette.rs` gives each part its colours.
- `actions.rs`: the action registry used by bindings, help and the config sample.
- `command.rs`: `:` command parsing, completion and the line editor. What an argument could be comes from the player: `App::choices`.
- `playlist.rs`: standalone playlist snapshots, selection and edits through libmpv.
- `config.rs`: settings layers (defaults, file, profile, command line), themes and key maps.
- `session.rs`: the caller contract (manifest, events socket, result file).
- `fuzz.rs`, in tests only: made-up input for the parsers, the same in each run. `KINETTY_FUZZ` and `KINETTY_FUZZ_SEED` go further and elsewhere.
- `tests/pty/`: the player in a simulated terminal, one subject to a file. `harness.rs` holds the terminal, the clips and the servers they come from.

## Invariants

- One writer. No other code writes to the terminal while a session runs, so graphics escapes never interleave with text.
- No cell of the controls over the film is painted, since a halo would lie over the paint. A mark, elsewhere a letter in a block of the accent, is a bright letter there. Kitty lets a picture below its cells show through those of exactly the default background, and the letters stand on that. Beside the film they keep the colours of the terminal, or of a theme that names its own panel. Text over the pictures of a clip is painted one step off the terminal's background, which hides what lies below.
- Text on the film is always light: `palette::on_film` raises the colours of the theme to a least brightness and keeps their hue. The picture gives way instead. `halo.rs` darkens it around the letters and along the timeline until words have a contrast of 4.5 and the line one of 3, on white as well. Over the last three cells at either end of the line the dark goes down in steps to nothing, so there the line can have less. A film that is dark enough gets no halo.
- The render thread measures the picture before it hands it over, since nobody has the pixels afterwards. It looks at sixteen points in each cell of the rows the controls can take: in every picture while they are on the film, four times a second otherwise. The main thread follows the values smoothly, to the end when the film stops, jumps at a cut, and gives a step of darkness back only when the film is darker by more than one. A film that wavers around the middle therefore changes nothing.
- A halo is a picture with alpha at `HALO_Z`: over the film, under the swell and the letters. Its blocks are a cell wide and a quarter of one high. It goes out when a step changes, not with each picture of the film.
- The controls never move or resize the picture. Only a panel does, a clip being cut, where the film gives way to stills, and `NO_COLOR`, where nothing darkens it.
- The swell under a cursor is a picture between the cells and their letters, in the colour of the line it stands on. It keeps to the upper half of its own row, where no block character could stand, so nothing makes room for it. Over a bright film the halo follows its steps, a block into the row above. It costs nothing at rest: it is sent again only when it looks different, and redraws at its pace end when it has arrived.
- The stills of a clip lie one step below the film, and their markers are text over them. While a clip is cut the writer holds back pictures of the film, except where the clip plays in the place of an end.
- A preview goes along with the cursor by its placement alone; the pixels are sent once. A picture under way is finished when another is wanted, for a quarter of a second at most. Otherwise a cursor on the move would never see one.
- A preview decoder counts only what mpv tells after the answer to its own seek. A seek given up for a newer one still reports its end, and by that the old picture would pass for the new.
- Previews and the clip encoder open the film through a `Door`, with the `Rules` of the player. A second core knows no list the item came out of and no page yt-dlp found, so `Rules::again` tells it. The item is judged once more all the same, since the file may be another one by now, and a pipe or a device is never read twice.
- The core that encodes a clip runs at a lower priority, and its file gets its name only when every box of the MP4 is there. A broken connection looks like the end of the film, so a clip shorter than asked is given up when mpv's network reader has reported an error. FFmpeg 8 reports none. There the bytes of the film tell: reading stopped with more of them to go than an index takes, a fiftieth of the film. Either way no track may have been read as far as the clip's end, since a film can have sound that ends early or few pictures.
- mpv's encoder writes the last picture without a length, and players drop it. A filter therefore repeats that picture once, just behind the end: the repeat is lost and the clip has every frame.
- The encoder core has no clock, so a sound delay is a filter there. FFmpeg's AAC encoder never comes to an end when a channel gets more bits than it can use, so `clip::bits` follows the channels and the sample rate.
- mpv's encoder waits for the first sound of a track, for ever when the track ended before the clip begins. `clip::silent` notices, and the clip is written once more without sound.
- MPEG-TS and MPEG-PS have no index. A seek begins to read at its target, lands on the next whole picture, and when none follows mpv closes the film as if it had ended. `engine::early` makes the player, previews and clips start reading 12 seconds ahead. What seeks to whole pictures instead, a drag or a preview under the cursor, gains nothing by that, so within 12 seconds of the end it is exact as well (`engine::only_exactly`), and `hr-seek=no` does not hold for a recording.
- The shell keeps its screen until the first picture, which the writer sends in the same write that takes the screen. Text drawn before that waits in the writer. Without a picture the main loop asks for the screen after half a second.
- A film begins with its first picture. Drawing that one compiles shaders, and the clock would run on meanwhile, so mpv starts paused and `App::let_go` starts it. A stream, sound alone and the software renderer do not wait, nor does a film half a second after it opened when nothing is being drawn. A pause the viewer asks for in between stays.
- The previous frame stays until its replacement is placed: frames alternate between image ids 1 and 2, and the old id is deleted after the new placement.
- Shared memory is used again only after the terminal has reached a later picture: it reads in order and removes each name as it goes. A lock on every buffer lets the next start sweep what a killed player left.
- Every picture for a remote terminal is written between two queries with ids of their own. A write that returns says nothing there, because ssh holds a megabyte or two. The writer starts no picture the link has no room for, and nothing is measured on a local terminal, whose cost is unpacking.
- The speed of a link is all bytes of the last second and a half over all their time. Single pictures mislead: both answers to a small one can arrive together, and some links deliver in bursts. A picture still on its way counts as soon as it lowers the speed. What is on its way is counted in bytes as well as in pictures: a dark scene is a row of small ones, and the bright picture after it is not.
- A query that was asked is owed an answer. Before the shell gets the terminal back, the writer finishes the picture it holds, and the player waits for the answers, two and a half seconds at most, or three and a half in the middle of a picture. Otherwise the shell would read them as typed.
- A finished picture waits for the time mpv gave it. A new target or a new frame ends the wait.
- `gl.rs` tries desktop OpenGL before OpenGL ES 3, each without a surface before an offscreen one, on every display the driver offers. The software renderer is what remains.
- Hidden subtitles stay chosen: `V` sets only mpv's two visibility options. The clip view and picking a track start from `App::subtitles_hidden`.
- When the GPU renderer fails, the software one takes over. mpv plays to its `null` output in between, because it drops the picture of an item that loses its renderer. Nothing is reopened, so a stream or standard input goes on as well. A new output makes mpv seek to where the film is. When it can do that neither in the file nor in what it has buffered, the video track is put aside first and the sound carries on alone until the next key frame.
- The software renderer cannot turn a picture. `engine::turn_for_software` adds a filter that does, for the player and for previews.
- An item counts as typed when mpv knows no list or folder it came out of, and a saved queue remembers which of its files were. Any other item has to be a file or a network address, and yt-dlp sees only typed pages and what it found on them.
- `opening::enter` keeps an item to itself, for the player and for previews. It sets mpv's `access-references` and `demuxer` and FFmpeg's format and protocol whitelists, which nested files inherit. An item whose limits cannot be set does not open. The player never reads a list to judge what mpv would make of it.
- One set of limits holds for all that opens at the same time, so an item opens in two steps. What reaches further than captions may opens alone, and what lies beside it follows in mpv's `on_preloaded` hook. Cover art always waits, because no mpv option names its reader. Other captions and sound open together with the film: mpv compares the tracks with those of the film before to keep the viewer's choice, and does so before that hook.
- mpv opens the parts of an edit list with its own streams, wherever the list came from, so `stream-lavf-o` holds the same protocols as `demuxer-lavf-o`. No protocol that waits for a sender is among them unless the address of the item itself waits. What a caller adds beside a film may wait only when the film is in one piece, since late parts would open with that permission. A track from the network that does not wait may be made of parts, such as an HLS playlist, and they come from the network as well.
- For RTSP to a group the server names the port, so only a typed address may use it. `one_to_one` holds the others to UDP and TCP.
- A viewer's own `demuxer-lavf-o` and `stream-lavf-o` are extended from the text they were set with, because mpv drops the quoting from what it hands back. The limits stand before and after it: one separator too many makes mpv lose the pair that follows.
- Nothing on the main thread waits for a preview decoder. It ends on its own and is joined when the player closes.
- A caller's captions open on the mpv event thread. A slow file there costs the main thread nothing, and keys are heard meanwhile.
- mpv finds the second file of picture captions by cutting four bytes off the whole path. `opening::second` does the same, and only a plain file in the same folder may open.
- A caller's options are accepted by exact name. mpv has options under the same prefixes that run commands, load libraries and write files.
- mpv gets the absolute path that was checked, for a caller's source, a track and every item nobody typed. It reads schemes, home folders and standard input into names, and `loadfile` turns `file://-` into a dash.
- mpv can hold the main thread inside a call for good. The rescue watches from the start: a signal or Ctrl-C that stays unseen for five seconds, or a close that takes five, ends the process. The main loop leaves it the outcome and the local history once a second.
- `kinetty -r` never waits for the disk of a film: it asks each file system on a thread of its own for half a second, and completion reads the records alone.
- Teardown order: thumbnails, render context, files being saved, input, event thread, mpv core, then the screen. The render context holds an `Arc<Mpv>`, so it can never outlive the core.
- A question to mpv overtakes the commands that wait in its queue. Whether the film stands still is therefore asked of `App::paused`, which knows the last pause that was sent. A clip takes its tracks and the subtitle delay from `App::asked` first, for the same reason.
- mpv begins with the top of its list once its scripts are loaded, whatever it was told before. A saved queue therefore opens its film first, and the ones above it are inserted when that one has begun.
- Whoever leaves while a file is being saved waits for it with the film held still. Until then only leaving at once and staying can be chosen.
- mpv owns the clock. The UI shows the last observed time, or a pending seek target that is cleared when mpv confirms or rejects the seek.
- Paste and typed text in the command line never reach key bindings. A paste goes on to its end, however long it pauses; Esc, Ctrl-C and any other key end one whose end never came, while reports, the mouse and released keys do not. One over 1 MiB is refused whole. The answers inside go to the link.
- Settings and themes are data. Nothing in them is executed; mpv options that would take the screen, input or scripting are refused, and so are the `osd-` ones. A `profile` may still set such options, so those the player owns are set once more after the viewer's. They are written on their own thread, the newest value of each key.
- Metadata is cleaned of control characters before display. Headers, credentials and URL query strings never reach the screen or a trace: `text::trace`, `say` and the error paths redact what they are given, and stream titles come from `text::media_name`. Among other words nothing tells where an address ends whose password has a space in it, and other programs quote pieces of one: yt-dlp names a page after its last part, login and all. The command line, a manifest and each item that opens are therefore noted with `text::given` before anything is said about them. `redact` looks for those and the pieces of their logins first, and judges the rest by its looks.
- `Session::enter` takes the installed `Signals`, so a signal during the graphics probe still restores the terminal. `main` installs them before it reads a manifest, so an early signal still leaves a result.
