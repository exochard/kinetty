//! Where a picture saved with `:w` goes.

use std::path::{Path, PathBuf};

use crate::text::{clean, clock_name, to_path};

/// The file to write. No name, or a folder, gets a name from the film and the
/// time. `over` allows a file that is already there.
pub fn target(typed: &str, film: &str, time: f64, over: bool) -> Result<PathBuf, String> {
    let path = match typed.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").ok_or("no home folder")?).join(to_path(rest)),
        None => to_path(typed),
    };
    let path = if typed.is_empty() || typed.ends_with('/') || path.is_dir() {
        path.join(name(film, time))
    } else {
        named(path)?
    };
    let shown = |path: &Path| clean(&path.to_string_lossy());
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(folder) = folder.filter(|f| !f.is_dir()) {
        return Err(format!("no folder {}", shown(folder)));
    }
    match std::fs::metadata(&path) {
        Ok(found) if !found.is_file() => Err(format!("{} is not a file", shown(&path))),
        Ok(_) if !over => Err(format!("{} exists; w! replaces it", shown(&path))),
        _ => Ok(path),
    }
}

/// PNG is what mpv writes under this ending, and the only format offered.
fn named(path: PathBuf) -> Result<PathBuf, String> {
    let ending = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ending.as_deref() {
        Some("png") => Ok(path),
        Some("jpg" | "jpeg" | "webp" | "avif" | "jxl" | "gif" | "bmp") => Err("only PNG is saved".into()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_named_after_the_film_and_the_time() {
        let to = |typed: &str| target(typed, "A/B: part 1", 754.5, false);
        assert_eq!(to(""), Ok("A-B: part 1-00.12.34.500.png".into()));
        assert_eq!(to("/tmp"), Ok("/tmp/A-B: part 1-00.12.34.500.png".into()));
        assert_eq!(to("shot"), Ok("shot.png".into()));
        assert_eq!(to("scene 1.5"), Ok("scene 1.5.png".into()));
        assert_eq!(to("/tmp/x.PNG"), Ok("/tmp/x.PNG".into()));
        assert_eq!(to("x.jpg"), Err("only PNG is saved".into()));
        assert_eq!(to("/no/such/x"), Err("no folder /no/such".into()));
        assert_eq!(target("", &"é".repeat(300), 0.0, false).unwrap().as_os_str().len(), 217);
        assert_eq!(target("", "...", 0.0, false), Ok("picture-00.00.00.000.png".into()));
    }

    #[test]
    fn a_file_is_replaced_only_when_asked() {
        let file = std::env::temp_dir().join(format!("kinetty-save-{}.png", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let typed = file.to_str().unwrap();
        assert!(target(typed, "", 0.0, false).unwrap_err().contains("w! replaces it"));
        assert_eq!(target(typed, "", 0.0, true), Ok(file.clone()));
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("/dev/null", typed).unwrap();
        assert!(target(typed, "", 0.0, true).unwrap_err().contains("is not a file"));
        std::fs::remove_file(typed).unwrap();
    }
}
