//! Standalone local playback. Caller sessions never construct a store.
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;

use crate::opening::{self, Origin, Rules};
use crate::text::{from_bytes, to_path};
use crate::{mpv::Mpv, playlist, session::write_json};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
pub struct Bookmark {
    pub position: Option<f64>,
    pub marks: BTreeMap<char, f64>,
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
    active: Option<PathBuf>,
    /// Where the open file was left the last time.
    pub left: Option<f64>,
    queue: Option<Queue>,
}

fn local(path: &str) -> bool {
    path != "-" && !path.contains("://") && to_path(path).is_file()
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

    pub fn open(&mut self, path: &str) -> io::Result<Bookmark> {
        self.active = None;
        self.left = None;
        let Some((key, saved)) = self.read(path)? else {
            return Ok(Bookmark::default());
        };
        self.active = Some(key);
        self.left = saved.position;
        Ok(saved)
    }

    /// Where a file was left, read before it opens.
    pub fn position(&self, path: &str) -> Option<f64> {
        self.read(path).ok()??.1.position
    }

    fn read(&self, path: &str) -> io::Result<Option<(PathBuf, Bookmark)>> {
        if !local(path) {
            return Ok(None);
        }
        let m = fs::metadata(to_path(path))?;
        // A replaced file at the same path should not inherit the previous cut's clock.
        // The device number stays out: btrfs hands out another at each mount.
        let name = format!("{}-{}-{}-{}.json", m.ino(), m.len(), m.mtime(), m.mtime_nsec());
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

    /// Save where the file was left. `opened` holds the marks read at the
    /// start and `changed` those set since; another window may have saved
    /// marks of its own in between.
    pub fn finish(
        &mut self,
        position: Option<f64>,
        opened: &BTreeMap<char, f64>,
        changed: &BTreeMap<char, f64>,
    ) -> io::Result<()> {
        let Some(key) = self.active.take() else { return Ok(()) };
        self.prepare()?;
        let saved = fs::read(&key).ok();
        let saved = saved.and_then(|raw| serde_json::from_slice::<Bookmark>(&raw).ok());
        let mut marks = saved.map_or_else(|| opened.clone(), |b| b.marks);
        marks.extend(changed);
        write_json(&key, &Bookmark { position, marks })
    }

    pub fn snapshot(&mut self, engine: &Mpv, rules: &Rules) {
        self.queue = (|| {
            let index = playlist::position(engine).unwrap_or_default();
            let keep = |s: &String| {
                let path = std::path::absolute(to_path(s)).ok().filter(|_| local(s))?;
                Some(from_bytes(path.as_os_str().as_bytes()))
            };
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
            let typed = (0..names.len()).filter(typed).filter_map(|i| kept[i].clone()).collect();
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
    let opened = one.open(path).unwrap().marks;
    two.open(path).unwrap();
    one.finish(Some(20.0), &opened, &marks('b', 5.0)).unwrap();
    two.finish(Some(30.0), &opened, &marks('c', 7.0)).unwrap();
    let last = store().open(path).unwrap();
    assert_eq!(last.position, Some(30.0));
    assert_eq!(last.marks, BTreeMap::from([('a', 3.0), ('b', 5.0), ('c', 7.0)]));
    fs::remove_dir_all(dir).unwrap();
}
