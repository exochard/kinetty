//! Standalone local playback. Caller sessions never construct a store.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use crate::{mpv::Mpv, playlist, session::write_json};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
pub struct Bookmark {
    pub position: Option<f64>,
    pub marks: BTreeMap<char, f64>,
}

#[derive(Serialize, Deserialize)]
pub struct Queue {
    pub files: Vec<String>,
    pub index: usize,
}

pub struct Store {
    dir: PathBuf,
    active: Option<PathBuf>,
    queue: Option<Queue>,
}

fn local(path: &str) -> bool {
    path != "-" && !path.contains("://") && Path::new(path).is_file()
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
    fn available(self) -> Option<Self> {
        if self.index >= self.files.len() {
            return None;
        }
        let mut files = Vec::new();
        let mut index = 0;
        for (i, path) in self.files.into_iter().enumerate() {
            if Path::new(&path).is_absolute() && local(&path) {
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
            queue: None,
        })
    }

    fn prepare(&self) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)
    }

    pub fn open(&mut self, path: &str) -> io::Result<Bookmark> {
        self.active = None;
        let Some((key, saved)) = self.read(path)? else {
            return Ok(Bookmark::default());
        };
        self.active = Some(key);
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
        let m = fs::metadata(path)?;
        // A replaced file at the same path should not inherit the previous cut's clock.
        let key = self.dir.join(format!(
            "{}-{}-{}-{}-{}.json",
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        ));
        let mut saved = match fs::read(&key) {
            Ok(raw) => serde_json::from_slice::<Bookmark>(&raw)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Bookmark::default(),
            Err(e) => return Err(e),
        };
        saved.position = saved.position.filter(|v| *v > 0.0);
        saved.marks.retain(|c, v| c.is_ascii_lowercase() && *v >= 0.0);
        Ok(Some((key, saved)))
    }

    pub fn finish(&mut self, position: Option<f64>, marks: &BTreeMap<char, f64>) -> io::Result<()> {
        let Some(key) = self.active.take() else { return Ok(()) };
        self.prepare()?;
        write_json(
            &key,
            &Bookmark {
                position,
                marks: marks.clone(),
            },
        )
    }

    pub fn snapshot(&mut self, engine: &Mpv) {
        self.queue = (|| {
            let index = playlist::position(engine).unwrap_or_default();
            let files = playlist::filenames(engine)?
                .into_iter()
                .map(|s| {
                    if !local(&s) {
                        return None;
                    }
                    std::path::absolute(s).ok()?.into_os_string().into_string().ok()
                })
                .collect::<Option<Vec<_>>>()?;
            (index < files.len()).then_some(Queue { files, index })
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
        };
        let filtered = q.available().unwrap();
        assert_eq!(filtered.files.len(), 2);
        assert_eq!(filtered.index, 1);
    }
}
