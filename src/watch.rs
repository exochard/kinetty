//! Standalone local playback. Caller sessions never construct a store.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crate::opening::{self, Origin, Rules};
use crate::text::{from_bytes, to_path};
use crate::{mpv::Mpv, playlist, session::write_json};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
pub struct Bookmark {
    /// None once the film was seen to its end.
    pub position: Option<f64>,
    pub marks: BTreeMap<char, f64>,
    /// Missing in a record from before there was a list of recent films.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    film: Option<Film>,
}

/// What a record says about its film, for the list of recent ones.
#[derive(Clone, Serialize, Deserialize)]
pub struct Film {
    /// From the root, once it is in a record.
    pub path: String,
    pub title: String,
    pub duration: Option<f64>,
    /// Somebody typed its name. One out of a list or a folder may reach less far.
    #[serde(default)]
    pub typed: bool,
}

pub struct Recent {
    pub film: Film,
    /// Its disk did not answer, so it may be there or not.
    pub silent: bool,
    /// None once it was seen to its end.
    pub position: Option<f64>,
    pub when: SystemTime,
}

/// How a film was left.
pub enum Left {
    Seen,
    /// Before the first picture nobody knows where.
    At(Option<f64>),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Queue {
    pub files: Vec<String>,
    pub index: usize,
    /// Those of the files somebody typed. The others may reach less far.
    #[serde(default)]
    typed: Vec<String>,
}

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    active: Option<(PathBuf, Film)>,
    /// Where the open file was left the last time.
    left: Option<f64>,
    queue: Option<Queue>,
}

fn local(path: &str) -> bool {
    path != "-" && !path.contains("://") && to_path(path).is_file()
}

fn absolute(path: &str) -> Option<String> {
    let path = std::path::absolute(to_path(path)).ok()?;
    Some(from_bytes(path.as_os_str().as_bytes()))
}

/// The name of a file's record. A replaced file at the same path should not
/// inherit the previous cut's clock. The device number stays out: btrfs hands
/// out another at each mount.
fn record(path: &str) -> io::Result<String> {
    let m = fs::metadata(to_path(path))?;
    Ok(format!("{}-{}-{}-{}.json", m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

fn directory() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/state"))
        })?;
    Some(base.join("kinetty"))
}

impl Queue {
    /// The files that came out of a list or a folder.
    pub fn listed(&self) -> HashSet<String> {
        let listed = self.files.iter().filter(|f| !self.typed.contains(f));
        listed.cloned().collect()
    }

    fn available(self) -> Option<Self> {
        if self.index >= self.files.len() {
            return None;
        }
        let mut files = Vec::new();
        let mut index = 0;
        for (i, path) in self.files.into_iter().enumerate() {
            if to_path(&path).is_absolute() && local(&path) {
                if i < self.index {
                    index += 1;
                }
                files.push(path);
            }
        }
        if files.is_empty() {
            return None;
        }
        Some(Self {
            index: index.min(files.len() - 1),
            files,
            typed: self.typed,
        })
    }
}

pub fn resume() -> anyhow::Result<Queue> {
    let dir = directory().ok_or_else(|| anyhow::anyhow!("No local state directory"))?;
    let data = fs::read(dir.join("queue.json")).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            anyhow::anyhow!("No saved playlist. Play a local file first.")
        } else {
            e.into()
        }
    })?;
    serde_json::from_slice::<Queue>(&data)?
        .available()
        .ok_or_else(|| anyhow::anyhow!("No files left in the saved playlist"))
}

/// How long the disks of the films may take to answer.
const ANSWER: Duration = Duration::from_millis(500);

/// The films played before, the latest first, as their records have them. No
/// film is looked at, so none on a disk that is gone holds anybody up; one may
/// have been moved since.
pub fn recorded() -> io::Result<Vec<Recent>> {
    let mut seen = HashSet::new();
    let mut films = records()?;
    films.retain(|(_, film)| seen.insert(film.film.path.clone()));
    Ok(films.into_iter().map(|(_, film)| film).collect())
}

/// Those that are still there. A disk that does not answer in time keeps its
/// films in the list, marked.
pub fn recent() -> io::Result<Vec<Recent>> {
    let films = records()?;
    // Another film may lie at that path by now.
    let there = |(name, path): &(String, String)| record(path).is_ok_and(|now| now == *name);
    let asked = films
        .iter()
        .map(|(name, f)| (name.clone(), f.film.path.clone()))
        .collect();
    let answers = ask(asked, &mounts(), ANSWER, there);
    let mut out: Vec<Recent> = Vec::new();
    for ((_, mut film), answer) in films.into_iter().zip(answers) {
        film.silent = answer.is_none();
        if answer != Some(false) && !(film.silent && out.iter().any(|f| f.film.path == film.film.path)) {
            out.push(film);
        }
    }
    Ok(out)
}

/// Every record with a film in it, the latest first, with its name.
fn records() -> io::Result<Vec<(String, Recent)>> {
    let entries = match directory().map(fs::read_dir) {
        Some(Ok(entries)) => entries,
        Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => return Ok(Vec::new()),
    };
    let read = |entry: fs::DirEntry| {
        let name = entry.file_name().into_string().ok()?;
        // Anything else in there may be a pipe nobody writes into.
        if !name.ends_with(".json") || !entry.file_type().ok()?.is_file() {
            return None;
        }
        let when = entry.metadata().and_then(|m| m.modified()).ok()?;
        let saved: Bookmark = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
        let film = saved.film.filter(|f| to_path(&f.path).is_absolute())?;
        let position = saved.position;
        let silent = false;
        Some((
            name,
            Recent {
                film,
                position,
                when,
                silent,
            },
        ))
    };
    let mut films: Vec<_> = entries.flatten().filter_map(read).collect();
    films.sort_by_key(|(_, film)| std::cmp::Reverse(film.when));
    Ok(films)
}

/// Where file systems begin, the longest path first. Read without a look at
/// any of them.
fn mounts() -> Vec<PathBuf> {
    let table = fs::read("/proc/self/mountinfo").unwrap_or_default();
    let unescaped = |field: &[u8]| {
        let mut out = Vec::new();
        let mut rest = field;
        while let Some((&byte, tail)) = rest.split_first() {
            let octal = tail
                .get(..3)
                .and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
            match octal.filter(|_| byte == b'\\') {
                Some(byte) => {
                    out.push(byte);
                    rest = &tail[3..];
                }
                None => {
                    out.push(byte);
                    rest = tail;
                }
            }
        }
        PathBuf::from(std::ffi::OsString::from_vec(out))
    };
    let lines = table.split(|b| *b == b'\n');
    let mut mounts: Vec<PathBuf> = lines
        .filter_map(|line| line.split(|b| *b == b' ').nth(4))
        .map(unescaped)
        .collect();
    mounts.sort_by_key(|path| std::cmp::Reverse(path.as_os_str().len()));
    mounts
}

/// Ask about every film, each file system on a thread of its own: one that is
/// gone holds whoever asks for good. None for what was not answered in time.
fn ask(
    films: Vec<(String, String)>,
    mounts: &[PathBuf],
    limit: Duration,
    there: impl Fn(&(String, String)) -> bool + Copy + Send + 'static,
) -> Vec<Option<bool>> {
    let mut answers = vec![None; films.len()];
    let mut by_mount: HashMap<Option<&PathBuf>, Vec<_>> = HashMap::new();
    for (i, film) in films.into_iter().enumerate() {
        let path = to_path(&film.1);
        let mount = mounts.iter().find(|mount| path.starts_with(mount));
        by_mount.entry(mount).or_default().push((i, film));
    }
    let (tx, answered) = std::sync::mpsc::channel();
    for films in by_mount.into_values() {
        let tx = tx.clone();
        let asks = move || {
            for (i, film) in films {
                if tx.send((i, there(&film))).is_err() {
                    return;
                }
            }
        };
        let _ = std::thread::Builder::new().name("history".into()).spawn(asks);
    }
    drop(tx);
    let end = Instant::now() + limit;
    while let Ok((i, answer)) = answered.recv_timeout(end.saturating_duration_since(Instant::now())) {
        answers[i] = Some(answer);
    }
    answers
}

impl Store {
    pub fn new() -> Option<Self> {
        Some(Self {
            dir: directory()?,
            active: None,
            left: None,
            queue: None,
        })
    }

    fn prepare(&self) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)
    }

    pub fn open(&mut self, film: Film) -> io::Result<Bookmark> {
        self.active = None;
        self.left = None;
        let Some((key, saved)) = self.read(&film.path)? else {
            return Ok(Bookmark::default());
        };
        let path = absolute(&film.path).unwrap_or_default();
        self.active = Some((key, Film { path, ..film }));
        self.left = saved.position;
        Ok(saved)
    }

    /// Some files tell how long they are only while they play.
    pub fn lasts(&mut self, duration: f64) {
        if let Some((_, film)) = &mut self.active {
            film.duration = Some(duration);
        }
    }

    pub fn marks(&self, path: &str) -> io::Result<BTreeMap<char, f64>> {
        Ok(self.read(path)?.map(|(_, saved)| saved.marks).unwrap_or_default())
    }

    /// Where a file was left, read before it opens.
    pub fn position(&self, path: &str) -> Option<f64> {
        self.read(path).ok()??.1.position
    }

    fn read(&self, path: &str) -> io::Result<Option<(PathBuf, Bookmark)>> {
        if !local(path) {
            return Ok(None);
        }
        let name = record(path)?;
        let key = self.dir.join(&name);
        let found = if key.exists() { None } else { self.with_device(&name) };
        let mut saved = match fs::read(found.as_ref().unwrap_or(&key)) {
            Ok(raw) => serde_json::from_slice::<Bookmark>(&raw)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Bookmark::default(),
            Err(e) => return Err(e),
        };
        saved.position = saved.position.filter(|v| *v > 0.0);
        saved.marks.retain(|c, v| c.is_ascii_lowercase() && *v >= 0.0);
        Ok(Some((key, saved)))
    }

    /// A record from before, whose name began with the device number.
    fn with_device(&self, name: &str) -> Option<PathBuf> {
        let tail = format!("-{name}");
        let old = |path: &PathBuf| {
            let file = path.file_name().and_then(|f| f.to_str());
            file.and_then(|f| f.strip_suffix(&tail))
                .is_some_and(|dev| dev.bytes().all(|b| b.is_ascii_digit()))
        };
        // Each mount may have left one; the latest counts.
        let saved = |path: &PathBuf| fs::metadata(path).and_then(|m| m.modified()).ok();
        let records = fs::read_dir(&self.dir).ok()?.flatten().map(|e| e.path());
        records.filter(old).max_by_key(saved)
    }

    /// Save how the file was left. `opened` holds the marks read at the
    /// start and `changed` those set since; another window may have saved
    /// marks of its own in between.
    pub fn finish(
        &mut self,
        left: Left,
        opened: &BTreeMap<char, f64>,
        changed: &BTreeMap<char, f64>,
    ) -> io::Result<()> {
        let Some((key, film)) = self.active.take() else {
            return Ok(());
        };
        let position = match left {
            Left::Seen => None,
            Left::At(time) => Some(time.or(self.left).unwrap_or(0.0)),
        };
        self.prepare()?;
        let saved = fs::read(&key).ok();
        let saved = saved.and_then(|raw| serde_json::from_slice::<Bookmark>(&raw).ok());
        let mut marks = saved.map_or_else(|| opened.clone(), |b| b.marks);
        marks.extend(changed);
        let film = Some(film);
        write_json(&key, &Bookmark { position, marks, film })
    }

    pub fn snapshot(&mut self, engine: &Mpv, rules: &Rules) {
        self.queue = (|| {
            let index = playlist::position(engine).unwrap_or_default();
            let keep = |s: &String| absolute(s).filter(|_| local(s));
            let names = playlist::filenames(engine)?;
            // mpv opens nothing on this machine for a list a server keeps, and
            // would not know the next time where the name came from.
            let served = |i: usize| {
                let list = engine.property(&format!("playlist/{i}/playlist-path"));
                list.is_some_and(|list| opening::network(&list))
            };
            let kept = names.iter().enumerate().map(|(i, s)| keep(s).filter(|_| !served(i)));
            let kept: Vec<Option<String>> = kept.collect();
            let typed = |i: &usize| rules.origin(engine, &i.to_string(), &names[*i]) == Origin::Typed;
            // A file that is there twice counts as what may do less.
            let (typed, listed): (Vec<usize>, Vec<usize>) = (0..names.len()).partition(typed);
            let named = |of: Vec<usize>| of.into_iter().filter_map(|i| kept[i].clone()).collect::<HashSet<_>>();
            let typed = named(typed).difference(&named(listed)).cloned().collect();
            // A stream or a deleted file leaves the list; the rest stays.
            kept.get(index)?.as_ref()?;
            let index = kept[..index].iter().flatten().count();
            Some(Queue {
                files: kept.into_iter().flatten().collect(),
                index,
                typed,
            })
        })();
    }

    pub fn save_queue(&self) -> io::Result<()> {
        if let Some(q) = &self.queue {
            self.prepare()?;
            write_json(&self.dir.join("queue.json"), q)?;
        }
        Ok(())
    }
}

#[test]
fn missing_entries_preserve_the_selected_item_or_advance() {
    let path = std::env::current_exe().unwrap().to_str().unwrap().to_owned();
    for index in [1, 2] {
        let q = Queue {
            files: vec![path.clone(), "-".into(), path.clone()],
            index,
            typed: vec![],
        };
        let filtered = q.available().unwrap();
        assert_eq!(filtered.files.len(), 2);
        assert_eq!(filtered.index, 1);
    }
}

#[test]
fn a_queue_remembers_what_was_typed_and_an_older_one_counts_as_listed() {
    let old: Queue = serde_json::from_str(r#"{"files":["/a","/b"],"index":0}"#).unwrap();
    assert_eq!(old.listed().len(), 2);
    let new: Queue = serde_json::from_str(r#"{"files":["/a","/b"],"index":0,"typed":["/b"]}"#).unwrap();
    assert_eq!(new.listed(), HashSet::from(["/a".to_owned()]));
}

#[test]
fn records_survive_a_new_device_number_and_another_window() {
    let dir = std::env::temp_dir().join(format!("kinetty-watch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let film = dir.join("film.mkv");
    fs::write(&film, "x").unwrap();
    let path = film.to_str().unwrap();
    let store = || Store {
        dir: dir.clone(),
        active: None,
        left: None,
        queue: None,
    };
    let marks = |c, t| BTreeMap::from([(c, t)]);
    let m = fs::metadata(&film).unwrap();
    let old = format!("999-{}-{}-{}-{}.json", m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    fs::write(dir.join(old), r#"{"position":12.0,"marks":{"a":3.0}}"#).unwrap();
    let stale = format!("998-{}-{}-{}-{}.json", m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    fs::write(dir.join(&stale), r#"{"position":4.0,"marks":{}}"#).unwrap();
    let day = std::time::Duration::from_secs(86400);
    let earlier = fs::File::options().write(true).open(dir.join(&stale)).unwrap();
    earlier.set_modified(m.modified().unwrap() - day).unwrap();
    assert_eq!(store().position(path), Some(12.0));
    let (mut one, mut two) = (store(), store());
    let film = || Film {
        path: path.into(),
        title: String::new(),
        duration: None,
        typed: true,
    };
    let opened = one.open(film()).unwrap().marks;
    two.open(film()).unwrap();
    one.finish(Left::At(Some(20.0)), &opened, &marks('b', 5.0)).unwrap();
    two.finish(Left::At(Some(30.0)), &opened, &marks('c', 7.0)).unwrap();
    let last = store().open(film()).unwrap();
    assert_eq!(last.position, Some(30.0));
    // One that ends before its first picture stays where it was, and is not
    // seen when it was never begun.
    let mut third = store();
    third.open(film()).unwrap();
    third.finish(Left::At(None), &opened, &marks('d', 9.0)).unwrap();
    assert_eq!(store().position(path), Some(30.0));
    let other = dir.join("other.mkv");
    fs::write(&other, "other").unwrap();
    let new = Film {
        path: other.to_str().unwrap().into(),
        ..film()
    };
    third.open(new).unwrap();
    third
        .finish(Left::At(None), &BTreeMap::new(), &BTreeMap::new())
        .unwrap();
    let raw = fs::read(dir.join(record(other.to_str().unwrap()).unwrap())).unwrap();
    assert_eq!(serde_json::from_slice::<Bookmark>(&raw).unwrap().position, Some(0.0));
    assert_eq!(last.marks, BTreeMap::from([('a', 3.0), ('b', 5.0), ('c', 7.0)]));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_disk_that_does_not_answer_holds_up_no_other() {
    let points = ["/net/gone", "/net", "/"].map(PathBuf::from);
    let film = |path: &str| (String::new(), path.to_owned());
    let films = ["/net/gone/a", "/films/b", "/net/gone/c", "/net/d"].map(film).to_vec();
    let start = Instant::now();
    let answers = ask(films, &points, Duration::from_millis(300), |(_, path)| {
        if path.starts_with("/net/gone") {
            std::thread::sleep(Duration::from_secs(60));
        }
        path != "/net/d"
    });
    assert_eq!(answers, [None, Some(true), None, Some(false)]);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(mounts().contains(&PathBuf::from("/")));
}
