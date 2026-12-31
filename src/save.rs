//! Files the player writes for the viewer, pictures and clips: where one goes,
//! and the way there.

use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::command::Choice;
use crate::png;
use crate::text::{clean, clock_name, fit, fit_end, from_home, to_path};

const CLOSED: &str = "the player was closed";

/// Why nobody waits for a file any more.
const STOPPED: &str = "stopped";

/// What is written, each in one format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Picture,
    Clip,
}

impl Kind {
    fn ending(self) -> &'static str {
        match self {
            Kind::Picture => "png",
            Kind::Clip => "mp4",
        }
    }

    /// Endings of the formats people know, which it is not written in.
    fn others(self) -> &'static [&'static str] {
        match self {
            Kind::Picture => &["jpg", "jpeg", "webp", "avif", "jxl", "gif", "bmp"],
            Kind::Clip => &["mkv", "webm", "mov", "avi", "gif", "ts", "m4v", "webp"],
        }
    }

    /// The command that writes over a file.
    pub fn over(self) -> &'static str {
        match self {
            Kind::Picture => ":w!",
            Kind::Clip => ":clip!",
        }
    }
}

/// The file to write. No name, or a folder, gets a name from the film and the
/// times it shows. `over` allows a file that is already there.
pub fn target(
    kind: Kind,
    typed: &str,
    film: &str,
    times: &[f64],
    over: bool,
    (room, ascii): (usize, bool),
) -> Result<PathBuf, String> {
    let shown = |path: &Path| shown(path, room, ascii);
    let path = way(typed)?;
    let ours = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(kind.ending()));
    if ours && path.is_symlink() && path.is_dir() {
        return Err(format!("{} leads to a folder", shown(&path)));
    }
    let path = if typed.is_empty() || typed.ends_with('/') || path.is_dir() {
        path.join(name(kind, film, times))
    } else {
        named(kind, path)?
    };
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(folder) = folder.filter(|f| !f.is_dir()) {
        return Err(format!("no folder {}", shown(folder)));
    }
    // A link may lead anywhere. It counts as the file, not as the way to one.
    match fs::symlink_metadata(&path) {
        Ok(found) if !found.is_file() && !found.is_symlink() => Err(format!("{} is not a file", shown(&path))),
        Ok(_) if !over => Err(format!("{} exists ({} replaces it)", shown(&path), kind.over())),
        _ => Ok(path),
    }
}

/// A typed path, with `~` for the home folder.
fn way(typed: &str) -> Result<PathBuf, String> {
    let home = typed.strip_prefix('~');
    match home.filter(|rest| rest.is_empty() || rest.starts_with('/')) {
        Some(rest) => {
            let home = PathBuf::from(std::env::var_os("HOME").ok_or("no home folder")?);
            Ok(home.join(to_path(rest.trim_start_matches('/'))))
        }
        None => Ok(to_path(typed)),
    }
}

/// What a typed path is about, without asking the disk.
pub fn about(typed: &str) -> PathBuf {
    let way = way(typed).unwrap_or_default();
    let here = if way.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &way
    };
    std::path::absolute(here).unwrap_or(way)
}

/// What is said of a silent disk, behind the path.
pub const SILENT: &str = " does not answer";

/// Says that a disk is silent.
pub fn silent(typed: &str, (room, ascii): (usize, bool)) -> String {
    format!("{}{SILENT}", fit_end(&from_home(&about(typed)), room, ascii))
}

/// Cut to at most `room` columns, at the path where the words behind it tell
/// that its disk is silent.
pub fn fit_said(said: &str, room: usize, ascii: bool) -> String {
    let cut = if said.ends_with(SILENT) { fit_end } else { fit };
    cut(said, room, ascii)
}

/// How a typed path could go on: folders, and files of this kind. Names that
/// the command line cannot hold as they are stay out.
pub fn names_after(kind: Kind, typed: &str) -> Vec<Choice> {
    let (folder, begun) = typed.split_at(typed.rfind('/').map_or(0, |at| at + 1));
    let place = way(if folder.is_empty() { "./" } else { folder });
    let entries = place.ok().and_then(|place| fs::read_dir(place).ok());
    let mut names: Vec<String> = entries
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let plain = clean(&name) == name && name.trim() == name;
            if !plain || name.starts_with('.') && !begun.starts_with('.') {
                return None;
            }
            // Only a link has to be followed to know where it leads.
            let kind_of = entry.file_type().ok()?;
            if !name.to_lowercase().starts_with(&begun.to_lowercase()) {
                return None;
            }
            if kind_of.is_dir() || kind_of.is_symlink() && entry.path().is_dir() {
                return Some(name + "/");
            }
            let ours = Path::new(&name).extension();
            ours.is_some_and(|e| e.eq_ignore_ascii_case(kind.ending()))
                .then_some(name)
        })
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    let choice = |name: String| Choice {
        word: format!("{folder}{name}"),
        label: name,
    };
    names.into_iter().map(choice).collect()
}

/// A file as every message names it: from the home folder on, without steps
/// back. Of a way longer than `room` it has the end.
pub fn shown(path: &Path, room: usize, ascii: bool) -> String {
    let whole = std::path::absolute(path).unwrap_or(path.into());
    let back = |p: &Path| p.components().any(|c| c == Component::ParentDir);
    let straight = || Some(whole.parent()?.canonicalize().ok()?.join(whole.file_name()?));
    let whole = Some(&whole)
        .filter(|p| back(p))
        .and_then(|_| straight())
        .unwrap_or(whole);
    fit_end(&from_home(&whole), room, ascii)
}

fn named(kind: Kind, path: PathBuf) -> Result<PathBuf, String> {
    let ending = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ending.as_deref() {
        Some(ending) if ending == kind.ending() => Ok(path),
        Some(ending) if kind.others().contains(&ending) => {
            Err(format!("kinetty writes only {}", kind.ending().to_uppercase()))
        }
        // The dot belongs to the name.
        _ => {
            let mut path = path.into_os_string();
            path.push(format!(".{}", kind.ending()));
            Ok(path.into())
        }
    }
}

fn name(kind: Kind, film: &str, times: &[f64]) -> String {
    // A file name holds 255 bytes on most systems.
    const LONGEST: usize = 200;
    let film = clean(film).replace('/', "-");
    let film = film.trim().trim_start_matches('.');
    let end = (0..=LONGEST.min(film.len())).rfind(|&i| film.is_char_boundary(i));
    let film = Some(&film[..end.unwrap_or(0)]).filter(|f| !f.is_empty());
    let times: Vec<String> = times.iter().map(|time| clock_name(*time)).collect();
    let film = film.unwrap_or(match kind {
        Kind::Picture => "picture",
        Kind::Clip => "clip",
    });
    format!("{film}-{}.{}", times.join("-"), kind.ending())
}

const WANTED: u8 = 0;
const GIVEN_UP: u8 = 1;
/// It takes its name, and nobody can stop that.
const PLACED: u8 = 2;

/// Somebody waits for the file, and wants to know how far it is.
#[derive(Clone, Default)]
pub struct Order {
    /// [`WANTED`], [`GIVEN_UP`] or [`PLACED`], and only the first ever changes.
    fate: Arc<AtomicU8>,
    /// It has come to its file, unless it was given up before.
    writes: Arc<AtomicBool>,
    percent: Arc<AtomicU32>,
}

impl Order {
    pub fn wanted(&self) -> Result<(), String> {
        match self.fate.load(Ordering::SeqCst) {
            GIVEN_UP => Err(STOPPED.to_owned()),
            _ => Ok(()),
        }
    }

    /// Whether this came first: the file is given up or takes its name, never both.
    fn settle(&self, fate: u8) -> bool {
        let order = Ordering::SeqCst;
        self.fate.compare_exchange(WANTED, fate, order, order).is_ok()
    }

    /// From here on whoever gives it up waits until nothing is left behind.
    fn writes(&self) -> Result<(), String> {
        self.writes.store(true, Ordering::SeqCst);
        self.wanted()
    }

    /// Whether that is news.
    pub fn progress(&self, percent: u32) -> bool {
        self.percent.swap(percent, Ordering::SeqCst) != percent
    }
}

/// A picture or a clip on its way to its file. It is written beside it under a
/// name of its own, so whoever looks finds the whole or what was there before.
pub struct Saving {
    pub name: String,
    /// The whole way to the file, for the shell.
    pub whole: String,
    /// Left behind only by a process that ends in the middle.
    pub part: PathBuf,
    /// A clip takes long enough to tell how far it is. A picture does not.
    slow: bool,
    order: Order,
    done: Arc<AtomicBool>,
    thread: JoinHandle<Result<u64, String>>,
}

impl Saving {
    /// The name without the way to it.
    pub fn file_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// `picture` brings opaque RGBA rows of `width` pixels. `wake` runs on the
    /// thread that writes, once [`Saving::end`] no longer waits.
    pub fn picture(
        file: PathBuf,
        name: String,
        over: bool,
        width: u32,
        picture: Receiver<Result<Vec<u8>, String>>,
        wake: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let make = move |part: &Path, order: &Order| {
            let rgba = picture.recv().map_err(|_| CLOSED)??;
            let (png, _) = png::Encoder::new().encode(rgba, width, png::Margins::default(), png::Effort::Small);
            order.writes()?;
            begin(part)?.write_all(&png).map_err(|e| said(&e))
        };
        Self::start(file, name, over, false, make, wake)
    }

    /// `make` writes the clip into the file it is given, which is there.
    pub fn clip(
        file: PathBuf,
        name: String,
        over: bool,
        make: impl FnOnce(&Path, &Order) -> Result<(), String> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let make = move |part: &Path, order: &Order| {
            order.writes()?;
            drop(begin(part)?);
            make(part, order)
        };
        Self::start(file, name, over, true, make, wake)
    }

    fn start(
        file: PathBuf,
        name: String,
        over: bool,
        slow: bool,
        make: impl FnOnce(&Path, &Order) -> Result<(), String> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let part = format!(".kinetty-{}-{}.part", std::process::id(), now.as_nanos());
        let part = file.with_file_name(part);
        let whole = shown(&file, usize::MAX, false);
        let (order, done) = (Order::default(), Arc::new(AtomicBool::new(false)));
        let thread = {
            let (part, order, done) = (part.clone(), order.clone(), done.clone());
            std::thread::Builder::new().name("save".into()).spawn(move || {
                let saved = make(&part, &order).and_then(|()| {
                    order.wanted()?;
                    // A name must not outlive what it stands for when the power goes.
                    let whole = fs::File::open(&part).and_then(|f| f.sync_all().and_then(|()| f.metadata()));
                    let size = whole.map_err(|e| said(&e))?.len();
                    // That can take seconds, and somebody may have changed their mind.
                    if !order.settle(PLACED) {
                        return Err(STOPPED.to_owned());
                    }
                    place(&part, &file, over).map_err(|e| said(&e))?;
                    let folder = file.parent().filter(|f| !f.as_os_str().is_empty());
                    // Not every file system can, and the file is there.
                    let _ = fs::File::open(folder.unwrap_or(Path::new("."))).and_then(|f| f.sync_all());
                    Ok(size)
                });
                if saved.is_err() {
                    let _ = fs::remove_file(&part);
                }
                done.store(true, Ordering::SeqCst);
                wake();
                saved
            })?
        };
        Ok(Self {
            name,
            whole,
            part,
            slow,
            order,
            done,
            thread,
        })
    }

    /// How much of it is there.
    pub fn percent(&self) -> Option<u32> {
        self.slow.then(|| self.order.percent.load(Ordering::SeqCst))
    }

    pub fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// Nobody waits for it any more. Whether that came in time to stop it.
    pub fn give_up(&self) -> bool {
        self.order.settle(GIVEN_UP)
    }

    pub fn given_up(&self) -> bool {
        self.order.wanted().is_err()
    }

    /// Wait for the end of it: how many bytes the file has, or why there is
    /// none. One given up before it came to its file is over at once.
    pub fn end(self) -> Result<u64, String> {
        if self.order.wanted().is_err() && !self.order.writes.load(Ordering::SeqCst) {
            return Err(STOPPED.into());
        }
        self.thread.join().unwrap_or_else(|_| Err("internal error".into()))
    }
}

/// Under a name nobody else has.
fn begin(part: &Path) -> Result<fs::File, String> {
    let new = fs::OpenOptions::new().write(true).create_new(true).open(part);
    new.map_err(|e| said(&e))
}

/// Give the finished file its name.
fn place(part: &Path, file: &Path, over: bool) -> std::io::Result<()> {
    if over {
        if let Some(old) = fs::symlink_metadata(file).ok().filter(|old| old.is_file()) {
            // Not every file system has them.
            let _ = fs::set_permissions(part, old.permissions());
        }
        return fs::rename(part, file);
    }
    // Neither of these takes the place of a file that came in the meantime.
    #[cfg(target_os = "linux")]
    if renamed(part, file)? {
        return Ok(());
    }
    match fs::hard_link(part, file) {
        // The file is there, whatever becomes of the other name.
        Ok(()) => {
            let _ = fs::remove_file(part);
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists || fs::symlink_metadata(file).is_ok() => {
            Err(ErrorKind::AlreadyExists.into())
        }
        // Not every file system has second names.
        Err(_) => claimed(part, file),
    }
}

/// Take the name with an empty file, which fails when there is one, and fill
/// that. Whatever comes to the name later belongs to somebody else.
fn claimed(part: &Path, file: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let mut out = fs::OpenOptions::new().write(true).create_new(true).open(file)?;
    let filled = fs::File::open(part).and_then(|mut part| {
        std::io::copy(&mut part, &mut out)?;
        out.sync_all()
    });
    let own = |other: fs::Metadata| {
        out.metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == (other.dev(), other.ino()))
    };
    let own = fs::symlink_metadata(file).is_ok_and(own);
    // Some file systems let nobody remove an open file.
    drop(out);
    if filled.is_err() && own {
        let _ = fs::remove_file(file);
    }
    filled.map(|()| drop(fs::remove_file(part)))
}

/// Rename unless there is a file of that name. False where the file system has
/// no such thing.
#[cfg(target_os = "linux")]
fn renamed(part: &Path, file: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt as _;
    let name = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes());
    let (part, file) = (name(part)?, name(file)?);
    let here = libc::AT_FDCWD;
    // SAFETY: both names are NUL-terminated and live through the call.
    let done = unsafe { libc::renameat2(here, part.as_ptr(), here, file.as_ptr(), libc::RENAME_NOREPLACE) };
    if done == 0 {
        return Ok(true);
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP) => Ok(false),
        _ => Err(e),
    }
}

/// What the system said, without its number.
fn said(e: &std::io::Error) -> String {
    if e.kind() == ErrorKind::AlreadyExists {
        return "a file of that name is there by now".into();
    }
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or_default().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_disk_is_said_before_the_way_to_it() {
        let said = format!("/a/long/way/pic{SILENT}");
        for (room, ascii, shown) in [
            (40, false, "/a/long/way/pic does not answer"),
            (22, false, "…y/pic does not answer"),
            (17, false, "… does not answer"),
            (19, true, "... does not answer"),
        ] {
            assert_eq!(fit_said(&said, room, ascii), shown);
        }
        assert_eq!(fit_said("no folder /a/long/way", 12, false), "no folder /…");
    }

    #[test]
    fn a_picture_is_named_after_the_film_and_the_time() {
        let to = |typed: &str| target(Kind::Picture, typed, "A/B: part 1", &[754.5], false, (40, false));
        assert_eq!(to(""), Ok("A-B: part 1-00.12.34.500.png".into()));
        assert_eq!(to("/tmp"), Ok("/tmp/A-B: part 1-00.12.34.500.png".into()));
        assert_eq!(to("kinetty-none"), Ok("kinetty-none.png".into()));
        assert_eq!(to("scene 1.5"), Ok("scene 1.5.png".into()));
        assert_eq!(to("/tmp/kinetty-none.PNG"), Ok("/tmp/kinetty-none.PNG".into()));
        assert!(to("~").unwrap().ends_with("A-B: part 1-00.12.34.500.png"));
        assert_eq!(to("x.jpg"), Err("kinetty writes only PNG".into()));
        assert_eq!(to("/no/such/x"), Err("no folder /no/such".into()));
        assert_eq!(
            target(Kind::Picture, "", &"é".repeat(300), &[0.0], false, (40, false))
                .unwrap()
                .as_os_str()
                .len(),
            217
        );
        assert_eq!(
            target(Kind::Picture, "", "...", &[0.0], false, (40, false)),
            Ok("picture-00.00.00.000.png".into())
        );
        let clip = |typed: &str| target(Kind::Clip, typed, "film", &[208.75, 214.417], false, (40, false));
        assert_eq!(clip(""), Ok("film-00.03.28.750-00.03.34.417.mp4".into()));
        assert_eq!(clip("kinetty-none"), Ok("kinetty-none.mp4".into()));
        assert_eq!(clip("x.webm"), Err("kinetty writes only MP4".into()));
    }

    #[test]
    fn every_message_names_a_file_alike() {
        assert_eq!(shown(Path::new("/usr/share/../lib/x.png"), 40, false), "/usr/lib/x.png");
        assert_eq!(shown(Path::new("/tmp/x.png"), 40, false), "/tmp/x.png");
        assert!(shown(Path::new("x.png"), 400, false).ends_with("/x.png"));
        let long = shown(&Path::new("/tmp").join("folder/".repeat(9)).join("x.png"), 40, false);
        assert!(long.starts_with('…') && long.ends_with("/folder/x.png"), "{long}");
    }

    #[test]
    fn a_name_that_is_taken_stays_whatever_the_file_system_can_do() {
        let dir = std::env::temp_dir().join(format!("kinetty-taken-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (part, file) = (dir.join("part"), dir.join("file"));
        for put in [claimed, |part: &Path, file: &Path| place(part, file, false)] {
            fs::write(&part, "new").unwrap();
            fs::write(&file, "old").unwrap();
            assert_eq!(put(&part, &file).unwrap_err().kind(), ErrorKind::AlreadyExists);
            assert_eq!(fs::read_to_string(&file).unwrap(), "old");
            fs::remove_file(&file).unwrap();
            put(&part, &file).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), "new");
            assert!(!part.exists());
            // No empty file stays when there is nothing to put there.
            fs::remove_file(&file).unwrap();
            assert!(put(&part, &file).is_err() && !file.exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_picture_given_up_is_not_waited_for() {
        let (_keep, picture) = std::sync::mpsc::channel();
        let file = std::env::temp_dir().join("kinetty-never.png");
        let saving = Saving::picture(file, "never".into(), false, 1, picture, || {}).unwrap();
        assert!(saving.give_up());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(saving.end()));
        let ended = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(ended, Ok(Err(STOPPED.into())));
    }

    #[test]
    fn a_picture_takes_the_place_of_a_file_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("kinetty-place-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (file, link) = (dir.join("shot.png"), dir.join("link.png"));
        let save = |to: &Path, over: bool, picture: Result<Vec<u8>, String>, give_up: bool| {
            let (tx, rx) = std::sync::mpsc::channel();
            let saving = Saving::picture(to.into(), "shot".into(), over, 1, rx, || {}).unwrap();
            if give_up {
                saving.give_up();
            }
            tx.send(picture).unwrap();
            saving.end()
        };
        let grey = || Ok(vec![9; 4]);
        let size = save(&file, false, grey(), false).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().len(), size);
        // Once it is there, nobody can stop it any more.
        let (tx, rx) = std::sync::mpsc::channel();
        let there = Saving::picture(file.clone(), "shot".into(), true, 1, rx, || {}).unwrap();
        tx.send(grey()).unwrap();
        while !there.done() {
            std::thread::yield_now();
        }
        assert!(!there.give_up() && !there.given_up());
        assert_eq!(there.end(), Ok(size));
        // It came after the question whether it is there.
        fs::write(&file, "mine").unwrap();
        assert_eq!(
            save(&file, false, grey(), false),
            Err("a file of that name is there by now".into())
        );
        assert_eq!(
            save(&file, true, Err("no picture".into()), false),
            Err("no picture".into())
        );
        assert!(save(&file, true, grey(), true).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"mine");
        // A link goes, and what it led to stays.
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(save(&link, false, grey(), false).is_err());
        save(&link, true, grey(), false).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_file());
        assert_eq!(fs::read(&file).unwrap(), b"mine");
        // The new picture has the rights of the old one.
        fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o604)).unwrap();
        save(&file, true, grey(), false).unwrap();
        assert!(fs::read(&file).unwrap().starts_with(b"\x89PNG"));
        let mode = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&file).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o604);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "something was left behind");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_is_replaced_only_when_asked() {
        let file = std::env::temp_dir().join(format!("kinetty-save-{}.png", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let typed = file.to_str().unwrap();
        assert!(
            target(Kind::Picture, typed, "", &[0.0], false, (40, false))
                .unwrap_err()
                .contains("w! replaces it")
        );
        assert_eq!(
            target(Kind::Picture, typed, "", &[0.0], true, (40, false)),
            Ok(file.clone())
        );
        std::fs::remove_file(&file).unwrap();
        // One that leads nowhere is there all the same.
        std::os::unix::fs::symlink("/no/such/picture", typed).unwrap();
        assert!(
            target(Kind::Picture, typed, "", &[0.0], false, (40, false))
                .unwrap_err()
                .contains("w! replaces it")
        );
        assert_eq!(
            target(Kind::Picture, typed, "", &[0.0], true, (40, false)),
            Ok(file.clone())
        );
        std::fs::remove_file(typed).unwrap();
        assert!(target(Kind::Picture, "/dev/null.png/..", "", &[0.0], true, (40, false)).is_err());
        // Nor does one with the name of a picture lead into another folder.
        std::os::unix::fs::symlink("/tmp", typed).unwrap();
        for over in [false, true] {
            assert!(
                target(Kind::Picture, typed, "film", &[0.0], over, (40, false))
                    .unwrap_err()
                    .contains("leads to a folder")
            );
        }
        std::fs::remove_file(typed).unwrap();
    }
}
