//! Pictures saved with `:w`: where one goes, and the way there.

use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::png;
use crate::text::{clean, clock_name, fit_end, from_home, to_path};

const CLOSED: &str = "the player was closed";

/// The file to write. No name, or a folder, gets a name from the film and the
/// time. `over` allows a file that is already there.
pub fn target(typed: &str, film: &str, time: f64, over: bool, room: usize) -> Result<PathBuf, String> {
    let shown = |path: &Path| shown(path, room);
    let path = match typed
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    {
        Some(rest) => {
            let home = PathBuf::from(std::env::var_os("HOME").ok_or("no home folder")?);
            home.join(to_path(rest.trim_start_matches('/')))
        }
        None => to_path(typed),
    };
    let picture = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if picture && path.is_symlink() && path.is_dir() {
        return Err(format!("{} leads to a folder", shown(&path)));
    }
    let path = if typed.is_empty() || typed.ends_with('/') || path.is_dir() {
        path.join(name(film, time))
    } else {
        named(path)?
    };
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(folder) = folder.filter(|f| !f.is_dir()) {
        return Err(format!("no folder {}", shown(folder)));
    }
    // A link may lead anywhere. It counts as the file, not as the way to one.
    match fs::symlink_metadata(&path) {
        Ok(found) if !found.is_file() && !found.is_symlink() => Err(format!("{} is not a file", shown(&path))),
        Ok(_) if !over => Err(format!("{} exists (:w! replaces it)", shown(&path))),
        _ => Ok(path),
    }
}

/// A file as every message names it: from the home folder on, without steps
/// back. Of a way longer than `room` it has the end.
pub fn shown(path: &Path, room: usize) -> String {
    let whole = std::path::absolute(path).unwrap_or(path.into());
    let back = |p: &Path| p.components().any(|c| c == Component::ParentDir);
    let straight = || Some(whole.parent()?.canonicalize().ok()?.join(whole.file_name()?));
    let whole = Some(&whole)
        .filter(|p| back(p))
        .and_then(|_| straight())
        .unwrap_or(whole);
    fit_end(&from_home(&whole), room, false)
}

/// PNG is the only format offered.
fn named(path: PathBuf) -> Result<PathBuf, String> {
    let ending = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ending.as_deref() {
        Some("png") => Ok(path),
        Some("jpg" | "jpeg" | "webp" | "avif" | "jxl" | "gif" | "bmp") => Err("kinetty writes only PNG".into()),
        // The dot belongs to the name.
        _ => {
            let mut path = path.into_os_string();
            path.push(".png");
            Ok(path.into())
        }
    }
}

fn name(film: &str, time: f64) -> String {
    // A file name holds 255 bytes on most systems.
    const LONGEST: usize = 200;
    let film = clean(film).replace('/', "-");
    let film = film.trim().trim_start_matches('.');
    let end = (0..=LONGEST.min(film.len())).rfind(|&i| film.is_char_boundary(i));
    let film = Some(&film[..end.unwrap_or(0)]).filter(|f| !f.is_empty());
    format!("{}-{}.png", film.unwrap_or("picture"), clock_name(time))
}

/// A picture on its way to its file. It is written beside it under a name of
/// its own, so whoever looks finds the whole picture or what was there before.
pub struct Saving {
    pub name: String,
    /// The whole way to the file, for the shell.
    pub whole: String,
    /// Left behind only by a process that ends in the middle.
    pub part: PathBuf,
    given_up: Arc<AtomicBool>,
    /// It has come to its file, unless it was given up before.
    writes: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    thread: JoinHandle<Result<u64, String>>,
}

impl Saving {
    /// `picture` brings opaque RGBA rows of `width` pixels. `wake` runs on the
    /// thread that writes, once [`Saving::end`] no longer waits.
    pub fn start(
        file: PathBuf,
        name: String,
        over: bool,
        width: u32,
        picture: Receiver<Result<Vec<u8>, String>>,
        wake: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let part = format!(".kinetty-{}-{}.part", std::process::id(), now.as_nanos());
        let part = file.with_file_name(part);
        let whole = shown(&file, usize::MAX);
        let [given_up, writes, done] = [(); 3].map(|()| Arc::new(AtomicBool::new(false)));
        let thread = {
            let (part, given_up, writes, done) = (part.clone(), given_up.clone(), writes.clone(), done.clone());
            std::thread::Builder::new().name("save".into()).spawn(move || {
                let wanted = || match given_up.load(Ordering::SeqCst) {
                    true => Err(CLOSED.to_owned()),
                    false => Ok(()),
                };
                let ready = || {
                    writes.store(true, Ordering::SeqCst);
                    wanted()
                };
                let saved = write(&picture, width, &part, ready, || {
                    wanted()?;
                    place(&part, &file, over).map_err(|e| said(&e))
                });
                done.store(true, Ordering::SeqCst);
                wake();
                saved
            })?
        };
        Ok(Self {
            name,
            whole,
            part,
            given_up,
            writes,
            done,
            thread,
        })
    }

    pub fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// Nobody waits for it any more. It may be there already.
    pub fn give_up(&self) {
        self.given_up.store(true, Ordering::SeqCst);
    }

    /// Wait for the end of it: how many bytes the file has, or why there is
    /// none. One given up before it came to its file is over at once.
    pub fn end(self) -> Result<u64, String> {
        if self.given_up.load(Ordering::SeqCst) && !self.writes.load(Ordering::SeqCst) {
            return Err(CLOSED.into());
        }
        self.thread.join().unwrap_or_else(|_| Err("internal error".into()))
    }
}

fn write(
    picture: &Receiver<Result<Vec<u8>, String>>,
    width: u32,
    part: &Path,
    ready: impl FnOnce() -> Result<(), String>,
    place: impl FnOnce() -> Result<(), String>,
) -> Result<u64, String> {
    let rgba = picture.recv().map_err(|_| CLOSED)??;
    let png = png::encode(&rgba, width, png::Margins::default(), png::SMALL);
    drop(rgba);
    ready()?;
    let new = fs::OpenOptions::new().write(true).create_new(true).open(part);
    let mut new = new.map_err(|e| said(&e))?;
    let saved = new.write_all(&png).map_err(|e| said(&e)).and_then(|()| place());
    if saved.is_err() {
        let _ = fs::remove_file(part);
    }
    saved.map(|()| png.len() as u64)
}

/// Give the finished file its name.
fn place(part: &Path, file: &Path, over: bool) -> std::io::Result<()> {
    if over {
        if let Some(old) = fs::symlink_metadata(file).ok().filter(|old| old.is_file()) {
            fs::set_permissions(part, old.permissions())?;
        }
        return fs::rename(part, file);
    }
    // Neither of these takes the place of a file that came in the meantime.
    #[cfg(target_os = "linux")]
    if renamed(part, file)? {
        return Ok(());
    }
    match fs::hard_link(part, file) {
        Ok(()) => fs::remove_file(part),
        Err(e) if e.kind() == ErrorKind::AlreadyExists || fs::symlink_metadata(file).is_ok() => {
            Err(ErrorKind::AlreadyExists.into())
        }
        // Not every file system has second names.
        Err(_) => fs::rename(part, file),
    }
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
    match e.kind() {
        ErrorKind::AlreadyExists => Err(e),
        _ => Ok(false),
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
    fn a_picture_is_named_after_the_film_and_the_time() {
        let to = |typed: &str| target(typed, "A/B: part 1", 754.5, false, 40);
        assert_eq!(to(""), Ok("A-B: part 1-00.12.34.500.png".into()));
        assert_eq!(to("/tmp"), Ok("/tmp/A-B: part 1-00.12.34.500.png".into()));
        assert_eq!(to("kinetty-none"), Ok("kinetty-none.png".into()));
        assert_eq!(to("scene 1.5"), Ok("scene 1.5.png".into()));
        assert_eq!(to("/tmp/kinetty-none.PNG"), Ok("/tmp/kinetty-none.PNG".into()));
        assert!(to("~").unwrap().ends_with("A-B: part 1-00.12.34.500.png"));
        assert_eq!(to("x.jpg"), Err("kinetty writes only PNG".into()));
        assert_eq!(to("/no/such/x"), Err("no folder /no/such".into()));
        assert_eq!(
            target("", &"é".repeat(300), 0.0, false, 40).unwrap().as_os_str().len(),
            217
        );
        assert_eq!(target("", "...", 0.0, false, 40), Ok("picture-00.00.00.000.png".into()));
    }

    #[test]
    fn every_message_names_a_file_alike() {
        assert_eq!(shown(Path::new("/usr/share/../lib/x.png"), 40), "/usr/lib/x.png");
        assert_eq!(shown(Path::new("/tmp/x.png"), 40), "/tmp/x.png");
        assert!(shown(Path::new("x.png"), 400).ends_with("/x.png"));
        let long = shown(&Path::new("/tmp").join("folder/".repeat(9)).join("x.png"), 40);
        assert!(long.starts_with('…') && long.ends_with("/folder/x.png"), "{long}");
    }

    #[test]
    fn a_picture_given_up_is_not_waited_for() {
        let (_keep, picture) = std::sync::mpsc::channel();
        let file = std::env::temp_dir().join("kinetty-never.png");
        let saving = Saving::start(file, "never".into(), false, 1, picture, || {}).unwrap();
        saving.give_up();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(saving.end()));
        let ended = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(ended, Ok(Err(CLOSED.into())));
    }

    #[test]
    fn a_picture_takes_the_place_of_a_file_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("kinetty-place-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (file, link) = (dir.join("shot.png"), dir.join("link.png"));
        let save = |to: &Path, over: bool, picture: Result<Vec<u8>, String>, give_up: bool| {
            let (tx, rx) = std::sync::mpsc::channel();
            let saving = Saving::start(to.into(), "shot".into(), over, 1, rx, || {}).unwrap();
            if give_up {
                saving.give_up();
            }
            tx.send(picture).unwrap();
            saving.end()
        };
        let grey = || Ok(vec![9; 4]);
        let size = save(&file, false, grey(), false).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().len(), size);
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
            target(typed, "", 0.0, false, 40)
                .unwrap_err()
                .contains("w! replaces it")
        );
        assert_eq!(target(typed, "", 0.0, true, 40), Ok(file.clone()));
        std::fs::remove_file(&file).unwrap();
        // One that leads nowhere is there all the same.
        std::os::unix::fs::symlink("/no/such/picture", typed).unwrap();
        assert!(
            target(typed, "", 0.0, false, 40)
                .unwrap_err()
                .contains("w! replaces it")
        );
        assert_eq!(target(typed, "", 0.0, true, 40), Ok(file.clone()));
        std::fs::remove_file(typed).unwrap();
        assert!(target("/dev/null.png/..", "", 0.0, true, 40).is_err());
        // Nor does one with the name of a picture lead into another folder.
        std::os::unix::fs::symlink("/tmp", typed).unwrap();
        for over in [false, true] {
            assert!(
                target(typed, "film", 0.0, over, 40)
                    .unwrap_err()
                    .contains("leads to a folder")
            );
        }
        std::fs::remove_file(typed).unwrap();
    }
}
