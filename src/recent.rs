//! `kinetty -r`: the films played before, in the shell. A number or a part of
//! a name plays one on.

use std::io::{IsTerminal, Write};
use std::time::SystemTime;

use crate::config::{Color, Glyphs, Rgb, Settings};
use crate::text::{clean, clock, fit, width};
use crate::watch::{Film, Recent};

/// How a list is drawn. Without columns it is as wide as its longest name.
struct Look {
    columns: Option<usize>,
    /// The accent and a quiet tone; none draws without any colour.
    colours: Option<[Rgb; 2]>,
    ascii: bool,
}

/// What the words after `-r` stand for, by its place in the list.
#[derive(Debug, PartialEq)]
enum Pick {
    One(usize),
    Several(Vec<usize>),
    None,
}

/// The film that `words` name. Without any the list is printed, and there is
/// nothing to play.
pub fn choose(words: &str, settings: &Settings) -> anyhow::Result<Option<Film>> {
    let mut films = crate::watch::recent()?;
    anyhow::ensure!(!films.is_empty(), "No films to list yet. Play a local file first.");
    let words = words.trim();
    let found = match pick(&films, words) {
        _ if words.is_empty() => None,
        Pick::One(i) => return Ok(Some(films.swap_remove(i).film)),
        Pick::None => anyhow::bail!("{words}: not among the films played before"),
        Pick::Several(found) => Some(found),
    };
    let mut out = std::io::stdout().lock();
    let terminal = out.is_terminal();
    let size = crate::term::size(&out).ok().filter(|s| terminal && s.cols > 0);
    let look = Look {
        columns: size.as_ref().map(|s| s.cols.into()),
        // Nobody asks the terminal here what it looks like. These read on a
        // light background and on a dark one.
        colours: (terminal && !crate::term::no_color()).then(|| {
            let own = |theme, either| match theme {
                Color::Terminal => either,
                Color::Rgb(r, g, b) => [r, g, b],
            };
            [
                own(settings.theme.accent, [0x5f, 0x87, 0xaf]),
                own(settings.theme.muted, [0x80; 3]),
            ]
        }),
        ascii: settings.ui.glyphs == Glyphs::Ascii,
    };
    // The command stays on the screen above, and the prompt below.
    let room = size.map_or(usize::MAX, |s| usize::from(s.rows).saturating_sub(2).max(2));
    let mut shown = found.clone().unwrap_or_else(|| (0..films.len()).collect());
    let more = if shown.len() > room {
        shown.len() - (room - 1)
    } else {
        0
    };
    shown.truncate(shown.len() - more);
    let mut text = table(&films, &shown, &look, SystemTime::now());
    if more > 0 {
        text += &look.quiet(&format!(" {more} more: kinetty -r | less"));
        text.push('\n');
    }
    crate::end_with_the_pipe();
    out.write_all(text.as_bytes())?;
    if let Some(found) = found {
        anyhow::bail!("{} films match. Pick one by its number.", found.len());
    }
    Ok(None)
}

/// A line for each film: its name, a tab, and how far it was seen.
pub fn complete() -> anyhow::Result<()> {
    let films = crate::watch::recent()?;
    let lines = labels(&films).into_iter().zip(&films);
    // After `-r` a shell would hand over a name like that as an option.
    let lines = lines.filter(|(name, _)| !name.starts_with('-'));
    let text: String = lines.map(|(name, film)| format!("{name}\t{}\n", left(film))).collect();
    Ok(std::io::stdout().write_all(text.as_bytes())?)
}

/// What a film goes by: its title, its file, and that with the folder.
fn names(film: &Film) -> [String; 3] {
    let path = clean(&film.path);
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or_default().to_owned();
    let folder = parts.next().unwrap_or_default();
    let title = clean(film.title.trim());
    [
        if title.is_empty() { file.clone() } else { title },
        format!("{folder}/{file}"),
        file,
    ]
}

/// What to call each: its title, or its file where others share the title.
fn labels(films: &[Recent]) -> Vec<String> {
    let names: Vec<[String; 3]> = films.iter().map(|f| names(&f.film)).collect();
    let alone = |i: usize, name: &String| names.iter().filter(|n| n[i] == *name).count() == 1;
    let label = |[title, folder, file]: &[String; 3]| {
        let short = if alone(0, title) { title } else { file };
        if alone(0, title) || alone(2, file) {
            short
        } else {
            folder
        }
        .clone()
    };
    names.iter().map(label).collect()
}

fn pick(films: &[Recent], words: &str) -> Pick {
    let words = clean(words).to_lowercase();
    if let Some(i) = words.parse::<usize>().ok().and_then(|n| n.checked_sub(1))
        && i < films.len()
    {
        return Pick::One(i);
    }
    let known: Vec<[String; 3]> = films.iter().map(|f| names(&f.film).map(|n| n.to_lowercase())).collect();
    // The whole name means that film, the latest of them, whatever else has it.
    if let Some(i) = known.iter().position(|n| n.contains(&words)) {
        return Pick::One(i);
    }
    let found: Vec<usize> = (0..known.len())
        .filter(|&i| known[i].iter().any(|n| n.contains(&words)))
        .collect();
    match found[..] {
        [] => Pick::None,
        [i] => Pick::One(i),
        _ => Pick::Several(found),
    }
}

impl Look {
    fn paint(&self, which: usize, text: &str) -> String {
        match self.colours {
            Some(colours) if !text.is_empty() => {
                let [r, g, b] = colours[which];
                format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m")
            }
            _ => text.to_owned(),
        }
    }

    fn accent(&self, text: &str) -> String {
        self.paint(0, text)
    }

    fn quiet(&self, text: &str) -> String {
        self.paint(1, text)
    }
}

/// How far it was seen, in words.
fn left(film: &Recent) -> String {
    match (film.position, film.film.duration) {
        (Some(at), Some(d)) => format!("{} of {}", clock(at), clock(d)),
        (Some(at), None) => clock(at),
        (None, Some(d)) => format!("seen, {}", clock(d)),
        (None, None) => "seen".into(),
    }
}

/// One row for each of `shown`, with the number that picks it.
fn table(films: &[Recent], shown: &[usize], look: &Look, now: SystemTime) -> String {
    const BAR: usize = 12;
    // From a longer name than this the eye does not find its time.
    const NAME: usize = 60;
    let labels = labels(films);
    let rows: Vec<(usize, &str, String, String)> = shown
        .iter()
        .map(|&i| (i, labels[i].as_str(), left(&films[i]), day(films[i].when, now)))
        .collect();
    let widest = |of: fn(&(usize, &str, String, String)) -> usize| rows.iter().map(of).max().unwrap_or(0);
    let number = widest(|r| (r.0 + 1).to_string().len());
    let (name, left, when) = (widest(|r| width(r.1)), widest(|r| width(&r.2)), widest(|r| width(&r.3)));
    // In a narrow terminal the name goes last: first the bar, then the day.
    let room = |rest: usize| {
        look.columns
            .map_or(name, |c| c.saturating_sub(number + 5 + rest))
            .min(name)
    };
    let bar = room(left + BAR + when + 4) >= name.min(32);
    let days = bar || room(left + when + 2) >= name.min(16);
    let name = room(left + if bar { BAR + 2 } else { 0 } + if days { when + 2 } else { 0 })
        .min(look.columns.map_or(name, |_| NAME));
    let (full, rest) = if look.ascii { ("=", "-") } else { ("━", "─") };
    let mut out = String::new();
    for (i, label, at, on) in &rows {
        let film = &films[*i];
        let label = fit(label, name, look.ascii);
        let pad = " ".repeat(name - width(&label));
        out += &look.quiet(&format!(" {:>number$}  ", i + 1));
        let seen = film.position.is_none();
        out += &format!("{label}{pad}  {}", " ".repeat(left - width(at)));
        out += &if seen { look.quiet(at) } else { at.clone() };
        if bar {
            let part = film.position.zip(film.film.duration).map(|(at, d)| at / d.max(0.001));
            // One that was begun shows it, and so does one that was not finished.
            let cells = part.map_or(BAR, |part| ((part * BAR as f64).round() as usize).clamp(1, BAR - 1));
            let cells = if seen || part.is_some() { cells } else { 0 };
            out += "  ";
            out += &{
                let full = full.repeat(cells);
                if seen { look.quiet(&full) } else { look.accent(&full) }
            };
            // No letters, so it may be fainter than those.
            out += &look.quiet(&rest.repeat(BAR - cells)).replacen("38;", "2;38;", 1);
        }
        if days {
            out += &look.quiet(&format!("  {on}"));
        }
        out.push('\n');
    }
    out
}

/// The day as people say it: today, yesterday, a weekday, a date.
fn day(when: SystemTime, now: SystemTime) -> String {
    const WEEK: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const YEAR: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let (Some((then, tm)), Some((today, _))) = (local(when), local(now)) else {
        return String::new();
    };
    let named = |list: &[&'static str], i: libc::c_int| list.get(i as usize).copied().unwrap_or_default();
    match today - then {
        0 => "today".into(),
        1 => "yesterday".into(),
        2..=6 => named(&WEEK, tm.tm_wday).into(),
        ago => {
            let date = format!("{} {}", tm.tm_mday, named(&YEAR, tm.tm_mon));
            // A month alone would read as the last one of that name.
            if (0..300).contains(&ago) {
                date
            } else {
                format!("{date} {}", tm.tm_year + 1900)
            }
        }
    }
}

/// The number of a day in local time, and its parts.
fn local(at: SystemTime) -> Option<(i64, libc::tm)> {
    let secs = at.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    let secs = libc::time_t::try_from(secs).ok()?;
    // SAFETY: both point to values of our own, and a null answer is a failure.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return None;
    }
    Some(((secs + tm.tm_gmtoff).div_euclid(86400), tm))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::Film;
    use std::time::Duration;

    fn film(title: &str, file: &str, position: Option<f64>, duration: Option<f64>, days: u64) -> Recent {
        Recent {
            film: Film {
                path: format!("/films/{file}"),
                title: title.into(),
                duration,
                typed: true,
            },
            position,
            when: SystemTime::now() - Duration::from_secs(days * 86400),
        }
    }

    fn films() -> Vec<Recent> {
        vec![
            film("Sintel", "sintel.mkv", Some(724.0), Some(888.0), 0),
            film("Tears of Steel", "tos.mkv", Some(200.0), Some(734.0), 1),
            film("Show", "show.e02.mkv", None, Some(596.0), 40),
            film("Show", "show.e01.mkv", Some(12.0), None, 400),
            film("", "葬送のフリーレン.mkv", Some(1.0), Some(1440.0), 400),
        ]
    }

    #[test]
    fn a_number_a_name_or_a_part_of_it_picks_a_film() {
        let films = films();
        let pick = |words: &str| pick(&films, words);
        assert_eq!(pick("2"), Pick::One(1));
        assert_eq!(pick("tears"), Pick::One(1));
        assert_eq!(pick("TOS.mkv"), Pick::One(1));
        assert_eq!(pick("show"), Pick::One(2), "a whole name means the latest");
        assert_eq!(pick("show.e"), Pick::Several(vec![2, 3]));
        assert_eq!(pick("e01"), Pick::One(3));
        assert_eq!(pick("フリー"), Pick::One(4));
        assert_eq!(
            (pick("9"), pick("6"), pick("matrix")),
            (Pick::None, Pick::None, Pick::None)
        );
        assert_eq!(super::pick(&[], "1"), Pick::None);
    }

    #[test]
    fn the_list_fits_its_terminal_and_names_each_film_once() {
        let films = films();
        let all: Vec<usize> = (0..films.len()).collect();
        let draw = |columns, colours: Option<[Rgb; 2]>, ascii| {
            table(
                &films,
                &all,
                &Look {
                    columns,
                    colours,
                    ascii,
                },
                SystemTime::now(),
            )
        };
        let wide = draw(None, None, false);
        let rows: Vec<&str> = wide.lines().collect();
        assert_eq!(rows[0], " 1  Sintel                12:04 of 14:48  ━━━━━━━━━━──  today");
        assert_eq!(
            rows[1],
            " 2  Tears of Steel         3:20 of 12:14  ━━━─────────  yesterday"
        );
        assert!(rows[2].contains("show.e02.mkv") && rows[2].contains("seen, 9:56  ━━━━━━━━━━━━"));
        assert!(rows[3].contains("show.e01.mkv") && rows[3].contains("0:12  ────────────"));
        for columns in [20, 30, 40, 60, 80, 200] {
            for row in draw(Some(columns), None, columns == 40).lines() {
                assert!(width(row) <= columns.max(26), "{columns}: {row}");
            }
        }
        assert!(!draw(Some(56), None, false).contains('━') && draw(Some(56), None, false).contains("yesterday"));
        assert!(
            !wide.contains('\x1b') && draw(Some(80), Some([[1, 2, 3], [4; 3]]), false).contains("\x1b[38;2;1;2;3m━")
        );
        assert!(draw(None, None, true).contains("==========--"));
    }

    #[test]
    fn a_day_is_told_as_people_say_it() {
        // Noon of 26 December 2026 in London.
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_286_400);
        let ago = |days: u64| day(now - Duration::from_secs(days * 86400), now);
        assert_eq!((ago(0).as_str(), ago(1).as_str()), ("today", "yesterday"));
        assert_eq!((ago(2).as_str(), ago(7).as_str()), ("Thursday", "19 December"));
        assert_eq!(ago(400), "21 November 2025");
        assert_eq!(day(now + Duration::from_secs(3 * 86400), now), "29 December 2026");
    }
}
