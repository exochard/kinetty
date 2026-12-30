//! `kinetty -r`: the films played before, in the shell. A number or a part of
//! a name plays one on.

use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::SystemTime;

use crate::config::{Color, Glyphs, Rgb, Settings};
use crate::text::{clean, clock, fit, fit_middle, width};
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

/// The film that `words` name, or the exit code after a printed list: a list
/// is what was asked for only without any words.
pub fn choose(words: &str, settings: &Settings) -> anyhow::Result<Result<Film, ExitCode>> {
    let mut films = crate::watch::recent()?;
    anyhow::ensure!(!films.is_empty(), "no films played yet");
    let blank = words.trim().is_empty();
    let words = clean(words);
    let words = words.trim();
    anyhow::ensure!(blank || !words.is_empty(), "no film played before matches that");
    let found = match pick(&films, words) {
        _ if words.is_empty() => None,
        Pick::One(i) => return Ok(Ok(films.swap_remove(i).film)),
        Pick::None if row(words).is_some() => {
            anyhow::bail!("no film {words}, the list ends at {}", films.len())
        }
        Pick::None => anyhow::bail!("no film played before matches \"{words}\""),
        Pick::Several(found) => Some(found),
    };
    let mut out = std::io::stdout().lock();
    let terminal = out.is_terminal();
    let size = crate::term::size(&out)
        .ok()
        .filter(|s| terminal && s.cols > 0 && s.rows > 0);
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
        // Below the names, so that it is no row with that number.
        let numbers = " ".repeat(shown.last().map_or(0, |i| (i + 1).to_string().len()) + 3);
        let hint = if found.is_some() { "" } else { ": kinetty -r | less" };
        let line = format!("{numbers}{more} more{hint}");
        text += &look.quiet(&fit(&line, look.columns.unwrap_or(usize::MAX), look.ascii));
        text.push('\n');
    }
    crate::end_with_the_pipe();
    if let Some(found) = &found {
        crate::text::complain(&format!("{} films match \"{words}\"", found.len()));
    }
    out.write_all(text.as_bytes())?;
    Ok(Err(ExitCode::from(u8::from(found.is_some()))))
}

/// A line for each film: a name that plays it, a tab, and how far it was seen.
pub fn complete() -> anyhow::Result<()> {
    let films = crate::watch::recorded()?;
    // A number stands for a row, and a word that begins with a dash for an option.
    let option = |word: &str| word.len() > 1 && word.starts_with('-');
    let typed = |name: &str| !name.is_empty() && !name.split(' ').any(option) && row(name).is_none();
    let lines = labels(&films, typed).into_iter().zip(&films);
    let text: String = lines
        .filter_map(|(name, film)| Some(format!("{}\t{}\n", name?, left(film, 0))))
        .collect();
    Ok(std::io::stdout().write_all(text.as_bytes())?)
}

/// What a film goes by: its title, its file, that with the folder, and its path.
fn names(film: &Film) -> [String; 4] {
    let path = clean(&film.path);
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or_default().trim().to_owned();
    let mut folder = parts.next().unwrap_or_default().to_owned();
    // `S01` or `Disc 2` says nothing without what it is a part of.
    let numbered = |f: &str| {
        f.trim_start_matches(|c: char| c.is_alphabetic() || c == ' ')
            .parse::<u32>()
            .is_ok()
    };
    if numbered(&folder)
        && let Some(whole) = parts.next().filter(|whole| !whole.is_empty())
    {
        folder = format!("{whole}/{folder}");
    }
    let title = clean(&film.title).trim().to_owned();
    [
        if title.is_empty() { file.clone() } else { title },
        format!("{folder}/{file}").trim().to_owned(),
        file,
        path.trim().to_owned(),
    ]
}

/// What to call each: the first of its names that `fits` and that no other
/// film goes by, in capitals or not. A title may say anything, the name of
/// another file too.
fn labels(films: &[Recent], fits: impl Fn(&str) -> bool) -> Vec<Option<String>> {
    let names: Vec<[String; 4]> = films.iter().map(|f| names(&f.film)).collect();
    let mut held: HashMap<String, usize> = HashMap::new();
    for own in &names {
        for name in HashSet::<String>::from_iter(own.iter().map(|name| name.to_lowercase())) {
            *held.entry(name).or_default() += 1;
        }
    }
    let label = |[title, folder, file, path]: &[String; 4]| {
        let mut own = [title, file, folder, path].into_iter();
        own.find(|name| held[&name.to_lowercase()] == 1 && fits(name)).cloned()
    };
    names.iter().map(label).collect()
}

/// The place of the row that `words` give the number of.
fn row(words: &str) -> Option<usize> {
    let number = words.bytes().all(|b| b.is_ascii_digit());
    words.parse::<usize>().ok().filter(|_| number)?.checked_sub(1)
}

fn pick(films: &[Recent], words: &str) -> Pick {
    let words = clean(words);
    if let Some(i) = row(&words).filter(|i| *i < films.len()) {
        return Pick::One(i);
    }
    let known: Vec<[String; 4]> = films.iter().map(|f| names(&f.film)).collect();
    let small: Vec<[String; 4]> = known.iter().map(|n| n.clone().map(|n| n.to_lowercase())).collect();
    let low = words.to_lowercase();
    // A number in the midst of a word is the size of a picture or the like.
    let number = row(&words).is_some();
    let part = |name: &String| match number {
        true => name.split(|c: char| !c.is_alphanumeric()).any(|word| word == low),
        false => name.contains(&low),
    };
    // A whole name comes first, then one in other letters, then a part of it.
    // Every film in a folder has a part of its path.
    let found = |fits: &dyn Fn(usize) -> bool| Some((0..films.len()).filter(|i| fits(*i)).collect::<Vec<_>>());
    let found = found(&|i| known[i].contains(&words))
        .filter(|found| !found.is_empty())
        .or_else(|| found(&|i| small[i].contains(&low)).filter(|found| !found.is_empty()))
        .or_else(|| found(&|i| small[i][..3].iter().any(part)))
        .unwrap_or_default();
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

/// How far it was seen, in words. `at` is the room for the time, so that the
/// lengths start below each other.
fn left(film: &Recent, at: usize) -> String {
    if film.silent {
        return format!("{:>1$} answer from its disk", "no", at.max(2));
    }
    let length = film.film.duration.map(clock);
    match (film.position.map(clock), length) {
        (Some(now), Some(length)) => format!("{now:>at$} of {length}"),
        (Some(now), None) => format!("{now:>at$}"),
        (None, Some(length)) => format!("{:>1$} {length}", "seen,", at + 3),
        (None, None) => format!("{:>1$}", "seen", at + 2),
    }
}

/// One row for each of `shown`, with the number that picks it.
fn table(films: &[Recent], shown: &[usize], look: &Look, now: SystemTime) -> String {
    // From a longer name than this the eye does not find its time.
    const NAME: usize = 32;
    fn widest(texts: impl Iterator<Item = String>) -> usize {
        texts.map(|t| width(&t)).max().unwrap_or(0)
    }
    let labels = labels(films, |_| true).into_iter().zip(films);
    let labels: Vec<String> = labels
        .map(|(name, f)| name.unwrap_or_else(|| clean(&f.film.path)))
        .collect();
    let row = |i: &usize| &films[*i];
    let at = widest(shown.iter().filter_map(|i| row(i).position.map(clock)));
    let days = |short| shown.iter().map(move |i| day(row(i).when, now, short));
    let number = widest(shown.iter().map(|i| (i + 1).to_string()));
    let left_room = widest(shown.iter().map(|i| left(row(i), at)));
    let long = widest(shown.iter().map(|i| labels[*i].clone())).min(NAME);
    // What the name gets beside the rest. A pipe has room for everything but
    // the bar.
    let room = |bar: usize, when: Option<usize>| {
        let rest = left_room + if bar > 0 { bar + 2 } else { 0 } + when.map_or(0, |w| w + 2);
        look.columns
            .map_or(long, |c| c.saturating_sub(number + 5 + rest))
            .min(long)
    };
    // In a narrow terminal first the days get short, then the names and the
    // bar, and then the bar goes and the day.
    let short = look.columns.is_some() && room(12, Some(widest(days(false)))) < long;
    let when = widest(days(short));
    let bars = if look.columns.is_some() { &[12, 6][..] } else { &[] };
    let fits = |bar: &&usize| room(**bar, Some(when)) >= long.min(24);
    let bar = bars.iter().find(fits).copied().unwrap_or(0);
    let when = Some(when).filter(|w| bar > 0 || room(0, Some(*w)) >= long.min(16));
    let name = room(bar, when);
    let (full, rest) = if look.ascii { ("#", "-") } else { ("━", "·") };
    let mut out = String::new();
    for (i, on) in shown.iter().zip(days(short)) {
        let film = row(i);
        let label = match look.columns {
            Some(_) => fit_middle(&labels[*i], name, look.ascii),
            None => labels[*i].clone(),
        };
        let time = left(film, at);
        let gap = |room: usize, text: &str| " ".repeat(room.saturating_sub(width(text)));
        let seen = film.position.is_none();
        out += &look.quiet(&format!(" {:>number$}  ", i + 1));
        out += &format!("{label}{}  ", gap(name, &label));
        out += &if seen { look.quiet(&time) } else { time.clone() };
        if bar > 0 || when.is_some() {
            out += &gap(left_room, &time);
        }
        if bar > 0 {
            let part = film.position.zip(film.film.duration).map(|(at, d)| at / d.max(0.001));
            // One that was begun shows it, and so does one that was not finished.
            let cells = part.map_or(0, |part| ((part * bar as f64).round() as usize).clamp(1, bar - 1));
            out += "  ";
            out += &match (seen, look.colours) {
                // What is over stands back behind what waits. Without a colour
                // for that its bar would be the loudest.
                (true, Some(_)) if !look.ascii => look.quiet(&full.repeat(bar)),
                (true, _) => " ".repeat(bar),
                _ => look.accent(&full.repeat(cells)) + &look.quiet(&rest.repeat(bar - cells)),
            };
        }
        if when.is_some() {
            out += &look.quiet(&format!("  {on}"));
        }
        out.push('\n');
    }
    out
}

/// The day as people say it: today, yesterday, a weekday, a date.
fn day(when: SystemTime, now: SystemTime, short: bool) -> String {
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
    let named = |list: &[&'static str], i: libc::c_int| {
        let name = list.get(i as usize).copied().unwrap_or_default();
        if short { &name[..name.len().min(3)] } else { name }
    };
    match today - then {
        0 => "today".into(),
        1 => "yesterday".into(),
        2..=6 => named(&WEEK, tm.tm_wday).into(),
        ago => {
            let date = format!("{:>2} {}", tm.tm_mday, named(&YEAR, tm.tm_mon));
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
            silent: false,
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
        assert_eq!(pick("show"), Pick::Several(vec![2, 3]));
        assert_eq!(pick("show.e01.mkv"), Pick::One(3));
        assert_eq!(pick("show.e"), Pick::Several(vec![2, 3]));
        assert_eq!(pick("e01"), Pick::One(3));
        assert_eq!(pick("フリー"), Pick::One(4));
        assert_eq!(
            (pick("9"), pick("6"), pick("matrix")),
            (Pick::None, Pick::None, Pick::None)
        );
        assert_eq!(super::pick(&[], "1"), Pick::None);
        // Most numbers are somewhere in the name of a release.
        let films = [
            film("", "show.s01e02.2160p.mkv", None, None, 1),
            film("", "1917.2019.1080p.mkv", None, None, 2),
            film("Agent 327: Barbershop", "a.mkv", None, None, 3),
        ];
        let pick = |words: &str| super::pick(&films, words);
        assert_eq!((pick("6"), pick("8")), (Pick::None, Pick::None));
        assert_eq!((pick("1917"), pick("327")), (Pick::One(1), Pick::One(2)));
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
        let wide = draw(Some(120), None, false);
        let rows: Vec<&str> = wide.lines().collect();
        assert_eq!(rows[0], " 1  Sintel                12:04 of 14:48  ━━━━━━━━━━··  today");
        assert_eq!(
            rows[1],
            " 2  Tears of Steel         3:20 of 12:14  ━━━·········  yesterday"
        );
        assert!(rows[2].contains("show.e02.mkv") && rows[2].contains("seen, 9:56                 "));
        assert!(rows[3].contains("show.e01.mkv") && rows[3].contains("0:12           ············"));
        for columns in [20, 30, 40, 60, 80, 200] {
            for row in draw(Some(columns), None, columns == 40).lines() {
                assert!(width(row) <= columns.max(26), "{columns}: {row}");
            }
        }
        // The days get short before the bar goes.
        let medium = draw(Some(68), None, false);
        assert!(medium.contains("━━━·········") && !medium.contains("mber"), "{medium}");
        let small = draw(Some(63), None, false);
        assert!(small.contains("  ━━····  yesterday"), "{small}");
        let narrow = draw(Some(54), None, false);
        assert!(!narrow.contains('━') && narrow.contains("yesterday") && narrow.contains(" 202"));
        assert!(narrow.lines().all(|row| !row.contains("mber")), "{narrow}");
        // A pipe gets whole names and no bar.
        let piped = draw(None, None, false);
        assert!(
            !piped.contains(['━', '·']) && piped.contains("葬送のフリーレン.mkv   0:01 of 24:00"),
            "{piped}"
        );
        let colours = Some([[1, 2, 3], [4; 3]]);
        let seen = format!("\x1b[38;2;4;4;4m{}\x1b[0m", "━".repeat(12));
        assert!(draw(Some(120), colours, false).contains(&seen));
        assert!(!draw(Some(120), colours, true).contains(&"#".repeat(11)));
        assert!(!wide.contains('\x1b') && draw(Some(80), colours, false).contains("\x1b[38;2;1;2;3m━"));
        assert!(draw(Some(80), None, true).contains("##########--"));
    }

    #[test]
    fn a_long_name_keeps_its_end_and_a_numbered_folder_its_show() {
        let long = "Some.Show.With.A.Very.Long.Name.1080p.WEB.x265.S01E07";
        let films = [
            film(long, "a.mkv", None, None, 1),
            film("Episode", "First Show/S01/e01.mkv", None, None, 2),
            film("Episode", "Second Show/S01/e01.mkv", None, None, 3),
        ];
        let look = Look {
            columns: Some(200),
            colours: None,
            ascii: false,
        };
        let text = table(&films, &[0, 1, 2], &look, SystemTime::now());
        let rows: Vec<&str> = text.lines().collect();
        assert!(rows[0].starts_with(" 1  Some.Show.With.A.Very…265.S01E07  seen"));
        assert!(rows[1].contains(" First Show/S01/e01.mkv ") && rows[2].contains(" Second Show/S01/e01.mkv "));
        // In a pipe it is whole, and the other rows do not wait for it.
        let piped = table(&films, &[0, 1, 2], &Look { columns: None, ..look }, SystemTime::now());
        let rows: Vec<&str> = piped.lines().collect();
        assert!(rows[0].starts_with(&format!(" 1  {long}  seen")), "{piped}");
        assert!(rows[1].find("seen") == Some(38), "{piped}");
        assert_eq!(pick(&films, "second show/s01/e01.mkv"), Pick::One(2));
    }

    #[test]
    fn a_name_plays_the_film_it_is_offered_for() {
        let mut films = vec![
            film("holiday.mp4", "loads/movie.mkv", None, None, 0),
            film("", "home/holiday.mp4", None, None, 1),
            film("2", "two.mkv", None, None, 2),
            film("-r", "loads/-x.mkv", None, None, 3),
            film("Same", "one/a.mkv", None, None, 4),
            film("same", "two/a.mkv", None, None, 5),
            film("  ", "loads/ holiday.mp4", None, None, 6),
        ];
        films.push(film("Dune", "d1.mkv", None, None, 7));
        films.push(film("dune", "d2.mkv", None, None, 7));
        // A title that is the whole path of another film.
        let path = names(&films[4].film)[3].clone();
        films.push(film(&path, "liar.mkv", None, None, 7));
        let fits = |name: &str| !name.starts_with('-') && row(name).is_none();
        let offered = labels(&films, fits);
        for (i, name) in offered.iter().enumerate() {
            let name = name.as_deref().unwrap();
            assert_eq!(pick(&films, name), Pick::One(i), "{name}");
        }
        assert_eq!(offered[1].as_deref(), Some("home/holiday.mp4"));
        assert_eq!(offered[2].as_deref(), Some("two.mkv"));
        assert_eq!(offered[7].as_deref(), Some("d1.mkv"), "shells ignore capitals");
        assert_eq!(labels(&films, |_| true)[2].as_deref(), Some("2"));
        assert_eq!((pick(&films, "2"), pick(&films, "+2")), (Pick::One(1), Pick::None));
    }

    #[test]
    fn a_day_is_told_as_people_say_it() {
        // Noon of 26 December 2026, wherever this runs.
        let london = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_286_400);
        let east = local(london).unwrap().1.tm_gmtoff;
        let hour = Duration::from_secs(east.unsigned_abs());
        let now = if east > 0 { london - hour } else { london + hour };
        let ago = |days: u64| day(now - Duration::from_secs(days * 86400), now, false);
        assert_eq!((ago(0).as_str(), ago(1).as_str()), ("today", "yesterday"));
        assert_eq!((ago(2).as_str(), ago(7).as_str()), ("Thursday", "19 December"));
        assert_eq!(
            (ago(400).as_str(), ago(17).as_str()),
            ("21 November 2025", " 9 December")
        );
        let short = |days: u64| day(now - Duration::from_secs(days * 86400), now, true);
        assert_eq!((short(2).as_str(), short(400).as_str()), ("Thu", "21 Nov 2025"));
        assert_eq!(day(now + Duration::from_secs(3 * 86400), now, true), "29 Dec 2026");
    }
}
