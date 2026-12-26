//! mpv owns the live playlist, including entries expanded from directories
//! and playlist files. Keep only display names and stable IDs in the menu.
use crate::mpv::Mpv;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: i64,
    /// Its file, or the site it comes from.
    pub label: String,
    /// From the list, or from the file once it has been open.
    pub title: Option<String>,
}

#[derive(Deserialize)]
struct Entry {
    id: i64,
    filename: String,
    title: Option<String>,
}

fn label(path: &str) -> String {
    if path == "-" {
        return "Standard input".into();
    }
    crate::text::address_name(path)
}

fn entries(engine: &Mpv) -> Result<Vec<Entry>, &'static str> {
    let list = engine.property("playlist").ok_or("Playlist unavailable")?;
    let entries: Vec<Entry> = serde_json::from_str(&list).map_err(|_| "Cannot read playlist")?;
    if entries.is_empty() {
        return Err("Playlist is empty");
    }
    Ok(entries)
}

pub fn filenames(engine: &Mpv) -> Option<Vec<String>> {
    Some(entries(engine).ok()?.into_iter().map(|e| e.filename).collect())
}

pub fn read(engine: &Mpv) -> Result<Vec<Item>, &'static str> {
    Ok(entries(engine)?
        .into_iter()
        .map(|e| Item {
            id: e.id,
            label: label(&e.filename),
            title: e.title.map(|t| crate::text::media_name(&t, &e.filename)),
        })
        .collect())
}

pub fn index(number: &str, count: usize) -> Result<usize, &'static str> {
    number
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .filter(|&i| i < count)
        .ok_or("no such playlist item")
}

pub enum Edit {
    Up,
    Down,
    Remove,
    Play,
}

pub fn position(engine: &Mpv) -> Option<usize> {
    engine.property("playlist-pos")?.parse().ok()
}

/// The id of the item that is open or opening.
pub fn playing(engine: &Mpv) -> Option<i64> {
    let at = engine.property("playlist-playing-pos")?;
    engine.property(&format!("playlist/{at}/id"))?.parse().ok()
}

pub fn apply(engine: &Mpv, shown: &[Item], index: usize, edit: Edit) -> Result<usize, &'static str> {
    let current = read(engine)?;
    if !current.iter().map(|i| i.id).eq(shown.iter().map(|i| i.id)) || index >= current.len() {
        return Err("Playlist changed · reopen with :ls");
    }
    // mpv inserts before the target, so moving either way swaps neighbours
    // by moving the later item up.
    let send = |args: &[&str]| engine.command(args).map_err(|_| "Playlist command failed");
    match edit {
        Edit::Play => {
            play(engine, index)?;
            Ok(index)
        }
        Edit::Remove => {
            let playing = position(engine);
            if playing.is_none_or(|p| p == index) || current.len() == 1 {
                return Err("Keep the playing item · switch first");
            }
            send(&["playlist-remove", &index.to_string()])?;
            Ok(index.min(current.len() - 2))
        }
        Edit::Up | Edit::Down => {
            let to = if matches!(edit, Edit::Up) {
                index.saturating_sub(1)
            } else {
                (index + 1).min(current.len() - 1)
            };
            if to != index {
                send(&["playlist-move", &index.max(to).to_string(), &index.min(to).to_string()])?;
            }
            Ok(to)
        }
    }
}

pub fn play(engine: &Mpv, index: usize) -> Result<(), &'static str> {
    if engine
        .property("playlist-count")
        .and_then(|v| v.parse::<usize>().ok())
        .is_none_or(|n| index >= n)
    {
        return Err("no such playlist item");
    }
    let pos = index.to_string();
    if position(engine) == Some(index) {
        return Ok(());
    }
    engine
        .command(&["playlist-play-index", &pos])
        .map_err(|_| "Cannot play this item")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playlist_labels_strip_paths_and_hide_signed_links() {
        assert_eq!(label("/films/first\npart.mkv"), "first part.mkv");
        assert_eq!(label("https://user:pass@example.org/title?token=secret"), "example.org");
    }
}
