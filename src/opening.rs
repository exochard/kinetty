//! What may open, and what it may open in turn.
//!
//! mpv and FFmpeg follow the names they find in a file: a cue sheet, an edit
//! list, a stream list or an index of pictures names further files. What
//! somebody typed may do that. An item that a list, a folder or a caller named
//! is kept to itself, and so is everything beside a film. mpv and FFmpeg hold
//! to it, so the player never reads a file to judge what they would make of it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use crate::mpv::{Error, Event, Mpv};
use crate::text::{address_name, from_bytes, to_path, trace, unescape};

/// Who named the item.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Origin {
    Typed,
    /// The program that started the player.
    Caller,
    /// A list or a folder.
    Listed,
}

#[derive(Clone, Default)]
pub struct Rules {
    /// A caller named the source, and nobody typed it.
    pub session: bool,
    /// yt-dlp is there for the pages somebody typed, not for every address.
    pub typed_pages: bool,
    /// Items of a saved queue that had come out of a list or a folder.
    pub listed: HashSet<String>,
    /// Sound a caller names. It opens together with the source, and as either
    /// may then reach what the other may, both are on this machine or neither.
    pub sound: Vec<String>,
    /// What else a caller names for the source.
    pub extras: Vec<Extra>,
    /// The one item a second core opens again.
    pub again: Option<Again>,
}

/// An item the player has open. Another core judges it once more, by what the
/// player knew: the file may be another one by now.
#[derive(Clone)]
pub struct Again {
    pub path: String,
    /// yt-dlp found it.
    pub page: bool,
}

/// Captions or sound that open after the source, with limits of their own.
#[derive(Clone)]
pub struct Extra {
    pub name: String,
    pub path: String,
    /// The command that adds them.
    pub add: Vec<String>,
}

impl Rules {
    /// For another core that opens `source`, if `mpv` plays that now.
    pub fn again(&self, mpv: &Mpv, source: &str) -> Option<Rules> {
        // The queue may move on in the middle. What was read then is of two items.
        let now = || Some((mpv.property("path")?, mpv.property("playlist-playing-pos")?));
        let (path, at) = now().filter(|(path, _)| path == source)?;
        let mut rules = self.clone();
        // The other core knows no list it came out of.
        if self.origin(mpv, &at, &path) == Origin::Listed {
            rules.listed.insert(path.clone());
        }
        // A page has another address once it is found, whoever let yt-dlp look.
        let found = mpv.property("stream-open-filename").is_some_and(|open| open != path);
        let page = is_page(&path) && found;
        let still = now()? == (path.clone(), at);
        rules.again = Some(Again { path, page });
        still.then_some(rules)
    }

    /// Where the item that is opening came from, and the list it came out of.
    fn place(&self, mpv: &Mpv, path: &str) -> (Origin, Option<String>) {
        let now = || mpv.property("playlist-playing-pos").unwrap_or_default();
        let mut at = now();
        loop {
            let origin = self.origin(mpv, &at, path);
            let list = mpv.property(&format!("playlist/{at}/playlist-path"));
            // Others may have joined the queue above it meanwhile.
            let then = now();
            if then == at {
                return (origin, list);
            }
            at = then;
        }
    }

    pub fn origin(&self, mpv: &Mpv, index: &str, path: &str) -> Origin {
        let entry = |key: &str| mpv.property(&format!("playlist/{index}/{key}"));
        let name = entry("filename").unwrap_or_default();
        let listed = |name: &str| self.listed.contains(name);
        // mpv notes the list or folder an item came out of. The queue may have
        // moved on since the index was read.
        if entry("playlist-path").is_some() || listed(path) || listed(&name) || !same(&name, path) {
            Origin::Listed
        } else if self.session {
            Origin::Caller
        } else {
            Origin::Typed
        }
    }
}

/// Whether two names of a file are one. Before 0.42 mpv makes a path whole that
/// was typed in part, and straightens one with `//` or `/./` in it.
fn same(name: &str, path: &str) -> bool {
    let whole = |name: &str| std::fs::canonicalize(to_path(name)).ok();
    let file = || scheme(name).is_none() && name != "-";
    name == path || file() && whole(name).is_some_and(|name| whole(path) == Some(name))
}

/// Decides about each item while mpv waits, in the order mpv asks.
pub struct Gate {
    rules: Rules,
    /// Pages yt-dlp was asked about. What it found on one is followed as well.
    pages: HashSet<String>,
    /// Files somebody typed. An archive among them becomes a list of its own.
    typed: HashSet<String>,
    current: Option<Opening>,
}

impl Gate {
    pub fn new(rules: Rules) -> Self {
        Gate {
            rules,
            pages: HashSet::new(),
            typed: HashSet::new(),
            current: None,
        }
    }

    /// Decide about the item mpv is about to open. Returns the name of one that
    /// is refused.
    pub fn loading(&mut self, mpv: &Mpv) -> Option<String> {
        self.current = None;
        let path = mpv.property("path")?;
        crate::text::given(&path);
        let (origin, list) = self.rules.place(mpv, &path);
        let only = self.rules.typed_pages && only_for_ytdlp(&path);
        // Files on this machine are none of a server's business.
        let far = list.as_deref().is_some_and(network) && !network(&path);
        let again = self.rules.again.as_ref().filter(|again| again.path == path);
        let allowed = match origin {
            // It would take from the player what comes only once.
            _ if again.is_some() && plays_once(&path) => false,
            Origin::Typed => true,
            Origin::Caller => path == "-" || openable(&path),
            Origin::Listed => {
                let known = || again.is_some() && archive(&path).is_some_and(|file| openable(&file));
                !far && openable(&path) || self.in_typed_archive(&path, list.as_deref()) || known()
            }
        };
        let found = again.is_some_and(|again| again.page);
        let followed = found || origin == Origin::Typed || list.is_some_and(|list| self.pages.contains(&list));
        let trap = || local(&path).is_some_and(|folder| folder.is_dir() && is_trap(&folder));
        if !allowed || only && !followed || trap() {
            return Some(refuse(mpv, &path));
        }
        match enter(mpv, &path, origin, &self.rules.sound) {
            Ok(opening) => self.current = Some(opening),
            Err(e) => {
                trace(&format!("cannot limit an item: {e}"));
                return Some(refuse(mpv, &path));
            }
        }
        if only {
            self.ask_ytdlp(mpv, path);
        } else if origin == Origin::Typed && path != "-" && local(&path).is_some() {
            self.typed.insert(path);
        }
        None
    }

    /// mpv could not open an item by itself. For a page yt-dlp is next, unless
    /// nobody asked for that page.
    pub fn failed(&mut self, mpv: &Mpv) {
        let Some(path) = mpv.property("path").filter(|p| self.rules.typed_pages && is_page(p)) else {
            return;
        };
        let (origin, list) = self.rules.place(mpv, &path);
        let typed = origin == Origin::Typed;
        let again = self.rules.again.as_ref();
        let found = again.is_some_and(|again| again.page && again.path == path);
        if found || typed || list.is_some_and(|list| self.pages.contains(&list)) {
            self.ask_ytdlp(mpv, path);
        } else {
            refuse(mpv, &path);
        }
    }

    /// The item is open and mpv has not chosen its tracks yet: time for what
    /// had to wait beside it. Returns the names of what a caller named and does
    /// not open.
    pub fn opened(&mut self, mpv: &Mpv) -> Vec<String> {
        let opening = self.current.take().unwrap_or_default();
        if let Err(e) = opening.beside(mpv) {
            trace(&format!("nothing is opened beside the item: {e}"));
        }
        let extras = &self.rules.extras;
        let failed = extras
            .iter()
            .filter(|c| !network(&c.path) && add(mpv, c).is_err())
            .map(|c| c.name.clone())
            .collect();
        // Those on the network follow while the film plays, and may be made of
        // parts, as a film from there may. The parts of a film made of several
        // may open as late as they do, and so may those of sound from the
        // network that came with it.
        let rtsp = extras.iter().any(|c| is_rtsp(&c.path));
        let waiting = extras.iter().any(|c| waits_by_nature(&c.path)) || rtsp && in_packets(mpv);
        let whole = mpv.property("current-demuxer").is_some_and(|d| d != "timeline");
        let reach = if waiting && whole && !self.rules.sound.iter().any(|s| network(s)) {
            Reach::Waiting
        } else {
            Reach::Network
        };
        let follow = || {
            limit(mpv, reach, false)?;
            streams(mpv, reach)?;
            if reach == Reach::Network && !opening.given.is_empty() {
                put(mpv, "access-references", &opening.given)?;
            }
            match rtsp {
                true => hold(
                    mpv,
                    "demuxer-lavf-o",
                    &[formats(mpv, reach, false), one_to_one(mpv)?].concat(),
                ),
                false => Ok(()),
            }
        };
        if !extras.is_empty()
            && let Err(e) = follow()
        {
            trace(&format!("cannot limit what follows: {e}"));
        }
        failed
    }

    fn ask_ytdlp(&mut self, mpv: &Mpv, page: String) {
        // Its captions and its sound come as edit lists of addresses.
        for name in ["sub-demuxer", "audio-demuxer"] {
            let _ = put(mpv, name, "");
        }
        self.pages.insert(page);
    }

    /// Whether an item lies in an archive somebody typed. mpv makes a list of
    /// one, whose items name it once more.
    fn in_typed_archive(&self, item: &str, list: Option<&str>) -> bool {
        let typed = |file: &str| self.typed.iter().any(|typed| same(file, typed));
        archive(item).is_some_and(|file| list.is_some_and(|list| same(list, &file)) && typed(&file))
    }
}

/// The archive an item lies in.
fn archive(item: &str) -> Option<String> {
    let (file, _) = item.strip_prefix("archive://")?.split_once("|/")?;
    Some(unescape(file))
}

/// Whether a second reader would take something from the first.
fn plays_once(address: &str) -> bool {
    let kind = local(address).and_then(|path| Some(std::fs::metadata(path).ok()?.file_type()));
    kind.is_some_and(|kind| kind.is_fifo() || kind.is_char_device() || kind.is_socket())
}

/// The way into a core that plays one item of the player's again.
pub struct Door {
    gate: Gate,
    given_up: Option<u64>,
}

impl Door {
    pub fn new(rules: Rules) -> Self {
        Door {
            gate: Gate::new(rules),
            given_up: None,
        }
    }

    /// The next event that is not about opening. `ready` runs before the tracks
    /// are chosen. An error names an item that is refused.
    pub fn wait(&mut self, mpv: &Mpv, seconds: f64, ready: impl FnOnce(&Mpv)) -> Result<Event, String> {
        // What stopped an item is read from the log before mpv goes on.
        match mpv.wait_event(if self.given_up.is_some() { 0.0 } else { seconds }) {
            Event::Loading(id) => {
                let refused = self.gate.loading(mpv);
                mpv.continue_hook(id);
                if let Some(name) = refused {
                    return Err(format!("{name} may not be opened"));
                }
            }
            Event::NotOpened(id) => {
                self.gate.failed(mpv);
                mpv.continue_hook(id);
            }
            Event::GivenUp(id) => self.given_up = Some(id),
            Event::Nothing => {
                self.given_up.take().inspect(|id| mpv.continue_hook(*id));
            }
            Event::Preloaded(id) => {
                self.gate.opened(mpv);
                ready(mpv);
                mpv.continue_hook(id);
            }
            event => return Ok(event),
        }
        Ok(Event::Nothing)
    }
}

/// Open the item to nothing. A hook cannot say no, so the item ends with an
/// error, as any broken file does.
fn refuse(mpv: &Mpv, path: &str) -> String {
    let _ = mpv.command(&["set", "stream-open-filename", "null://"]);
    // mpv would still look through the folder for what belongs to it.
    for name in BESIDE {
        let _ = put(mpv, name, "no");
    }
    let name = address_name(path);
    trace(&format!("refused {name}"));
    name
}

/// Set an option for the item that opens. It ends with the item.
fn put(mpv: &Mpv, name: &str, value: &str) -> Result<(), Error> {
    mpv.command(&["set", &format!("file-local-options/{name}"), value])
}

fn option(mpv: &Mpv, name: &str) -> String {
    mpv.property(&format!("options/{name}")).unwrap_or_default()
}

pub fn is_page(address: &str) -> bool {
    ["http://", "https://", "ytdl://"]
        .iter()
        .any(|scheme| address.starts_with(scheme))
}

/// Pages mpv's script gives to yt-dlp without trying them itself, as
/// [`script_options`] tells it.
fn only_for_ytdlp(address: &str) -> bool {
    let host = address.split_once("://").map_or("", |(_, rest)| rest);
    let host = host
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let site = |name: &str| {
        host.strip_suffix(name)
            .is_some_and(|h| h.is_empty() || h.ends_with('.'))
    };
    address.starts_with("ytdl://") || is_page(address) && ["youtube.com", "youtu.be", "twitch.tv"].into_iter().any(site)
}

/// `script-opts` for a player that asks yt-dlp about typed pages alone. Its
/// script must not take other pages first on its own.
pub fn script_options(own: &str) -> String {
    const FIRST: &str = "^%w+%.youtube%.com/|^youtube%.com/|^youtu%.be/|^%w+%.twitch%.tv/|^twitch%.tv/";
    extended(own, &[("ytdl_hook-try_ytdl_first", "no"), ("ytdl_hook-include", FIRST)])
}

/// A list of mpv's `name=value` pairs with further ones, which win. mpv reads
/// the length of a value first, so commas and quotes are part of it.
///
/// The last of a name counts. But what somebody wrote may end in a separator
/// too many, which mpv takes for a part of the name after it, so the further
/// ones stand in front as well.
fn extended(own: &str, more: &[(&str, &str)]) -> String {
    let more = more
        .iter()
        .map(|(name, value)| format!("{name}=%{}%{value}", value.len()));
    let more = more.collect::<Vec<_>>().join(",");
    match own.is_empty() || more.is_empty() {
        true => format!("{own}{more}"),
        false => format!("{more},{own},{more}"),
    }
}

/// Formats that open further files or run as programs. The others hold all
/// there is to play.
const REACHING: [&str; 15] = [
    "avisynth",
    "concat",
    "dash",
    "dvdvideo",
    "hls",
    "image2",
    "image2pipe",
    "imf",
    "mlv",
    "rtp",
    "rtsp",
    "sap",
    "sdp",
    "vapoursynth",
    "webm_dash_manifest",
];
/// Those of them a stream on the network is made of. `sdp` only tells where to
/// wait for one.
const STREAMS: [&str; 4] = ["dash", "hls", "rtp", "rtsp"];
/// Pictures of captions in two files: an index, and one beside it that the
/// index does not name.
const TWO_FILES: &str = "vobsub";
/// What a stream may name: more of the network, nothing on this machine, and
/// nothing that opens a port here.
const ASKING: &str = "http,https,httpproxy,tcp,tls,crypto,data,rtmp,rtmpe,rtmps,rtmpt,rtmpte,rtmpts,ffrtmpcrypt,ffrtmphttp,mmsh,mmst,ftp,ftps,sftp,smb,gopher,gophers,ipfs,ipns";
/// Schemes that may open a port here and play what arrives at it.
const WAITING: [&str; 6] = ["udp", "udplite", "rtp", "srtp", "srt", "rist"];

/// What an item may open besides itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reach {
    /// Whatever it names.
    Anything,
    Nothing,
    /// More of the network, by asking for it.
    Network,
    /// The same, and it waits for what it plays.
    Waiting,
    /// The same again, where a description tells it to.
    Described,
}

/// What holds FFmpeg to a reach, by the name of its option.
type Limits = Vec<(&'static str, String)>;

fn protocols(waiting: bool) -> (&'static str, String) {
    let list = match waiting {
        true => format!("{ASKING},{}", WAITING.join(",")),
        false => ASKING.into(),
    };
    ("protocol_whitelist", list)
}

/// The limits of FFmpeg's formats. `pairs`: the second file of captions may
/// open too.
fn formats(mpv: &Mpv, reach: Reach, pairs: bool) -> Limits {
    let all = mpv.property("demuxer-lavf-list").unwrap_or_default();
    let kept = |name: &&str| match reach {
        _ if *name == TWO_FILES => pairs,
        Reach::Anything => true,
        Reach::Nothing => !REACHING.contains(name),
        Reach::Described if *name == "sdp" => true,
        Reach::Network | Reach::Waiting | Reach::Described => !REACHING.contains(name) || STREAMS.contains(name),
    };
    let kept = (
        "format_whitelist",
        all.split(',').filter(kept).collect::<Vec<_>>().join(","),
    );
    match reach {
        Reach::Anything if pairs => Vec::new(),
        Reach::Anything | Reach::Nothing => vec![kept],
        Reach::Network => vec![kept, protocols(false)],
        Reach::Waiting | Reach::Described => vec![kept, protocols(true)],
    }
}

/// Add limits to an option of FFmpeg's.
fn hold(mpv: &Mpv, name: &str, limits: &[(&'static str, String)]) -> Result<(), Error> {
    let more: Vec<(&str, &str)> = limits.iter().map(|(name, value)| (*name, value.as_str())).collect();
    // As it was given: mpv drops the quoting from what it hands back.
    put(mpv, name, &extended(mpv.given(name), &more))
}

/// Whether RTSP may bring its stream in packets, which need a port here.
fn in_packets(mpv: &Mpv) -> bool {
    !["tcp", "http"].contains(&option(mpv, "rtsp-transport").as_str())
}

/// RTSP to the player alone. For a transmission to a group the server says
/// where to listen, and it may name any port of this machine.
fn one_to_one(mpv: &Mpv) -> Result<Limits, Error> {
    let by = match option(mpv, "rtsp-transport").as_str() {
        "tcp" | "http" => return Ok(Vec::new()),
        "udp" => "udp",
        // Those FFmpeg tries by itself, less the groups.
        _ => {
            put(mpv, "rtsp-transport", "lavf")?;
            "udp+tcp"
        }
    };
    Ok(vec![("rtsp_transport", by.into())])
}

/// Hold mpv's own streams to a reach. It opens the parts of an edit list with
/// them, wherever the list came from.
fn streams(mpv: &Mpv, reach: Reach) -> Result<(), Error> {
    hold(mpv, "stream-lavf-o", &[protocols(reach == Reach::Waiting)])
}

/// Hold what opens from here on to itself, or to the network.
fn limit(mpv: &Mpv, reach: Reach, pairs: bool) -> Result<(), Error> {
    put(mpv, "access-references", "no")?;
    hold(mpv, "demuxer-lavf-o", &formats(mpv, reach, pairs))
}

/// Open what a caller names on this machine.
fn add(mpv: &Mpv, extra: &Extra) -> Result<(), Error> {
    limit(mpv, Reach::Nothing, own_pair(&extra.path))?;
    let args: Vec<&str> = extra.add.iter().map(String::as_str).collect();
    trace(&args.join(" "));
    mpv.command(&args)
}

/// Where mpv takes the second file of captions from. It cuts the ending off
/// the whole path, so the dot in a folder's name can lead out of that folder.
fn second(index: &Path) -> PathBuf {
    let name = index.as_os_str().as_bytes();
    let (stem, ending) = match name.len().checked_sub(4) {
        Some(dot) if name[dot] == b'.' && name.ends_with(b"IDX") => (&name[..dot], ".SUB"),
        Some(dot) if name[dot] == b'.' => (&name[..dot], ".sub"),
        _ => (name, ".sub"),
    };
    PathBuf::from(OsString::from_vec([stem, ending.as_bytes()].concat()))
}

/// Whether a file, should it be an index of captions, leads to a plain file
/// in its own folder.
fn own_pair(address: &str) -> bool {
    local(address).is_none_or(|file| {
        let second = second(&file);
        second.parent() == file.parent() && !leads_away(&second)
    })
}

/// Endings of films that mpv's own lists leave out.
const FILMS: [&str; 37] = [
    "264", "265", "3gpp", "amv", "asf", "avc", "divx", "dv", "evo", "f4v", "h264", "h265", "hevc", "m1v", "m2t", "m2v",
    "m4b", "mjpeg", "mjpg", "mk3d", "mod", "mpe", "mpg4", "mpv", "mts", "nut", "obu", "qt", "rm", "tod", "tp", "trp",
    "vob", "vro", "weba", "wtv", "xvid",
];

/// What mpv looks for beside an item, by the option that says how.
const BESIDE: [&str; 3] = ["sub-auto", "audio-file-auto", "cover-art-auto"];

/// How an item opens. mpv opens it first, together with the captions and the
/// sound that may reach as little as it does. The rest has to wait, because
/// one set of limits holds for all that opens at the same time.
#[derive(Clone, Debug, Default)]
pub struct Opening {
    formats: Limits,
    references: String,
    /// The viewer's own setting for those.
    given: String,
    /// Those of [`BESIDE`] that wait, and the values they had.
    later: Vec<(&'static str, String)>,
}

/// Prepare mpv for the item it opens next.
pub fn enter(mpv: &Mpv, path: &str, origin: Origin, sound: &[String]) -> Result<Opening, Error> {
    let typed = origin == Origin::Typed;
    // Out of a list a dash is the name of a file.
    let file = local(path).filter(|_| path != "-" || origin == Origin::Listed);
    let file = file.map(|file| absolute(&file)).transpose()?;
    if let Some(file) = file.as_deref().filter(|_| !typed) {
        // What was checked is what mpv opens. It would read a scheme, a home
        // folder or standard input into some names.
        mpv.command(&["set", "stream-open-filename", file])?;
    }
    let file = file.as_deref().map(to_path);
    let film = || file.as_deref().is_some_and(|f| f.is_file() && is_film(mpv, f));
    // RTSP comes over TCP, unless the viewer's settings say otherwise.
    let rtsp = is_rtsp(path);
    let waiting = waits_by_nature(path);
    let reach = if waiting || rtsp && (typed || in_packets(mpv)) {
        Reach::Waiting
    } else if typed && is_sdp(path) {
        Reach::Described
    } else if network(path) {
        Reach::Network
    } else if !typed || film() {
        Reach::Nothing
    } else {
        Reach::Anything
    };

    let folder = |file: PathBuf| file.parent().map(Path::to_path_buf);
    let beside = file.clone().and_then(folder);
    let mut folders: Vec<PathBuf> = sound.iter().filter_map(|s| folder(local(s)?)).collect();
    let known = searched(mpv, beside.as_deref()).map(|f| folders.extend(f)).is_some();
    let named = endings(mpv, &["sub-auto-exts", "audio-exts"]);
    let held: Vec<Contents> = folders.iter().map(|f| contents(f, &named)).collect();
    let pipes = !known || held.iter().any(|h| h.pipes);

    let pairs = !pipes && sound.iter().map(String::as_str).chain([path]).all(own_pair);

    // mpv follows what it finds behind an address by itself, with the protocols
    // given here. An address that waits needs those that wait, one on top of
    // another, so nothing that arrives there may name a further one.
    let alone = waiting || reach == Reach::Described;
    if network(path) {
        streams(mpv, if waiting { Reach::Waiting } else { Reach::Network })?;
    }

    let given = option(mpv, "access-references");
    let mut references = given.clone();
    match file.as_deref() {
        _ if alone => {
            references = "no".into();
            put(mpv, "access-references", "no")?;
        }
        _ if reach == Reach::Anything || network(path) => {}
        Some(folder) if folder.is_dir() => {}
        Some(file) if is_list(file) => put(mpv, "demuxer", "playlist")?,
        // Linked chapters lie in other films of the same folder. What lies
        // beside the film opens at the same time and could reach as far.
        Some(file) if is_matroska(file) && !pipes && !held.iter().any(|h| h.folders) => {
            put(mpv, "demuxer", "mkv")?;
        }
        _ => {
            references = "no".into();
            put(mpv, "access-references", "no")?;
        }
    }
    let mut formats = formats(mpv, reach, pairs);
    if rtsp && !typed {
        formats.extend(one_to_one(mpv)?);
    }
    hold(mpv, "demuxer-lavf-o", &formats)?;

    let mut later = Vec::new();
    for name in BESIDE {
        let waits = pipes || reach != Reach::Nothing || name == "cover-art-auto";
        let own = option(mpv, name);
        if waits && own != "no" {
            put(mpv, name, "no")?;
            later.push((name, own));
        }
    }
    if pipes {
        later.clear();
    }
    Ok(Opening {
        formats,
        references,
        given,
        later,
    })
}

impl Opening {
    /// Open what waited beside the item, which may reach no further than itself.
    fn beside(&self, mpv: &Mpv) -> Result<(), Error> {
        if self.later.is_empty() {
            return Ok(());
        }
        limit(mpv, Reach::Nothing, true)?;
        for name in BESIDE {
            let own = self.later.iter().find(|(later, _)| *later == name);
            put(mpv, name, own.map_or("no", |(_, own)| own))?;
        }
        mpv.command(&["rescan-external-files", "keep-selection"])?;
        // Parts of the item itself may open later on.
        hold(mpv, "demuxer-lavf-o", &self.formats)?;
        put(mpv, "access-references", &self.references)
    }
}

/// A film may have anything beside it. A list may name what it likes.
fn is_film(mpv: &Mpv, file: &Path) -> bool {
    let ending = ending(file);
    FILMS.contains(&ending.as_str()) || listed(mpv, &["video-exts", "audio-exts"], &ending)
}

/// Whether an ending is in one of mpv's lists.
fn listed(mpv: &Mpv, lists: &[&str], ending: &str) -> bool {
    let has = |list: &&str| option(mpv, list).split(',').any(|e| e.eq_ignore_ascii_case(ending));
    lists.iter().any(has)
}

fn is_rtsp(address: &str) -> bool {
    is(address, &["rtsp", "rtsps"])
}

/// Whether sound from here may listen on this machine for what it plays.
/// `transport` is mpv's option for RTSP.
pub fn may_listen(address: &str, transport: Option<&str>) -> bool {
    let packets = transport.is_some_and(|by| !["tcp", "http"].contains(&by));
    waits_by_nature(address) || is_rtsp(address) && packets
}

/// Whether sound from here cannot share the limits of the film beside it.
pub fn needs_own_limits(address: &str) -> bool {
    waits_by_nature(address) || is_rtsp(address)
}

/// Whether an address names a description of a stream that arrives elsewhere.
fn is_sdp(address: &str) -> bool {
    let path = address.split(['?', '#']).next().unwrap_or_default();
    network(address) && ending(Path::new(path)) == "sdp"
}

fn is_list(file: &Path) -> bool {
    ["m3u", "m3u8", "pls"].contains(&ending(file).as_str())
}

fn ending(file: &Path) -> String {
    let ending = file.extension().and_then(|e| e.to_str()).unwrap_or_default();
    ending.to_ascii_lowercase()
}

fn is_matroska(file: &Path) -> bool {
    use std::io::Read as _;
    let mut start = [0; 4];
    let read = std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut start));
    read.is_ok() && start == [0x1a, 0x45, 0xdf, 0xa3]
}

/// Whether an address nobody typed may be opened. A device or a pipe blocks
/// the player or takes its keyboard, and mpv's own schemes reach local files
/// by other names.
fn openable(address: &str) -> bool {
    let Some(path) = local(address) else {
        return network(address) && !waits(address);
    };
    match std::fs::metadata(&path) {
        Ok(m) => (m.is_file() || m.is_dir()) && !leads_away(&path),
        // What cannot be found or reached fails in mpv, which says so better.
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ),
    }
}

/// What to hand to mpv for a source. mpv takes `file://-` for standard input;
/// here a dash alone is that. A caller's name is a path and nothing else.
pub fn source(address: &str, session: bool) -> String {
    let path = local(address).filter(|_| address != "-" && (session || scheme(address).is_some()));
    let path = path.and_then(|path| absolute(&path).ok());
    path.unwrap_or_else(|| address.into())
}

/// What to open for a track a caller names: an absolute path, which mpv reads
/// no other meaning into, or an address on the network.
pub fn track(address: &str) -> Option<String> {
    let Some(path) = local(address) else {
        return (network(address) && !waits(address)).then(|| address.into());
    };
    let path = absolute(&path).ok()?;
    let file = to_path(&path);
    let plain = std::fs::metadata(&file).is_ok_and(|m| m.is_file()) && !leads_away(&file);
    // By these names mpv opens the disc around them.
    let disc = file
        .file_name()
        .is_some_and(|name| DISCS.iter().any(|(_, mark)| name.eq_ignore_ascii_case(mark)));
    (plain && !disc).then_some(path)
}

fn absolute(path: &Path) -> Result<String, Error> {
    let path = std::path::absolute(path).map_err(|e| Error {
        context: "current folder".into(),
        message: e.to_string(),
    })?;
    Ok(from_bytes(path.as_os_str().as_bytes()))
}

fn scheme(address: &str) -> Option<(&str, &str)> {
    address
        .split_once("://")
        .filter(|(name, _)| name.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)))
}

fn local(address: &str) -> Option<PathBuf> {
    match scheme(address) {
        Some((name, rest)) if name.eq_ignore_ascii_case("file") => Some(to_path(&unescape(rest))),
        Some(_) => None,
        None => Some(to_path(address)),
    }
}

fn is(address: &str, schemes: &[&str]) -> bool {
    scheme(address).is_some_and(|(name, _)| schemes.contains(&name.to_ascii_lowercase().as_str()))
}

pub fn network(address: &str) -> bool {
    // Without `tls`, whose addresses can name files of keys to read.
    const NETWORK: [&str; 32] = [
        "http", "https", "ytdl", "rtmp", "rtmpe", "rtmps", "rtmpt", "rtmpte", "rtmpts", "rtsp", "rtsps", "mms", "mmsh",
        "mmst", "srt", "rist", "udp", "udplite", "rtp", "srtp", "tcp", "ftp", "ftps", "sftp", "smb", "dav", "davs",
        "webdav", "webdavs", "ipfs", "ipns", "gopher",
    ];
    is(address, &NETWORK)
}

/// Whether an address waits for what it plays, or may be told to. It opens with
/// limits of its own.
fn waits_by_nature(address: &str) -> bool {
    is(address, &WAITING)
}

/// Whether an address may open a port of this machine and play what somebody
/// sends there. Every library splits an address in its own way, so what any of
/// them could take for the word to wait counts.
fn waits(address: &str) -> bool {
    let Some((name, rest)) = scheme(address) else {
        return false;
    };
    let told = |option: &str| {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        // `m%6fde` is `mode` too.
        let name = unescape(&unescape(name)).trim().to_ascii_lowercase();
        name == "listen" || name == "mode" && value != "caller"
    };
    // A multicast group is a sender with a name of its own. Where the system
    // refuses the port, or the group needs an interface, FFmpeg listens to
    // everybody instead.
    let group = || {
        let place = rest.strip_prefix('@').unwrap_or(rest);
        let place = place
            .strip_suffix('/')
            .unwrap_or(place)
            .parse::<std::net::SocketAddrV4>();
        place.is_ok_and(|place| place.ip().is_multicast() && place.port() >= 1024)
    };
    match name.to_ascii_lowercase().as_str() {
        "udp" | "udplite" | "rtp" | "srtp" => !group(),
        // One address can name several ends, each of which may wait.
        "rist" => true,
        // The server would choose where to wait.
        "rtsp" | "rtsps" => rest
            .split(['?', '&'])
            .skip(1)
            .any(|option| option.eq_ignore_ascii_case("multicast")),
        "srt" | "tcp" | "rtmp" => rest.split(['?', '#', '&', ';']).skip(1).any(told),
        _ => false,
    }
}

/// The folders mpv looks through for what belongs to an item in `folder`.
/// None when one of them cannot be told.
fn searched(mpv: &Mpv, folder: Option<&Path>) -> Option<Vec<PathBuf>> {
    let lists = ["sub-file-paths", "audio-file-paths"].map(|list| option(mpv, list));
    let names = lists.iter().flat_map(|list| list.split(':')).filter(|n| !n.is_empty());
    let mut folders: Vec<PathBuf> = folder.map(Path::to_path_buf).into_iter().collect();
    for name in names {
        let path = match name.strip_prefix("~/") {
            Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(to_path(rest)),
            // A folder of mpv's own.
            None if name.starts_with("~~") => return None,
            None => to_path(name),
        };
        folders.push(folder.map_or(path.clone(), |folder| folder.join(path)));
    }
    Some(folders)
}

fn is_pipe(t: std::fs::FileType) -> bool {
    t.is_fifo() || t.is_char_device() || t.is_block_device()
}

/// Whether a name leads to a pipe or a device, or into `/proc`, where a name
/// stands for whatever the player has open at the moment somebody looks.
fn leads_away(path: &Path) -> bool {
    if std::fs::metadata(path).is_ok_and(|m| is_pipe(m.file_type())) {
        return true;
    }
    let mut path = path.to_path_buf();
    // As many links as the system follows.
    for _ in 0..40 {
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
        let Ok(folder) = folder.unwrap_or(Path::new(".")).canonicalize() else {
            return false;
        };
        if folder.starts_with("/proc") {
            return true;
        }
        match std::fs::read_link(&path) {
            Ok(next) => path = folder.join(next),
            Err(_) => return false,
        }
    }
    true
}

/// What of a folder mpv would open beside a film.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Contents {
    /// A pipe or a device, by link or by itself.
    pipes: bool,
    /// A folder with the name of captions or of sound. mpv opens one for the
    /// other, and looks for a disc in it.
    folders: bool,
}

/// Look through a folder once. `endings` are those of captions and sound, in
/// small letters. mpv looks for no name without an ending.
fn contents(folder: &Path, endings: &HashSet<String>) -> Contents {
    let mut found = Contents::default();
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries.flatten(),
        // Its files may open all the same, by name.
        Err(e) => {
            found.pipes = e.kind() == std::io::ErrorKind::PermissionDenied;
            return found;
        }
    };
    for entry in entries {
        // Nearly every entry is a plain file, and that is known without asking
        // the disk again.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().is_none() {
            continue;
        }
        found.pipes |= if kind.is_symlink() {
            leads_away(&path)
        } else {
            is_pipe(kind)
        };
        if found.pipes {
            break;
        }
        found.folders |= endings.contains(&ending(&path)) && path.is_dir();
    }
    found
}

/// The endings in mpv's lists.
fn endings(mpv: &Mpv, lists: &[&str]) -> HashSet<String> {
    let lists = lists.iter().map(|list| option(mpv, list).to_ascii_lowercase());
    lists
        .flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

/// Folders of a disc, and the file that tells mpv of one in it or beside it.
const DISCS: [(&str, &str); 3] = [
    ("VIDEO_TS", "VIDEO_TS.IFO"),
    ("AUDIO_TS", "AUDIO_TS.IFO"),
    ("BDMV", "MovieObject.bdmv"),
];

/// Whether a folder has the names of a disc and more in it than files. mpv
/// looks for a disc in each folder it opens, and reads what it finds there.
/// Behind mpv the names count in any case.
fn is_trap(folder: &Path) -> bool {
    let named = |folder: &Path, name: &str| -> Vec<PathBuf> {
        let listed = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let same = listed
            .filter(|e| e.file_name().eq_ignore_ascii_case(name))
            .map(|e| e.path());
        // A folder nobody may list still opens what is asked for by name.
        let exact = Some(folder.join(name)).filter(|p| std::fs::symlink_metadata(p).is_ok());
        same.chain(exact).collect()
    };
    let marked = |(part, mark): (&str, &str)| {
        !named(folder, mark).is_empty() || named(folder, part).iter().any(|part| !named(part, mark).is_empty())
    };
    DISCS.into_iter().any(marked) && !only_files(folder)
}

/// Whether there are only files in a folder and in those inside it.
fn only_files(folder: &Path) -> bool {
    // More than any disc has. The player waits for this answer.
    let mut left = 20_000;
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return false;
        };
        for entry in entries {
            let Ok((path, kind)) = entry.and_then(|e| Ok((e.path(), e.file_type()?))) else {
                return false;
            };
            left -= 1;
            if left == 0 {
                return false;
            }
            let linked = || std::fs::metadata(&path).is_ok_and(|m| m.is_file()) && !leads_away(&path);
            if kind.is_dir() {
                folders.push(path);
            } else if !(kind.is_file() || kind.is_symlink() && linked()) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn a_playlist_opens_files_and_network_addresses_only() {
        let link = std::env::temp_dir().join(format!("kinetty-device-{}.mkv", std::process::id()));
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        for bad in [
            "/dev/null",
            "/dev/tty",
            "file:///dev/null",
            "FILE:///dev/%6eull",
            "/tmp/../dev/null",
            link.to_str().unwrap(),
            "edl:///dev/tty",
            "av://lavfi:testsrc",
            "fd://0",
            "memory://#EXTM3U",
            "tls://x.org?cafile=/dev/tty",
        ] {
            assert!(!openable(bad), "{bad}");
        }
        std::fs::remove_file(&link).unwrap();
        let own = std::env::current_exe().unwrap();
        for good in [
            own.to_str().unwrap(),
            "/tmp",
            "/no/such/film.mkv",
            "https://x.org/a.m3u8?u=file:///dev/tty",
            "HTTP://x.org/a",
            "ytdl://abc",
            "What? A film: part 1.mkv",
        ] {
            assert!(openable(good), "{good}");
        }
    }

    #[test]
    fn a_disc_is_no_track() {
        let dir = folder("disc-track");
        for (name, opens) in [
            ("video_ts.ifo", false),
            ("MovieObject.bdmv", false),
            ("sound.mka", true),
        ] {
            let file = dir.join(name);
            std::fs::write(&file, "DVDVIDEO-VMG").unwrap();
            assert_eq!(track(file.to_str().unwrap()).is_some(), opens, "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kinetty-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_disc_with_more_than_files_in_it_is_a_trap() {
        use std::os::unix::fs::symlink;
        for (part, mark) in [
            ("", "VIDEO_TS.IFO"),
            ("VIDEO_TS", "VIDEO_TS.IFO"),
            ("video_ts", "Video_ts.ifo"),
            ("BDMV", "MovieObject.bdmv"),
        ] {
            let dir = folder("disc");
            let inside = dir.join(part).join("more");
            std::fs::create_dir_all(&inside).unwrap();
            std::fs::write(dir.join("film.mkv"), "x").unwrap();
            // A copy may be made of links, to files.
            symlink(dir.join("film.mkv"), inside.join("00000.m2ts")).unwrap();
            let marked = dir.join(part).join(mark);
            std::fs::write(&marked, "x").unwrap();
            assert!(!is_trap(&dir), "{part}/{mark}");
            symlink("/dev/null", inside.join("00001.m2ts")).unwrap();
            assert!(is_trap(&dir), "{part}/{mark} beside a device");
            // Any other folder may hold what it likes.
            std::fs::remove_file(&marked).unwrap();
            assert!(!is_trap(&dir), "{part} without its mark");
            symlink("/dev/null", &marked).unwrap();
            assert!(is_trap(&dir), "{part}/{mark} is a device");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn only_yt_dlp_opens_the_pages_its_script_takes_first() {
        for page in [
            "ytdl://abc",
            "https://www.youtube.com/watch?v=x",
            "http://YouTu.be/x",
            "https://m.twitch.tv?x",
        ] {
            assert!(only_for_ytdlp(page), "{page}");
        }
        for other in [
            "https://x.org/youtube.com/a.mkv",
            "https://notyoutube.com/a",
            "/films/youtube.com",
            "rtsp://youtube.com/a",
        ] {
            assert!(!only_for_ytdlp(other), "{other}");
        }
    }

    #[test]
    fn a_callers_track_opens_as_what_was_checked() {
        let dir = folder("tracks");
        let captions = dir.join("one two.srt");
        std::fs::write(&captions, "x").unwrap();
        let captions = captions.to_str().unwrap();
        assert_eq!(track(captions).as_deref(), Some(captions));
        let address = format!("file://{}", captions.replace(' ', "%20"));
        assert_eq!(track(&address).as_deref(), Some(captions));
        assert_eq!(track("https://x.org/a.vtt").as_deref(), Some("https://x.org/a.vtt"));
        // mpv would read a scheme or a home folder into a name left relative.
        let here = std::env::current_dir().unwrap().join("Cargo.toml");
        assert_eq!(track("Cargo.toml").as_deref(), here.to_str());
        let home = std::env::var("HOME").unwrap();
        for bad in [
            "-",
            "~",
            "~/..",
            &home,
            "/dev/null",
            "file:///dev/null%00",
            "/dev/null\0",
            "/no/such/captions.srt",
            "edl:///dev/tty",
            "fd://0",
        ] {
            assert_eq!(track(bad), None, "{bad}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_dash_is_standard_input() {
        let here = std::env::current_dir().unwrap();
        let dash = here.join("-").to_str().unwrap().to_owned();
        for session in [false, true] {
            assert_eq!(source("-", session), "-");
            assert_eq!(source("file://-", session), dash);
            assert_eq!(source("file:///a%20b", session), "/a b");
            assert_eq!(source("https://x.org/-", session), "https://x.org/-");
        }
        assert_eq!(source("~/a.mkv", false), "~/a.mkv");
        assert_eq!(source("~/a.mkv", true), here.join("~/a.mkv").to_str().unwrap());
    }

    #[test]
    fn pipes_and_devices_beside_a_film_are_found_through_links() {
        let dir = folder("beside");
        std::fs::write(dir.join("film.mkv"), "x").unwrap();
        std::fs::create_dir(dir.join("extras")).unwrap();
        std::os::unix::fs::symlink("film.mkv", dir.join("same.mkv")).unwrap();
        // Nothing is looked for under a name without an ending.
        std::os::unix::fs::symlink("/dev/null", dir.join("control")).unwrap();
        let named = HashSet::from(["srt".to_owned()]);
        let found = || contents(&dir, &named);
        assert_eq!(found(), Contents::default());
        std::fs::create_dir(dir.join("Film.SRT")).unwrap();
        assert!(found().folders && !found().pipes);
        std::os::unix::fs::symlink("/dev/null", dir.join("film.srt")).unwrap();
        assert!(found().pipes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_index_leads_to_a_file_beside_it() {
        for (index, want) in [
            ("/f/x.idx", "/f/x.sub"),
            ("/f/X.IDX", "/f/X.SUB"),
            ("/f/x", "/f/x.sub"),
            ("/f/x.info", "/f/x.info.sub"),
            ("/v.1/a", "/v.sub"),
            ("/v./ab", "/v.sub"),
            ("a", "a.sub"),
        ] {
            assert_eq!(second(Path::new(index)), Path::new(want), "{index}");
            assert_eq!(own_pair(index), !want.starts_with("/v."), "{index}");
        }
        assert!(own_pair("https://x.org/v.1/a"));
    }

    #[test]
    fn nobody_but_the_viewer_opens_a_port() {
        for bad in [
            "srt://127.0.0.1:47411?mode=listener",
            "SRT://x.org:1?latency=2&mode=rendezvous",
            "srt://x.org:1?mode=caller&mode=listener",
            "srt://127.0.0.1:47411?m%6fde=listener",
            "srt://127.0.0.1:47411?mode=caller&%6Dode=listener",
            "srt://x.org:1?a=b;mode=listener",
            "srt://x.org:1#?mode=listener",
            "srt://x.org:1?m%256fde=listener",
            "rist://@127.0.0.1:47412",
            "rist:///@:47412",
            "rist://127.0.0.1:47411,rist://@:47412",
            "tcp://0.0.0.0:80?listen=1",
            "rtmp://0.0.0.0/live?listen=1",
            "udp://127.0.0.1:1234",
            "udp://@:1234",
            "udp://239.1.1.1:80",
            "udp://239.1.1.1:1234?localport=5000",
            "udp://x@239.1.1.1:1234",
            "rtp://[ff02::1]:5004",
            "rtp://[::1]:5004",
            "rtp://x.org:5004",
            "rtsp://x.org/a?tcp&multicast",
        ] {
            assert!(!openable(bad) && track(bad).is_none(), "{bad}");
        }
        for good in [
            "srt://x.org:1?mode=caller",
            "srt://x.org:1",
            "srt://x.org:1?streamid=%23!::r%3Dlive",
            "srt://x.org:1?mode=caller&latency=200#live",
            "srt://x.org:1?streamid=#!::r=live,m=request",
            "srt://x.org:1?streamid=a;b.c&passphrase=what?ever%21",
            "tcp://x.org:1",
            "udp://@239.1.1.1:1234",
            "rtp://239.1.1.1:5004/",
            "https://x.org/a?mode=listener&listen=1",
        ] {
            assert!(openable(good) && track(good).is_some(), "{good}");
        }
    }

    #[test]
    fn a_link_into_proc_is_not_a_file() {
        let dir = folder("proc");
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let open = format!("/proc/self/fd/{}", file.as_raw_fd());
        let link = |name: &str, to: &str| {
            std::os::unix::fs::symlink(to, dir.join(name)).unwrap();
            dir.join(name).to_str().unwrap().to_owned()
        };
        // Each is a plain file at this moment.
        let far = link("far.srt", &link("near.srt", &open));
        let through = format!("{}/{}", link("fds", "/proc/self/fd"), file.as_raw_fd());
        for bad in [&open, &far, &through] {
            assert!(std::fs::metadata(bad).unwrap().is_file());
            assert!(!openable(bad) && track(bad).is_none(), "{bad}");
        }
        let round = link("round", "round");
        assert_eq!(track(&round), None);
        let good = link("good.srt", std::env::current_exe().unwrap().to_str().unwrap());
        assert!(openable(&good) && track(&good).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn further_pairs_follow_the_viewers_own_as_they_were_given() {
        assert_eq!(extended("", &[("a", "1,2")]), "a=%3%1,2");
        let own = r#"user_agent=%5%a, "b"#;
        assert_eq!(extended(own, &[("a", "")]), format!("a=%0%,{own},a=%0%"));
        // Whatever this one ends in, one of the two is read.
        let own = r#"a="b":"#;
        assert_eq!(extended(own, &[("x", "1,2")]), format!("x=%3%1,2,{own},x=%3%1,2"));
        assert_eq!(extended(own, &[]), own);
    }

    #[test]
    fn a_second_core_gets_the_rules_of_what_plays_now_alone() {
        let dir = folder("again");
        let (film, list) = (dir.join("tone.wav"), dir.join("list.m3u"));
        let rate = 8000u32;
        let mut wave = [
            &b"RIFF"[..],
            &(36 + rate).to_le_bytes(),
            b"WAVEfmt ",
            &16u32.to_le_bytes(),
        ]
        .concat();
        wave.extend([1u16, 1].map(u16::to_le_bytes).concat());
        wave.extend([rate, rate].map(u32::to_le_bytes).concat());
        wave.extend([1u16, 8].map(u16::to_le_bytes).concat());
        wave.extend([&b"data"[..], &rate.to_le_bytes(), &vec![128; rate as usize]].concat());
        std::fs::write(&film, wave).unwrap();
        std::fs::write(&list, film.to_str().unwrap()).unwrap();
        let options = [("ao", "null"), ("vo", "null"), ("pause", "yes"), ("idle", "yes")];
        let mpv = Mpv::new(&options.map(|(k, v)| (k.to_owned(), v.to_owned()))).unwrap();
        mpv.command(&["loadfile", list.to_str().unwrap()]).unwrap();
        let start = std::time::Instant::now();
        while !matches!(mpv.wait_event(0.1), Event::FileLoaded) {
            assert!(start.elapsed().as_secs() < 20);
        }
        let (rules, path) = (Rules::default(), film.to_str().unwrap());
        let again = rules.again(&mpv, path).unwrap();
        assert!(again.listed.contains(path) && !again.again.unwrap().page);
        assert!(rules.again(&mpv, "/the/film/before.mkv").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_spelling_of_an_address_hides_that_it_waits() {
        let seeds = [
            "srt://cdn.x:9000?latency=9",
            "tcp://1.2.3.4:80",
            "rtmp://cdn.x/live?a=b#c",
            "SRT://[::1]:1",
        ];
        let words = [
            "?",
            "&",
            "#",
            ";",
            "=",
            "%",
            "%3d",
            "://",
            "@",
            "mode=caller",
            "listen",
            " ",
        ];
        crate::fuzz::written(4000, &seeds, &words, |address, dice| {
            let _ = openable(address);
            if !is(address, &["srt", "tcp", "rtmp"]) {
                return;
            }
            // The word is spelt in one of the ways a library reads.
            let mut word = dice
                .pick(&["listen", "listen=1", "mode=listener", "mode=rendezvous"])
                .to_owned();
            let at = dice.below(word.find('=').unwrap_or(word.len()));
            let letter = word.as_bytes()[at];
            let spelt = [
                format!("%{letter:02x}"),
                format!("%25{letter:02X}"),
                (letter as char).to_uppercase().collect(),
            ];
            word.replace_range(at..=at, &spelt[dice.below(3)]);
            let address = format!("{address}{}{word}", dice.pick(&["?", "&", "#", ";"]));
            assert!(waits(&address) && !openable(&address), "{address}");
        });
    }
}
