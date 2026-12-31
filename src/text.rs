//! Display text: untrusted strings cleaned for the terminal, widths and times.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::RwLock;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// File names are bytes and need not be UTF-8. Such a byte stands in text as
/// the private character this far above it, so a name survives the way from
/// the command line through mpv and the history to the disk.
const RAW: u32 = 0x10_F700;

fn raw(c: char) -> Option<u8> {
    let byte = u8::try_from((c as u32).checked_sub(RAW)?).ok()?;
    (!byte.is_ascii()).then_some(byte)
}

pub fn from_bytes(bytes: &[u8]) -> String {
    let stand_in = |b: &u8| char::from_u32(RAW + u32::from(*b)).expect("within Unicode");
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match raw(c) {
                // A name that uses these characters itself must come back too.
                Some(_) => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes().iter().map(stand_in)),
                None => out.push(c),
            }
        }
        out.extend(chunk.invalid().iter().map(stand_in));
    }
    out
}

/// The bytes [`from_bytes`] was given.
pub fn to_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match raw(c) {
            Some(byte) => out.push(byte),
            None => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

pub fn to_path(text: &str) -> PathBuf {
    OsString::from_vec(to_bytes(text)).into()
}

/// Remove control characters (including ESC) so metadata cannot drive the
/// terminal, and those that show nothing, so it cannot hide text. Tabs and
/// newlines become spaces.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' | '\n' | '\r' | '\u{2028}' | '\u{2029}' => out.push(' '),
            c if c.is_control() => {}
            // Bidi marks, overrides and isolates can reorder surrounding UI text.
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            // Persian and the scripts of India spell with it; elsewhere it hides.
            '\u{200c}' if out.ends_with(|c| matches!(c, '\u{0600}'..='\u{0dff}')) => out.push(c),
            '\u{00ad}' | '\u{180e}' | '\u{200b}' | '\u{200c}' | '\u{2060}'..='\u{2065}' => {}
            '\u{206a}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}' => {}
            c if raw(c).is_some() => out.push(char::REPLACEMENT_CHARACTER),
            c => out.push(c),
        }
    }
    out
}

/// The letters of a text, each with the columns it takes. Several characters can
/// make one letter, and a text is as wide as its letters: that is how the
/// screen is filled.
pub fn letters(s: &str) -> impl DoubleEndedIterator<Item = (&str, usize)> {
    s.graphemes(true).map(|letter| (letter, UnicodeWidthStr::width(letter)))
}

pub fn width(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    letters(s).map(|(_, wide)| wide).sum()
}

/// The part of the letters that fits into `max` columns, in bytes, and the part
/// that leaves room for `end` when they do not all fit.
fn cut<'a>(letters: impl Iterator<Item = (&'a str, usize)>, max: usize, end: usize) -> Option<usize> {
    let (mut used, mut at, mut kept) = (0, 0, 0);
    // However long the text, no more of it is measured than can be shown.
    for (letter, wide) in letters {
        used += wide;
        if used > max {
            return Some(kept);
        }
        at += letter.len();
        if used + end <= max {
            kept = at;
        }
    }
    None
}

/// Cut to at most `max` columns, ending with an ellipsis when cut.
pub fn fit(s: &str, max: usize, ascii: bool) -> String {
    let ell = if ascii { "..." } else { "…" };
    match cut(letters(s), max, width(ell)) {
        None => s.to_string(),
        Some(_) if max < width(ell) => String::new(),
        Some(at) => format!("{}{ell}", &s[..at]),
    }
}

/// Cut to at most `max` columns in the middle: the number of an episode is
/// often at the end.
pub fn fit_middle(s: &str, max: usize, ascii: bool) -> String {
    let ell = if ascii { "..." } else { "…" };
    let room = max.saturating_sub(width(ell));
    let end = room / 3;
    match (cut(letters(s), max, 0), cut(letters(s).rev(), end, 0)) {
        (Some(_), Some(end)) if room > 0 => {
            let front = cut(letters(s), room - width(&s[s.len() - end..]), 0).unwrap_or(s.len());
            format!("{}{ell}{}", &s[..front], &s[s.len() - end..])
        }
        (Some(_), _) => fit(s, max, ascii),
        (None, _) => s.to_string(),
    }
}

/// Cut to at most `max` columns from the front, so that the end stays.
pub fn fit_end(s: &str, max: usize, ascii: bool) -> String {
    let ell = if ascii { "..." } else { "…" };
    match cut(letters(s).rev(), max, width(ell)) {
        None => s.to_string(),
        Some(_) if max < width(ell) => String::new(),
        Some(at) => format!("{ell}{}", &s[s.len() - at..]),
    }
}

/// -1.25 -> "-1.25 s", 0.1 -> "+0.1 s", 0 -> "0 s".
pub fn seconds(v: f64) -> String {
    let text = format!("{v:+.3}");
    match text.trim_end_matches('0').trim_end_matches('.') {
        "+0" | "-0" => "0 s".into(),
        short => format!("{short} s"),
    }
}

/// The two-letter code of a language that a file names with three, as Matroska
/// does. Other tags stay as they are, and "und" says nothing.
pub fn language(tag: &str) -> &str {
    const SHORT: &str = "ara ar bel be ben bn bul bg cat ca ces cs cze cs cym cy wel cy dan da deu de ger de ell el \
        gre el eng en est et eus eu baq eu fas fa per fa fin fi fra fr fre fr gle ga glg gl guj gu heb he hin hi hrv hr \
        hun hu hye hy arm hy ind id isl is ice is ita it jpn ja kan kn kat ka geo ka kaz kk khm km kor ko lat la lav lv \
        lit lt mal ml mar mr mkd mk mac mk mon mn msa ms may ms mya my bur my nep ne nld nl dut nl nob nb nno nn nor no \
        pan pa pol pl por pt ron ro rum ro rus ru sin si slk sk slo sk slv sl spa es sqi sq alb sq srp sr swa sw swe sv \
        tam ta tel te tgl tl tha th tur tr ukr uk urd ur uzb uz vie vi zho zh chi zh";
    if tag.eq_ignore_ascii_case("und") {
        return "";
    }
    let mut words = SHORT.split_ascii_whitespace();
    while let (Some(long), Some(short)) = (words.next(), words.next()) {
        if tag.eq_ignore_ascii_case(long) {
            return short;
        }
    }
    tag
}

/// A path as the shell shows it, with `~` for the home folder.
pub fn from_home(path: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    let inside = home.and_then(|h| Some(std::path::Path::new("~").join(path.strip_prefix(h).ok()?)));
    clean(&inside.as_deref().unwrap_or(path).to_string_lossy())
}

/// 75 -> "1:15", 3725 -> "1:02:05".
pub fn clock(secs: f64) -> String {
    let neg = secs < 0.0;
    let t = secs.abs().floor() as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    let body = if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    };
    if neg { format!("-{body}") } else { body }
}

/// 754.5 -> "00.12.34.500", for file names: no colon, which some file systems
/// refuse, and in the order of the film.
pub fn clock_name(secs: f64) -> String {
    let ms = (secs.max(0.0) * 1000.0).round() as u64;
    let (h, m, s) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    format!("{h:02}.{m:02}.{s:02}.{:03}", ms % 1000)
}

/// Parse "90", "1:30", "1:02:03", "90.5". Signs are handled by callers.
pub fn parse_clock(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let v: f64 = p.parse().ok().filter(|v: &f64| v.is_finite() && *v >= 0.0)?;
        if i + 1 < parts.len() && (v.fract() != 0.0) {
            return None;
        }
        if i > 0 && v >= 60.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// What of the addresses the player was given holds a login, the longest first,
/// and what is shown for it.
#[cfg(not(test))]
static GIVEN: RwLock<Vec<Given>> = RwLock::new(Vec::new());

// Tests share a process, and each runs on a thread of its own.
#[cfg(test)]
thread_local! {
    static GIVEN: &'static RwLock<Vec<Given>> = Box::leak(Box::default());
}

fn given_so_far() -> &'static RwLock<Vec<Given>> {
    #[cfg(not(test))]
    return &GIVEN;
    #[cfg(test)]
    GIVEN.with(|given| *given)
}

struct Given {
    text: String,
    shown: String,
    /// An address or a login from end to end, and no piece of one.
    whole: bool,
}

/// Note an address before anything is said about it. Among other words nothing
/// tells where one ends whose password has a space in it, or what the piece of
/// one is that somebody took for a name. Here both are known.
pub fn given(address: &str) {
    let address = clean(address);
    let address = mistyped_in_path(&address).unwrap_or(&address);
    let mut hidden: Vec<Given> = Vec::new();
    let piece_of = |text: &str| Given {
        text: text.into(),
        shown: "…".into(),
        whole: false,
    };
    // Behind the server of a whole address an `@` belongs to a path or a query,
    // for which the looks are enough.
    if let Some(begin) = address.find("://").map(|at| at + 3)
        && hosted(&address[..begin - 3])
        && let Some(end) = address[begin..].find(['/', '?', '#']).map(|at| begin + at)
    {
        let server = &address[begin..end];
        let path = address[end..].split('?').next().unwrap_or_default();
        let asks_with_sign = address[end + path.len()..].contains('@');
        if let Some((user, _)) = server.split_once('@') {
            // The password may end there or go on up to the last one.
            if asks_with_sign && !path.contains('@') {
                if user
                    .split_once(':')
                    .is_some_and(|(_, secret)| secret.len() > 2 || !port(secret))
                {
                    note(vec![piece_of(user)]);
                }
                return;
            }
        } else {
            let beside = server.rsplit_once(']').map_or(server, |(_, beside)| beside);
            let plain = |(_, beside): (&str, &str)| !beside.is_empty() && port(beside);
            // Nobody plays a place in a page, so a `#` stands in a password. A
            // proxy has the address of another server as its path.
            if !path.starts_with('#') && !path.contains(":/") && beside.split_once(':').is_none_or(plain) {
                return;
            }
        }
    }
    let Some((start, colon)) = login(address) else { return };
    let Some(at) = address.rfind('@').filter(|at| *at > colon) else {
        return;
    };
    let (scheme, user, behind) = (&address[..start], &address[start..at], &address[at + 1..]);
    let secret = &address[colon + 1..at];
    // What ends like a file is one, unless a password stands before the path.
    let host = user.split('/').next().unwrap_or(user);
    let served = !host.contains('@') && host.split_once(':').is_none_or(|(_, beside)| port(beside));
    let bare = scheme.is_empty() && !marked(address);
    let path = address.starts_with(['/', '~', '.']) && !address.starts_with("//");
    // `Talk 1: Ada@MIT` is a title.
    let title = address[..colon].contains(char::is_whitespace) || secret.starts_with(char::is_whitespace);
    // Behind this stand the words to look for.
    let search = scheme.eq_ignore_ascii_case("ytdl://") && !marked(user);
    if path
        || search
        || scheme.eq_ignore_ascii_case("file://")
        || address.starts_with("mailto:")
        || bare && title
        || (bare || served) && (names_a_file(behind) || behind.starts_with(char::is_whitespace))
    {
        return;
    }
    let mut shown = among_words(address);
    let asks = user.contains('?');
    let odd =
        secret.contains(|c: char| c.is_whitespace() || "?#:".contains(c)) || secret.contains("//") || marked(user);
    if shown == address && !odd && !bare {
        return;
    }
    if odd || shown.contains('@') {
        shown = format!("{scheme}…");
        if !asks {
            redact_address(behind, &mut shown);
        }
    }
    hidden.push(Given {
        text: address.into(),
        shown,
        whole: true,
    });
    hidden.push(Given {
        whole: true,
        ..piece_of(&format!("{user}@"))
    });
    let mut hide = |text: &str| {
        if !text.is_empty() {
            hidden.push(piece_of(text));
        }
    };
    // A piece without a user stands in other words as well when it is short, and
    // in times when it is a number.
    let telling = |secret: &str| secret.chars().count() > 2 && !port(secret);
    // Said without the host. `me:12` stands in times, and `nas:80/` before every
    // path of a server.
    let begins_a_path = secret.ends_with('/') && secret.split_once('/').is_some_and(|(beside, _)| port(beside));
    if !begins_a_path && (secret.len() > 2 || !port(secret)) {
        hide(user);
    }
    // To whoever cuts the address where a path begins, the password ends there
    // or is a port.
    let cut = user.find(['/', '?', '#']).map_or(at, |end| start + end);
    if let Some(begun) = address.get(colon + 1..cut).filter(|begun| cut < at && !port(begun)) {
        let host = &address[start..cut];
        hide(host);
        if telling(begun) {
            hide(begun);
        }
        // Python writes each part of a host it cannot read in the letters of
        // domains: small ones, and the others behind them. A part without others
        // stays as it is. No host is longer.
        if !host.is_ascii() && host.len() < 254 {
            for part in host.split('.').skip_while(|part| !part.contains(':')) {
                let part = match part.is_ascii() {
                    true => part.to_owned(),
                    false => part.to_lowercase().chars().filter(char::is_ascii).collect(),
                };
                let secret = part.split_once(':').map_or(&*part, |(_, secret)| secret);
                if telling(secret) {
                    hide(&part);
                }
            }
        }
    }
    // Others call a file by the last piece of its address, and yt-dlp a page by
    // that without an ending.
    let whole = address.trim_end_matches('/');
    let piece = whole.rfind('/').map_or(0, |slash| slash + 1).max(start);
    // A sign or two may end another login, which would no longer look like one.
    if piece + 2 < at {
        let name = &whole[piece..];
        let name = name.rsplit_once('.').map_or(name, |(name, _)| name);
        hide(&address[piece..=at]);
        // The ending may begin in the name of the user or in the password.
        let shows = |secret: &str| if piece > colon { telling(secret) } else { !port(secret) };
        if name.contains('@') || name.get((colon + 1).saturating_sub(piece)..).is_some_and(shows) {
            let name = clean(&unescape(name));
            if piece <= colon || telling(&name) {
                hide(&name);
            }
        }
    }
    note(hidden);
}

fn note(mut hidden: Vec<Given>) {
    let mut known = given_so_far().write().unwrap_or_else(|e| e.into_inner());
    hidden.retain(|new| known.iter().all(|noted| noted.text != new.text));
    known.extend(hidden);
    known.sort_by_key(|noted| std::cmp::Reverse(noted.text.len()));
}

/// The address in a path, when mpv took a mistyped one in a list for a file
/// beside that list.
fn mistyped_in_path(path: &str) -> Option<&str> {
    let at = path.starts_with('/').then(|| path.find(":/")).flatten()?;
    let scheme = scheme_of(&path[..at]);
    hosted(scheme).then(|| &path[at - scheme.len()..])
}

/// Cut credentials and query strings out of the addresses in a message, so a
/// signed link reaches neither the screen nor a log.
pub fn redact(text: &str) -> String {
    let known = given_so_far().read().unwrap_or_else(|e| e.into_inner());
    let hidden = |text: String, whole: bool| {
        let known = known.iter().filter(|noted| noted.whole == whole);
        known.fold(text, |text, noted| {
            if text.contains(&noted.text) {
                text.replace(&noted.text, &noted.shown)
            } else {
                text
            }
        })
    };
    // A piece may begin or end the login of another address, whose rest nobody
    // would know for one without it. So the looks come before the pieces.
    let whole = hidden(text.to_owned(), true);
    hidden(among_words(&whole), false)
}

/// What `redact` does with an address nobody has given: it goes by its looks.
fn among_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut user = ahead(text, "@");
    let mut sign = ahead(text, "@");
    let mut space = ahead_by(text, |rest| rest.find(char::is_whitespace));
    while let Some(body) = rest.find("://").map(|at| at + 3) {
        let before = rest[..body - 3]
            .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || "+.-".contains(c))
            .chars()
            .next_back();
        // What stands between addresses is judged by itself, and an address by
        // the rules for addresses alone.
        let scheme = scheme_of(&rest[..body - 3]);
        without_logins(&rest[..body - 3 - scheme.len()], &mut out);
        out.push_str(scheme);
        out.push_str("://");
        rest = &rest[body..];
        let quote = before.filter(|c| matches!(c, '\'' | '"'));
        let closes = |i: usize| {
            let after = rest[i + 1..].chars().next();
            after.is_none_or(|c| c.is_whitespace() || ".,:;)".contains(c))
        };
        let ends = |from: usize| {
            let end = rest[from..].char_indices().find(|&(i, c)| match quote {
                Some(q) => c == q && closes(from + i),
                None => c.is_whitespace(),
            });
            end.map_or(rest.len(), |(i, _)| from + i)
        };
        let mut end = ends(0);
        // With an `@` in the same word the quote belongs to a password.
        let colon = rest.find(':').unwrap_or(rest.len());
        while colon < end
            && let here = text.len() - rest.len()
            && let at = sign(here + end)
            && at < space(here + end)
        {
            end = ends(at - here);
        }
        // What follows the colon is no port, so the password goes on behind
        // the space or the quote in it.
        // An address inside this one has a password of its own.
        let nested = |at: &usize| {
            let scheme = scheme_of(&rest[..*at]).len();
            crate::opening::network(&rest[*at - scheme..*at + 3])
        };
        let last_one = rest[..end].rfind("://");
        let known = last_one.filter(nested).map_or(0, |at| at + 3);
        // A scheme nobody knows may begin an address or belong to a password.
        for inner in [Some(known), last_one.map(|at| at + 3).filter(|at| *at != known)] {
            let Some(inner) = inner else { continue };
            let head = &rest[inner..rest[inner..end].find('/').map_or(end, |at| inner + at)];
            let start = text.len() - rest.len() + inner;
            let at = user(start + head.rfind('@').map_or(0, |at| at + 1)) - start + inner;
            // Behind the end of a word an address of its own may begin.
            let own = || rest[end..at].contains("://");
            if end < at && at < rest.len() && !own() {
                let last = head.rsplit('@').next().unwrap_or(head);
                let password = beside(last).is_some_and(|p| p.is_empty() || !port(p));
                // The name of the user may hold a space as well.
                // A number is a password when a user is named further on.
                // Without a path behind it, that is only the next word.
                let named = rest[end..at].ends_with(|c: char| !c.is_whitespace());
                let path = rest[at..ends(at)].contains('/');
                let near = path || rest[end..at].trim_start().find(char::is_whitespace).is_none();
                let number = inner + head.len() == end && last.contains(':') && named && near;
                let name = || inner + head.len() == end && rest[end..at].contains(':') && !rest[end..at].contains('/');
                // The password has an `@` and a space.
                let split = inner + head.len() == end && named && near && head.contains('@') && {
                    let user = head.split('@').next().unwrap_or(head);
                    beside(user).is_some()
                };
                // A user behind a domain, see `redact_address`.
                let above = if inner == 0 {
                    scheme
                } else {
                    scheme_of(&rest[..inner - 3])
                };
                let behind = named && near && behind_domain(above, head) && rest[inner + head.len()..end].contains(':');
                // A password that begins like a port and a path, with one space.
                // The name before it is no host then.
                let more = rest[end..at].trim_start_matches(|c: char| c.is_whitespace() || "'\",".contains(c));
                let one = !more.contains(char::is_whitespace);
                let user = |(name, digits): (&str, &str)| !name.contains(['.', '[']) && port(digits);
                let through = named && path && one && last.split_once(':').is_some_and(user);
                if password || number || split || behind || through || name() {
                    end = ends(at);
                    break;
                }
            }
        }
        redact_address(&rest[..end], &mut out);
        rest = &rest[end..];
    }
    without_logins(rest, &mut out);

    // A name cut from an address keeps the query without the scheme, and a
    // query with spaces goes on in the next words.
    let mut query = text.contains("://");
    out.split_inclusive(char::is_whitespace)
        .map(|word| {
            let word = &*disguised(word);
            let starts = |c: char| c == '?' || query && c == '&';
            let open = |at: usize| query && word[..at].contains('/') && !word[at..].starts_with("?…");
            match word.find(starts) {
                Some(at) if word[at..].contains('=') || file_query(word, at) || open(at) => {
                    query = true;
                    format!("{}?…{}", &word[..at], &word[word.trim_end().len()..])
                }
                _ => word.to_string(),
            }
        })
        .collect::<String>()
        .replace(|c| raw(c).is_some(), "\u{fffd}")
}

/// What stands before a `://` and can be a scheme.
fn scheme_of(before: &str) -> &str {
    let rest = before.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || "+.-".contains(c));
    &before[rest.len()..]
}

/// Text without an address in it, and without what looks like a user and a
/// password: an address somebody mistyped shows them where none has any.
fn without_logins(text: &str, out: &mut String) {
    let mut user = ahead(text, "@");
    let mut from = 0;
    // The word before ends like the beginning of an address.
    let mut begun = false;
    while from < text.len() {
        let rest = &text[from..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        if let Some((start, colon)) = login(word) {
            let same = word[colon..].rfind('@').map(|at| from + colon + at);
            let same = same
                .filter(|at| begun || marked(word) || addressed(&text[from + start..from + end], *at - from - start));
            // The password may go on behind a space.
            let later = || Some(user(from + end)).filter(|at| marked(word) && *at < text.len());
            if let Some(at) = same.or_else(later) {
                out.push_str(&word[..start]);
                out.push('…');
                from = at + 1;
                continue;
            }
        }
        begun = word.ends_with(":/");
        let space = rest[end..].chars().next().map_or(0, char::len_utf8);
        out.push_str(&rest[..end + space]);
        from += end + space;
    }
}

/// Whether a word has what only addresses have, right or mistyped.
fn marked(word: &str) -> bool {
    ["//", ":/", ":\\", "\\\\"].iter().any(|s| word.contains(s))
}

/// Whether a word without a mark is an address all the same, given its `@`. A
/// path, a title and `16:9@60Hz` are not.
fn addressed(word: &str, at: usize) -> bool {
    if word.starts_with(['/', '~', '.']) || word.starts_with("mailto:") {
        return false;
    }
    host_like(&word[at + 1..])
}

/// Whether a server is named there: with a path behind it, as an address in
/// numbers or with a domain. The last part of a domain begins with a letter, as
/// the endings of files do, which are told apart by their names.
fn host_like(host: &str) -> bool {
    if host.contains('/') || host.starts_with('[') {
        return true;
    }
    let end = host.find(|c: char| !c.is_alphanumeric() && !".-_".contains(c));
    let host = host[..end.unwrap_or(host.len())].trim_end_matches('.');
    let domain = |end: &str| end.len() > 1 && end.starts_with(char::is_alphabetic) && !file_ending(end);
    host.parse::<std::net::Ipv4Addr>().is_ok() || host.rsplit_once('.').is_some_and(|(_, end)| domain(end))
}

fn file_ending(end: &str) -> bool {
    const FILES: [&str; 16] = [
        "avi", "flv", "gif", "iso", "jpeg", "mov", "mts", "nfo", "pdf", "sub", "txt", "vob", "webp", "wma", "wmv",
        "zip",
    ];
    let end = end.to_ascii_lowercase();
    [&MEDIA[..], &BESIDE, &FILES]
        .iter()
        .any(|endings| endings.contains(&end.as_str()))
}

/// Whether this is the end of the name of a file, and no server.
fn names_a_file(name: &str) -> bool {
    !name.contains('/') && name.rsplit_once('.').is_some_and(|(_, end)| file_ending(end))
}

/// Where a user may begin in a word, and the first colon that is not the one of
/// a scheme or a port.
fn login(word: &str) -> Option<(usize, usize)> {
    let whole = word;
    let word = word.trim_end_matches([':', '.', ',', ';', ')', '\'', '"']);
    let scheme = word.find("://").filter(|at| scheme_of(&word[..*at]).len() == *at);
    let start = scheme.map_or(0, |at| at + 3);
    let host = &word[start..];
    let v6 = host.strip_prefix('[').and_then(|h| h.split_once(']'));
    let v6 = v6.filter(|(host, _)| host.parse::<std::net::Ipv6Addr>().is_ok());
    let skip = start + v6.map_or(0, |(host, _)| host.len() + 2);
    // A mistyped address has no port worth keeping.
    let broken = scheme.is_none() && marked(word);
    let last = word.rfind('@');
    let beside = |(at, _): (usize, &str)| {
        let after = &word[skip + at + 1..];
        if broken {
            // The first may be that of a scheme.
            let name = &word[..skip + at];
            // Only the first colon can be, so the rest is read once.
            let scheme = after.starts_with(['/', '\\'])
                && scheme_of(name).len() == name.len()
                && (last.is_none() || hosted(name) || name.eq_ignore_ascii_case("file"));
            return (!scheme).then_some(skip + at);
        }
        let after = after.trim_start_matches(|c: char| c.is_ascii_digit());
        let port = after.is_empty()
            || after.starts_with('/') && last.is_none_or(|last| last < skip + at)
            || scheme.is_some() && after.starts_with(['?', '#']) && last.is_none_or(|last| last < skip + at);
        (!port).then_some(skip + at)
    };
    let colon = word[skip..].match_indices(':').find_map(beside).or_else(|| {
        // A password that begins with a space, and no name of a file.
        let user = word
            .rsplit('/')
            .next()
            .filter(|user| !user.is_empty() && !user.contains('.'));
        let open = broken && !word.starts_with('/') && whole[word.len()..].starts_with(':');
        user.filter(|_| open).map(|_| word.len())
    })?;
    let first = word.find("://").map_or(0, |at| at + 3);
    Some((if colon >= first { first } else { start }, colon))
}

/// Whether the question mark at `at` ends the name of a file, as in `a.mkv?key`.
fn file_query(word: &str, at: usize) -> bool {
    let ext = word[..at]
        .rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_ascii_lowercase();
    (MEDIA.contains(&&*ext) || BESIDE.contains(&&*ext)) && word[at + 1..].starts_with(|c: char| c.is_alphanumeric())
}

/// A word without the credentials of an address that does not look like one:
/// it lost its scheme, or it is the value of a query in another address.
fn disguised(word: &str) -> std::borrow::Cow<'_, str> {
    let lower = word.to_ascii_lowercase();
    if let Some(at) = lower.find("%3a%2f%2f") {
        // What was hidden from `clean` until now.
        let plain = clean(&unescape(&word[at..]));
        let inner = plain.to_ascii_lowercase();
        // Whoever wraps an address more than twice hides something.
        if inner.contains("%3a%2f%2f") || inner.contains("%253a") {
            return format!("{}://…", &word[..at]).into();
        }
        let mut out = format!("{}://", &word[..at]);
        redact_address(&plain[3..], &mut out);
        return out.into();
    }
    if lower.contains("%253a%252f") {
        return "…".into();
    }
    if let Some(at) = word.find("//")
        && !word[..at].ends_with(|c: char| c == ':' || c == '/' || c.is_alphanumeric())
        && let Some(user) = word[at..].find('@')
        && word[at..at + user].contains(':')
    {
        let mut out = word[..at + 2].to_owned();
        redact_address(&word[at + 2..], &mut out);
        return out.into();
    }
    word.into()
}

fn port(text: &str) -> bool {
    text.bytes().all(|c| c.is_ascii_digit())
}

/// Whether a host follows the scheme. For yt-dlp a colon stands before the words
/// to look for.
fn hosted(scheme: &str) -> bool {
    scheme.eq_ignore_ascii_case("tls") || scheme != "ytdl" && crate::opening::network(&format!("{scheme}://"))
}

/// A host without what closes the sentence around it.
fn whole_host(host: &str) -> &str {
    let host = host.trim_end_matches([':', '.', ',', ';', ')', '\'', '"', '…']);
    // The bracket may be the one of IPv6.
    if host.contains('[') {
        host
    } else {
        host.trim_end_matches(']')
    }
}

/// Whether the user may stand behind the first slash, as in `smb://DOMAIN/me:`.
/// A server with a dot or a port in its name has only a path there.
fn behind_domain(scheme: &str, head: &str) -> bool {
    scheme.eq_ignore_ascii_case("smb") || !head.contains(['.', ':'])
}

/// Whether a port stands there and nothing that could belong to a password,
/// only what closes the address in the text around it.
fn port_and_more(text: &str) -> bool {
    let after = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let closed = after.len() < text.len() && after.starts_with(['"', '\'', '`', '<', '>', '|', ',', '”', '’', '»']);
    closed || !after.contains(char::is_alphanumeric)
}

/// What stands beside the host after a colon: a port, or the password of a user.
fn beside(head: &str) -> Option<&str> {
    let v6 = head.strip_prefix('[').and_then(|h| h.split_once(']'));
    let v6 = v6.filter(|(host, _)| {
        host.split('%')
            .next()
            .is_some_and(|h| h.parse::<std::net::Ipv6Addr>().is_ok())
    });
    match v6 {
        // No user is called that, so this is the host.
        Some((_, rest)) => rest.strip_prefix(':').filter(|beside| !port_and_more(beside)),
        None => head.split_once(':').map(|(_, beside)| beside),
    }
}

/// `find` for starts that only move forward, so a text is read once however
/// often it is asked. Gives the length when there is none.
fn ahead<'a>(text: &'a str, wanted: &'static str) -> impl FnMut(usize) -> usize + 'a {
    ahead_by(text, move |rest| rest.find(wanted))
}

fn ahead_by<'a>(text: &'a str, find: impl Fn(&str) -> Option<usize> + 'a) -> impl FnMut(usize) -> usize + 'a {
    let mut found: Option<usize> = None;
    move |from| {
        let known = found.filter(|at| *at >= from);
        let at = known.unwrap_or_else(|| find(&text[from..]).map_or(text.len(), |at| from + at));
        found = Some(at);
        at
    }
}

/// An address after its scheme, without user, password, query and fragment.
fn redact_address(address: &str, out: &mut String) {
    let mut slash = ahead(address, "/");
    let (mut mark, mut hash) = (ahead(address, "?"), ahead(address, "#"));
    let mut query = |from| mark(from).min(hash(from));
    let (mut user, mut another) = (ahead(address, "@"), ahead(address, "@"));
    // Each looks from its own place on, further ahead than the ones above.
    let (mut mark_after, mut hash_after) = (ahead(address, "?"), ahead(address, "#"));
    let (mut user_after, mut scheme_after) = (ahead(address, "@"), ahead(address, "://"));
    let mut scheme = ahead(address, "://");
    let mut from = 0;
    loop {
        let slash = slash(from);
        let head = &address[from..slash];
        let cut = query(from).min(slash) - from;
        let past = head[cut..].matches('@').count();
        if let Some((before, last)) = head[..cut].rsplit_once(':')
            && past > 0
        {
            // A password may hold `?` or `#`, and a query may hold `@`. Unless
            // only one reading is left, nothing of it is safe to show.
            if past > 1 || port(last) || before.contains('@') || last.contains('@') {
                out.push('…');
                return;
            }
        }
        // A user behind a domain, whose password may hold anything. The path of a
        // server may hold a colon and an `@` as well.
        // No host has such a port, so this is a password whose `@` is not there:
        // written in another way, or cut off.
        let scheme_here = scheme_of(out.strip_suffix("://").unwrap_or_default());
        if hosted(scheme_here)
            && user(from) == address.len()
            && beside(whole_host(&head[..cut])).is_some_and(|beside| !port_and_more(beside))
        {
            out.push('…');
            return;
        }
        let windows = behind_domain(scheme_here, head);
        // The slash may be the one of another address, which has its turn.
        let another_one = scheme_after(from) < slash;
        let next = scheme_after(slash).min(address.len());
        let path = &address[slash..mark_after(slash).min(hash_after(slash)).clamp(slash, next)];
        if !another_one
            && let Some(colon) = path.find(':').filter(|colon| slash + colon < next)
            && let at = user_after(slash + colon)
            && at < next
            && (windows || host_like(&address[at + 1..next]))
        {
            out.push('…');
            return;
        }
        // A password with an `@` and a `/`, or an `@` in the path or the query.
        if head.contains('@') && head[..cut].contains(':') {
            let next = another(slash);
            if next < scheme(from) {
                out.push('…');
                return;
            }
        }
        let host = if past > 0 && head[..cut].contains(':') || head[..cut].contains('@') {
            head.rfind('@').map(|at| from + at)
        } else if let Some(beside) = beside(&head[..cut])
            && user(from) < address.len()
            // A scheme, or a port before an address with a user of its own.
            && !(port(beside) && scheme(from) < user(from))
        {
            // A port and an `@` in the path, or a password with a `/` in it.
            // Only what is no port, with one `@` after it, can be told apart.
            let at = user(from);
            if port(beside) || beside.contains(':') || another(at + 1) < address.len() {
                out.push('…');
                return;
            }
            Some(at)
        } else {
            None
        };
        let shown = host.map_or(from, |at| at + 1);
        let end = query(shown);
        // Addresses inside the path carry their own credentials.
        let inner = scheme(shown);
        if inner < end {
            from = inner + 3;
            // Unless it is a password that begins with two slashes.
            let name = address[shown..inner].rfind('/').map_or(shown, |at| shown + at + 1);
            if !crate::opening::network(&address[name..from]) && user(from) < address.len() {
                out.push('…');
                return;
            }
            out.push_str(&address[shown..from]);
            continue;
        }
        out.push_str(&address[shown..end]);
        if end < address.len() {
            out.push_str("?…");
        }
        return;
    }
}

/// Tell the person at the shell. The terminal may be gone, and a failed write
/// must not end the program before it has saved its state.
pub fn complain(message: &str) {
    use std::io::Write as _;
    let _ = std::io::stderr().write_all(complaint(message).as_bytes());
}

pub fn complaint(message: &str) -> String {
    format!("kinetty: {}\n", safe(message))
}

/// A message from outside, fit for the screen and for a log. What `clean` takes
/// out could hide an address from `redact`, so it goes first.
pub fn safe(message: &str) -> String {
    redact(&clean(message))
}

/// Endings of lists, captions and pictures.
const BESIDE: [&str; 9] = ["ass", "jpg", "m3u", "m3u8", "mpd", "png", "srt", "ssa", "vtt"];

const MEDIA: [&str; 21] = [
    "3gp", "aac", "avi", "flac", "flv", "m2ts", "m4a", "m4v", "mka", "mkv", "mov", "mp3", "mp4", "mpeg", "mpg", "ogg",
    "ogv", "opus", "ts", "wav", "webm",
];

pub fn unescape(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let hex = |i: usize| tail.get(i).and_then(|b| char::from(*b).to_digit(16));
        if let (b'%', Some(high), Some(low)) = (byte, hex(0), hex(1)) {
            out.push((high * 16 + low) as u8);
            rest = &tail[2..];
        } else {
            out.push(byte);
            rest = tail;
        }
    }
    from_bytes(&out)
}

/// A short name for an address: the file when it names one, else the host.
pub fn address_name(address: &str) -> String {
    let Some((scheme, rest)) = address.split_once("://") else {
        // A path on this machine may hold anything. The rest was mistyped.
        let path = address.starts_with(['/', '.', '~']) && !address.starts_with("//");
        let address = match mistyped_in_path(address) {
            Some(address) => safe(address),
            None if path => clean(address),
            None => safe(address),
        };
        return address.rsplit('/').next().unwrap_or(&address).to_owned();
    };
    if scheme == "file" {
        return clean(&unescape(rest.rsplit('/').next().unwrap_or(rest)));
    }
    let mut shown = format!("{scheme}://");
    redact_address(rest, &mut shown);
    let shown = &shown[scheme.len() + 3..];
    // Where host and password cannot be told apart, what follows both can.
    let after = rest.rsplit('@').next().unwrap_or(rest);
    let query = rest[..rest.len() - after.len()].contains(['?', '#']);
    let after = &after[..after.find(['?', '#']).unwrap_or(after.len())];
    let rest = match shown.strip_suffix('…') {
        Some(known) if !known.ends_with('?') => after.find('/').filter(|_| !query).map_or("", |at| &after[at..]),
        _ => shown,
    };
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let file = unescape(path.rsplit('/').next().unwrap_or(path));
    let media = |ext: &str| MEDIA.contains(&ext.to_ascii_lowercase().as_str());
    if file
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && !stem.contains('?') && media(ext))
    {
        return clean(&file);
    }
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !name.starts_with('[') || name.ends_with(']') => (name, port),
        _ => (host, ""),
    };
    let named = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || ".-_[]:".contains(c));
    if named && port.chars().all(|c| c.is_ascii_digit()) {
        clean(host)
    } else {
        "Stream".into()
    }
}

/// The title of an item, unless mpv made it from a remote address; that one
/// becomes [`address_name`], without the query a signed link carries.
pub fn media_name(title: &str, path: &str) -> String {
    const LOCAL: [&str; 4] = ["file", "fd", "av", "memory"];
    let remote = path
        .split_once("://")
        .is_some_and(|(scheme, _)| !LOCAL.contains(&scheme));
    if remote {
        let plain = unescape(path);
        let plain = plain.split('\0').next().unwrap_or_default();
        // A title that repeats the end of the address may be a key in its path.
        if path.ends_with(title) || plain.ends_with(title) {
            return address_name(path);
        }
        return safe(title);
    }
    // A list may give a file the address it came from as its title.
    let plain = clean(title);
    let hidden = plain.to_ascii_lowercase().contains("%3a%2f%2f");
    if plain.contains("://") || hidden {
        safe(title)
    } else {
        plain
    }
}

/// Append a diagnostic line to `$KINETTY_TRACE` when it is set.
/// Tests read it to count commands; it never holds headers or signed links.
pub fn trace(line: &str) {
    use std::io::Write as _;
    if let Some(path) = std::env::var_os("KINETTY_TRACE")
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(f, "{}", safe(line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_of_several_characters_are_measured_and_cut_whole() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        for (text, wide) in [("لا", 2), ("👍🏽", 2), (family, 2), ("e\u{301}", 1), ("日本", 4)] {
            assert_eq!(width(text), wide, "{text}");
            let many = text.repeat(9);
            for max in 1..9 * wide {
                let (front, back) = (fit(&many, max, false), fit_end(&many, max, false));
                assert!(width(&front) <= max && width(&back) <= max, "{text} in {max}");
                let kept = front.strip_suffix('…').unwrap();
                assert!(many.starts_with(kept) && letters(kept).all(|(l, _)| letters(&many).any(|(m, _)| l == m)));
            }
            assert_eq!(fit(&many, 9 * wide, false), many);
        }
    }

    #[test]
    fn no_part_of_an_address_that_is_secret_shows() {
        let mut shown = 0;
        for scheme in ["http://", "tcp://", "edl://https://", "x://a:b://"] {
            for user in [
                "",
                "ZZ@",
                "ZZ:ZZ@",
                "ZZ:@",
                ":ZZ@",
                "ZZ:ZZ/ZZ@",
                "ZZ:ZZ?ZZ@",
                "ZZ:80:ZZ@",
                "ZZ:ZZ://ZZ@",
            ] {
                for host in ["h.example", "h.example:80", "[::1]:80"] {
                    for path in ["", "/", "/a:b/c", "/https://ZZ:ZZ@x/y", "/a://"] {
                        for query in [
                            "",
                            "?ZZ",
                            "?n=http://x",
                            "?ZZ://x",
                            "?a=ZZ&n=http://ZZ:ZZ@h/a",
                            "?ZZ/ZZ:ZZ",
                        ] {
                            for hash in ["", "#ZZ", "#q=ZZ&n=http://x", "#ZZ://?ZZ"] {
                                let address = format!("{scheme}{user}{host}{path}{query}{hash}");
                                let text = redact(&format!("no {address} here"));
                                assert!(!text.contains("ZZ"), "{address} shows as {text}");
                                assert!(text.starts_with("no ") && text.ends_with(" here"), "{text}");
                                shown += usize::from(text.contains("h.example"));
                            }
                        }
                    }
                }
            }
        }
        assert!(shown > 5000, "the host goes too in all but {shown}");
    }

    #[test]
    fn an_address_of_many_addresses_is_read_once() {
        // The time of this thread alone: others may keep the processor busy.
        let spent = || {
            let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: the call writes to the struct it is lent.
            assert_eq!(
                unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) },
                0
            );
            std::time::Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
        };
        for piece in [
            "x/://",
            "a://",
            "a:b/://",
            "x?/://",
            "u:p@h/://",
            "u:p/#@x/://",
            "u:p/?@x/://",
            "@',",
            ":a@',",
        ] {
            let long = format!("see 'https://{}end?key=secret", piece.repeat(200_000));
            let start = spent();
            given(&long["see '".len()..]);
            let shown = redact(&long);
            assert!(spent() - start < std::time::Duration::from_secs(2), "{piece}");
            assert!(!shown.contains("secret") && !shown.contains("u:p"), "{piece}");
        }
        // Many addresses, each in quotes of its own.
        for piece in [
            "\"http://h.example:80/seg.ts\",",
            "\"://:",
            "#\"://%://",
            "'a://b:",
            "http:/a:b ",
            ":1/",
            "a:80/x,",
            "a:/",
            "a:/@",
            "x/a:b@",
            "a:b\\\\ ",
        ] {
            let long = format!("[{}", piece.repeat(100_000));
            let start = spent();
            redact(&long);
            assert!(spent() - start < std::time::Duration::from_secs(2), "{piece}");
        }
    }

    #[test]
    fn clean_strips_escapes_and_bidi() {
        assert_eq!(clean("a\x1b[31mb\u{202e}c\td"), "a[31mbc d");
        assert_eq!(
            complaint("no \x1b]52;c;eA==\x07\u{202e}key"),
            "kinetty: no ]52;c;eA==key\n"
        );
    }

    #[test]
    fn clean_leaves_nothing_that_hides() {
        for c in "\u{61c}\u{200b}\u{200e}\u{200f}\u{2060}\u{2064}\u{feff}\u{ad}\u{e0001}\u{e0041}\u{e007f}".chars() {
            assert_eq!(clean(&format!("a{c}b")), "ab", "{c:?}");
        }
        assert_eq!(clean("a\u{2028}b\u{2029}c\u{200c}d"), "a b cd");
        let persian = "می\u{200c}خواهم";
        assert_eq!(clean(persian), persian);
        assert_eq!(safe("htt\u{200b}ps:\x07//me:p@cam/v"), "https://cam/v");
    }

    #[test]
    fn a_password_with_anything_in_it_does_not_show() {
        let addresses = [
            "ftp://John Smith:ZZ@host/film.mkv",
            "https://me@x.org:ZZ/ZZ@host/v.mkv",
            "https://me@x.org:ZZ ZZ@host/v.mkv",
            "https://me:ZZ@ZZ/ZZ@host/v.mkv",
            "http://host:8080?auth=a@b/ZZ.mp4",
            "https://ZZ:123/ZZ@host/v",
            "https://ZZ:/ZZ@host/v",
            "https://ZZ:123 ZZ@host/v",
            "https://ZZ:80:123/ZZ@host/v",
            "https://[ZZ:ZZ]/ZZ@host/v",
            "https://ZZ:ZZ/ZZ@ZZ@host/v",
            "https://ZZ:80/ZZ?ZZ@host/v",
            "'https://ZZ:ZZ' ZZ@host/file'",
            "https://ZZ:ZZ ZZ@host/file",
            "https%3A%2F%2FZZ%3AZZ%40host%2Fv",
            "https://proxy/?u=x https%3a%2f%2fZZ%3aZZ%40host",
            "https://proxy/https%3A%2F%2FZZ%3AZZ%40host",
            "https%253A%252F%252FZZ%253AZZ%2540host",
            "//ZZ:ZZ@host/v",
            "a.mkv?ZZ0123456789",
        ];
        for address in addresses {
            for text in [address.to_owned(), format!("Opening {address}: failed")] {
                let shown = redact(&text);
                assert!(!shown.contains("ZZ"), "{text} shows as {shown}");
            }
            let name = address_name(address.trim_matches('\''));
            assert!(
                !address.starts_with("https://") || !name.contains("ZZ"),
                "{address} is named {name}"
            );
        }
        for address in [
            "smb://DOMAIN/me:ZZ@nas/share/film.mkv",
            "smb://DOMAIN/me:ZZ ZZ@nas/share/film.mkv",
            "smb://John Smith:ZZ/ZZ@nas/film.mkv",
            "smb://me:ZZ://ZZ ZZ@h/film.mkv",
            "http:/me:ZZ@h/film.mkv",
            "http:/me:ZZ ZZ@h/film.mkv",
            "http:/me:ZZ?a=ZZ@h/film.mkv",
            "https//me:ZZ@h/film.mkv",
            "https:\\\\me:ZZ@h/film.mkv",
            "http:/ /me:ZZ@h/film.mkv",
            "http:///me:ZZ@h/film.mkv",
            "me:ZZ@h/film.mkv",
            "me:123@h/film.mkv",
            "http://h/My Films/a?ZZ",
        ] {
            for text in [address.to_owned(), format!("kinetty: {address}: no such file")] {
                let shown = redact(&text);
                assert!(
                    !shown.contains("ZZ") && !shown.contains("123"),
                    "{text} shows as {shown}"
                );
            }
        }
        assert!(!address_name("http://127.0.0.1:8000/@me?d=/&k=ZZ&e=.mp4").contains("ZZ"));
        for text in [
            "av://lavfi:testsrc failed",
            "http://[::1]:80/a@b",
            "really?yes",
            "https://h:80/a b@c",
            "https://h/@me/a:b",
            "Again from 1:02:03",
            "/films/Talk 12:30.mkv: no such file",
        ] {
            assert_eq!(redact(text), text);
        }
        for sign in ["%1b]52;c;aGk=%07", "%0akinetty:", "%e2%80%ae", "%c2%9b", "%e2%80%8b"] {
            let shown = safe(&format!("no x%3A%2F%2Fh/{sign}tail"));
            assert_eq!(clean(&shown), shown, "{sign}");
        }
        for name in [
            "Vol.2?Yes.mkv",
            "What.If?s01.mkv: no such file",
            "what?.mkv",
            "Episode 1: Q&A.mkv",
        ] {
            assert_eq!(safe(name), name);
        }
        assert_eq!(address_name("https://h.example:80/@me/film.mkv"), "film.mkv");
    }

    #[test]
    fn a_mistyped_address_has_no_name_with_a_secret() {
        for address in [
            "http:/me:ZZ@cam.example",
            "http:/cdn.example/a.mkv?token=ZZ",
            "me:ZZ@cam.example",
        ] {
            assert!(!address_name(address).contains("ZZ"), "{}", address_name(address));
        }
        for title in ["http:\u{200b}//me:ZZ@host/v", "https%3A%2F%2Fme%3AZZ%40host/v"] {
            let name = media_name(title, "/films/a.mkv");
            assert!(!name.contains("ZZ"), "{title} shows as {name}");
        }
        assert_eq!(address_name("/films/Show:Pilot@home.mkv"), "Show:Pilot@home.mkv");
        for name in ["Show:Pilot@home.mkv", "Show:Pilot@home.iso"] {
            assert_eq!(address_name(name), name);
        }
        assert!(!address_name("//me:ZZ@host.example").contains("ZZ"));
        for title in ["AC//DC: Live @Wembley", "Why?=Because", "Live at 21:00@O2.Arena"] {
            assert_eq!(media_name(title, "/films/a.mkv"), title);
        }
    }

    #[test]
    fn a_name_is_cut_between_letters() {
        for (address, name) in [
            ("http://127.0.0.1:8000/@me?title=日本", "Stream"),
            ("http://h:80/a@b?é", "Stream"),
            ("http://h:80/a@b#é", "Stream"),
            ("http://me:1?@h?日", "Stream"),
            ("http://h:80/@me/film.mkv?token=abcdefghijklmnopqrstuvwxyz", "film.mkv"),
            ("http://127.0.0.1:8000/live/me@x.com/1.ts?name=Télé", "1.ts"),
        ] {
            assert_eq!(address_name(address), name, "{address}");
        }
    }

    #[test]
    fn a_password_somebody_mistyped_does_not_show() {
        for address in [
            "http:/me:ZZ @host/film.mkv",
            "http://[::1]:8096/v.mp4 me:ZZ@nas/share",
            "http://[::1]:8096/a failed for rtsp//me:ZZ@cam/live",
            "see http://a.example:80/ then //me@x.org:ZZ/ ZZ@nas",
            "[me:ZZ@host.example]",
            "<me:ZZ@host.example>",
            "`me:ZZ@host.example`",
            "“me:ZZ@host.example”",
            "me:ZZ@host.example!",
            "me:ZZ@host.example;transport=tcp",
            "me:ZZ@cam.example.com?channel=1",
            "me:ZZ@host.xn--p1ai",
            "me:ZZ@nas.home2",
            "me:ZZ@[::ffff:10.0.0.1]",
            "http://proxy.example/http:/me:ZZ@origin.example/x",
            "http://proxy.example/me:ZZ@origin.example/x",
            "http://proxy.example//me:ZZ@origin.example/x",
            "http://DOM.corp/me:ZZ@host.example",
            "cifs://corp.example/me:ZZ@nas/share",
            "http://proxy/https://me:ZZ%40host/film.mkv",
            "http://proxy/https://me:ZZ",
            "edl://https://me:ZZ%40host/film.mkv",
            "tls://me:ZZ",
            "https%3A%2F%2Fme%3AZZ%2540host%2Fv",
            "https://proxy/https%3A%2F%2Fme%3AZZ",
            "https://me:123/ZZ ZZ@host/file",
            "'https://me:123/ZZ', ZZ@host/file'",
            "me:1234/ZZ@cam.example/film.mkv",
            "me:/ZZ@cam.example/film.mkv",
            "http:\\me:ZZ@host",
            "me:ZZ@10.0.0.1",
            "me:ZZ@cam.example:554",
            "smb://corp.example/me:ZZ#ZZ@nas/film.mkv",
            "'http://h.example/x': GET /api?token=ZZ@ZZ",
            "smb://WORKGROUP/john:ZZ#ZZ@nas/share/film.mkv",
            "smb://WORKGROUP/john:ZZ?ZZ@nas/share/film.mkv",
            "smb://WORKGROUP/john:2026/ZZ@nas/share/film.mkv",
            "http:/me:ZZ@proxy/http://origin/film.mkv",
            "https//me:ZZ@host/play?next=https://other/x",
            "http:/me:#ZZ@host/film.mkv",
            "http:/me:?ZZ@host/film.mkv",
            "http:/me:/ZZ@host/film.mkv",
            "me:#ZZ@host/film.mkv",
            "https//me:#ZZ@host/film.mkv",
            "http:/me:12#ZZ@host/film.mkv",
            "http:/me:2026/ZZ@host/film.mkv",
            "http:/me:1234 ZZ@host/film.mkv",
            "http:/me: ZZ@host/film.mkv",
            "http://me:P@ZZ ZZ@host/film.mkv",
            "smb://me:P@ZZ ZZ@nas/share/film.mkv",
            "http://proxy/tls://me:12 ZZ@cam/live",
            "http://proxy/?url=tls://me:1234 ZZ@cam",
            "file:///a,tls://me@x:ZZ ZZ@h",
            "http://nas:80 failed http://me@x.org:ZZ ZZ@h/film.mkv",
            "http://me:ZZ%40host/film.mkv",
            "http://me:ZZ\u{ff20}host/film.mkv",
            "http://me:ZZ",
            "me:ZZ@cam.example",
        ] {
            for text in [address.to_owned(), format!("[ffmpeg] {address}: failed")] {
                let shown = redact(&text);
                assert!(!shown.contains("ZZ"), "{text} shows as {shown}");
            }
        }
    }

    #[test]
    fn an_address_the_player_was_given_hides_its_password_among_words() {
        for (address, shown) in [
            ("http://me:12 ZZ ZZ@cam", "http://…cam"),
            ("http://me:12 ZZ  ZZ@cam/live", "http://…cam/live"),
            ("rtsp://me:ZZ: ZZ?ZZ@ZZ @cam/live", "rtsp://…"),
            ("me:ZZ ZZ@cam/live", "…cam/live"),
            ("me:12 ZZ@cam.example", "…cam.example"),
            ("me:ZZ/ZZ ZZ@10.0.0.1/a.mkv", "…10.0.0.1/a.mkv"),
            ("http://me:ZZ:12/x@cam", "http://…cam"),
            ("http://me:ZZ:/x@cam", "http://…cam"),
            ("http://me:ZZ@cam", "http://cam"),
            ("http://me:ZZ.ZZ/ZZ.ZZ@cam", "http://cam"),
            ("http://me:#ZZ@nas", "http://…nas"),
            ("http://me:2024#ZZ@192.168.1.10", "http://…192.168.1.10"),
            ("http://me:?ZZ@nas.local:8080/", "http://…"),
            ("http://me:ZZ ZZ://@cam", "http://…cam"),
            ("me:ZZ@nas", "…nas"),
            ("http://proxy.example/http:/me:ZZ@nas", "http://…nas"),
            ("http://proxy/http:/me:ZZ ZZ@nas", "http://…nas"),
            ("http://proxy.example/http:/me:ZZ: ZZ ZZ@nas/a", "http://…nas/a"),
        ] {
            given(address);
            let (name, host) = (address.rsplit('/').next(), address.split('/').nth(2));
            for part in [name, host].into_iter().flatten() {
                let said = redact(&format!("[generic] {part}: no such host '{part}'"));
                assert!(!said.contains("ZZ") && said.contains(" no such host"), "{said}");
            }
            for (before, behind) in [
                ("", ""),
                ("", ": no such file"),
                ("Opening '", "' failed: no such host"),
                ("/home/me/", " and http://nas:80 too"),
            ] {
                let text = format!("{before}{address}{behind}");
                let (got, want) = (redact(&text), format!("{before}{shown}{behind}"));
                assert_eq!(got, want, "{address}");
            }
        }
    }

    #[test]
    fn a_piece_of_one_login_leaves_another_whole() {
        given("http://moe:ZZ/x@cam");
        for text in [
            "http:/moe:ZZ ZZ@h/film.mkv",
            "http://moe:ZZ/ZZ@h.example",
            "http://moe:ZZ ZZ@h/a",
        ] {
            assert!(!redact(text).contains("ZZ"), "{}", redact(text));
        }
    }

    #[test]
    fn pieces_of_a_password_show_in_no_letters() {
        for (address, said) in [
            ("http://me:pässZZqw#1@cam", "'xn--me:psszzqw-jcb' is no host"),
            ("http://me:zzqwk.é/x@cam", "'me:zzqwk.xn--9ca' is no host"),
            ("http://me:Qzzwk.é?x@cam", "'me:Qzzwk.xn--9ca' is no host"),
            ("http://me:Qzzwl.2024é/x@cam", "'me:Qzzwl.xn--2024-epa' is no host"),
            ("http://mia:zzqwp@cam/live", "Invalid login 'mia:zzqwp'"),
            ("http://me:é zzqwm/x@cam", "Host 'xn--me: zzqwm-d7a' is none"),
            ("http://me:zzqwn:12#x@cam", "'me:zzqwn:12' is no host"),
            ("http://me:zzqwo:/x@cam", "no port: 'zzqwo:'"),
        ] {
            given(address);
            assert!(!redact(said).contains("zz"), "{}", redact(said));
        }
    }

    #[test]
    fn an_address_without_a_password_is_given_and_stays() {
        for address in [
            "/films/Interview: me @home/a b.mkv",
            "/films//Act 1: Rise@Dawn.mkv",
            "Talk 1: Ada@MIT/keynote.mkv",
            "Chapter 1: Me @ Large.m4b",
            "Episode 2: Live @ Pompeii",
            "Meeting 12:30 @ office",
            "Re:Zero @ 1080p",
            "http://hut:8096/Videos/Talk @ Google/01.mkv",
            "ytdl://ytsearch:Boiler Room @ Berlin",
            "http://shed.example:8098/My Films/Act 1: Rise@Dawn.mkv",
            "./Act 1: Rise@Dawn/film.mkv",
            "Act 1: Rise @Dawn.mkv",
            "file:///films/Act 1: Rise@Dawn/film.mkv",
            "https://h.example/wiki/Talk:Foo@bar",
            "http://box:8097/My Films/a.mkv",
            "http://box.example:8097/@me/film.mkv",
            "-",
        ] {
            let before = redact(address);
            given(address);
            assert_eq!(redact(address), before);
        }
        // Nor does one that has a password, or could have, take other words along.
        given("http://a.rossi:ZZ@nas");
        given("http://me:ZZ/b.c@nas");
        given("http://loft.example:8099/play?user=a@b.com&next=https://x/y");
        for text in [
            "Playback failed: a b c",
            "http://loft.example:8099/film.mkv",
            "Live: Me saved at 30 past, Boiler Room is closed",
        ] {
            assert_eq!(redact(text), text);
        }
        assert!(!address_name("/lists/http:/me:ZZ@nas").contains("ZZ"));
    }

    #[test]
    fn what_stands_behind_a_query_is_no_host() {
        for address in [
            "https://cam:8080/live?token=ZZ@ZZ",
            "https://cam.example:8080/live?token=ZZ@ZZ",
            "https://cam:8080?token=ZZ@ZZ",
            "https://cam.example/live?t=12:30&token=ZZ@ZZ",
            "https://ann:ZZ@cam.example/live?token=ZZ@ZZ",
        ] {
            given(address);
            for text in [address.to_owned(), format!("Opening '{address}' failed")] {
                assert!(!redact(&text).contains("ZZ"), "{}", redact(&text));
            }
        }
        assert!(!redact("Invalid login 'ann:ZZ'").contains("ZZ"));
    }

    #[test]
    fn a_login_of_a_few_signs_hides_without_its_host() {
        given("http://admin:1234@cam/live");
        given("http://root:zz@cam/live");
        assert_eq!(redact("no login 'admin:1234', 'root:zz'"), "no login '…', '…'");
    }

    #[test]
    fn an_address_takes_no_other_words_along() {
        given("http://barn.example:8097/@me/film.mkv");
        given("http://barn:8097/users/@me/film.mkv");
        given("http://me:top/%00.xyz@cam");
        given("http://me:top/%00a.xyz@cam");
        for text in [
            "http://barn.example:8097/other.mkv",
            "http://barn:8097/users/other.mkv",
            "a b c",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn a_sign_behind_a_host_makes_no_login() {
        for address in [
            "http://cam1:8080/live.m3u8?token=ab@cd&hmac=ZZ",
            "http://jelly:8096/video.mp4?k=ab@cd",
            "http://portal:8000/get.php?user=john@mail.com&pass_word=ZZ",
            "http://stage:8000/Concerts/Live@Wembley/01.mp4",
            "http://ann:ZZ@cam2/main.m3u8?token=ab@ZZ",
        ] {
            given(address);
            assert!(!redact(&format!("Opening {address}")).contains("ZZ"));
            let bare = address.rsplit('/').next().unwrap();
            assert!(!redact(&format!("GET {bare}")).contains("ZZ"), "{}", redact(bare));
        }
        given("rtsp://me:kq/1@cam");
        assert!(!redact("ben:ZZ1@nas.local/film.mkv: no such file").contains("ZZ"));
        assert!(!redact("ben:ZZ1@cam/film.mkv: no such file").contains("ZZ"));
        for text in [
            "Live stream ended; delivery failed, no video track, main menu, remaining 3 min",
            "http://cam1:8080/live.m3u8",
            "http://stage:8000/Concerts/Live Aid.mkv: not found",
            "Write to johnny1@example.com",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn a_password_with_a_sign_and_a_path_in_it_stays_whole() {
        for address in [
            "http://una:P@ZZ/ZZ@nas1.local/film.mkv",
            "ftp://una:Pub@ZZ/3x@nas2.local/film.mkv",
            "smb://una:@ZZ/x9@nas3.local/film.mkv",
            "rtsp://una:P@ZZ#ZZ@nas4.local/film.mkv",
            "rtsp://una:Pq@ZZ?ZZ@nas5.local/film.mkv",
            "http://una:pw1@proxy1.example/fetch/ben:ZZ@nas6",
            "http://[fd00::5]:8096/video.mp4?k=ab@cd&hmac=ZZ",
        ] {
            given(address);
            let bare = address.split_once("://").unwrap().1;
            let last = address.rsplit('/').next().unwrap();
            for said in [address, bare, last] {
                let shown = redact(&format!("Failed to open {said}."));
                assert!(!shown.contains("ZZ"), "{shown}");
            }
        }
        given("http://jolly:8096//Videos/video.mp4?k=ab@cd&hmac=ZZ");
        given("rtsp://una:kq/123@cam9");
        assert!(!redact("ben:ZZ123@nas.local/film.mkv: no such file").contains("ZZ"));
        assert_eq!(redact("no video track"), "no video track");
    }

    #[test]
    fn what_only_looks_like_a_password_stays() {
        for text in [
            "http://127.0.0.1:8000/live.m3u8 failed; see help@host.example/faq",
            "rtsp://cam.example:554/stream: timeout, ask admin@corp.example/it",
            "http://nas:8096/v.mp4: decoding 1920x1080@30000/1001",
            "Opening http://h.example:8080/v.mp4 with mpv@0.39/lavf",
            "Failed to open 'https://h.example/v.mp4': no decoder for 1920x1080@60",
            "Failed to recognize file format of 'https://www.youtube.com/@SomeChannel/live'.",
            "[https://cdn.example/npm/hls.js@1.5.0/a.m3u8]",
            "url=https://h.example/@a",
            "http://[::1]/film.mkv",
            "rtsp://[fe80::1%25eth0]/stream1",
            "udp://[ff02::1]",
            "[http://[::1]:80]",
            "ytdl://ytsearch:lofi",
            "<http://h.example:8080>",
            "{\"url\":\"http://h.example:8080\"}",
            "<BaseURL>http://h.example:80</BaseURL>",
            "http://h.example:80! `http://h.example:80` “http://h.example:80”",
            "https://h.example/wiki/Talk:Foo@bar",
            "https://h.example/films/Show:Pilot@home.mkv",
            "Show:Pilot@home.srt",
            "Cover:art@2x.png",
            "Show:S01E01@team.wmv",
            "16:9@59.94Hz",
            "Act 1:Rise@Dawn",
            "Interview:@jack",
            "16:9@60Hz",
            "mailto:info@example.com",
            "/films/Show:Pilot@home.mkv: no such file",
            "Clip saved to /home/u/Show:Pilot@home 00.01.02.000.mp4",
            "https://en.wikipedia.org/wiki/File:Foo.jpg failed, see @help",
            "http://nas:80 failed for /films/Me @home.mkv",
            "http://h:80 refused the connection, see admin@example.com",
            "(see http://h:80), or http://[::1]:80: no",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn a_name_that_is_not_utf8_comes_back_whole_and_shows_a_mark() {
        let names: [&[u8]; 4] = [
            b"caf\xe9.mkv",
            b"\xff\x80\xc3",
            "é\u{10f7e9}\u{10f77f}.mkv".as_bytes(),
            "葬送.mkv".as_bytes(),
        ];
        for name in names {
            assert_eq!(to_bytes(&from_bytes(name)), name, "{name:?}");
        }
        assert_eq!(from_bytes("葬送.mkv".as_bytes()), "葬送.mkv");
        let text = from_bytes(b"caf\xe9.mkv");
        assert_eq!(clean(&text), "caf\u{fffd}.mkv");
        assert_eq!(redact(&text), "caf\u{fffd}.mkv");
        assert_eq!(unescape("caf%E9.mkv"), text);
    }

    #[test]
    fn short_forms_for_the_screen() {
        for (tag, shown) in [
            ("jpn", "ja"),
            ("GER", "de"),
            ("deu", "de"),
            ("pt-BR", "pt-BR"),
            ("und", ""),
            ("en", "en"),
        ] {
            assert_eq!(language(tag), shown);
        }
        for (v, shown) in [
            (0.0, "0 s"),
            (-0.0001, "0 s"),
            (0.1, "+0.1 s"),
            (-1.25, "-1.25 s"),
            (10.0, "+10 s"),
        ] {
            assert_eq!(seconds(v), shown);
        }
        assert_eq!(fit_end("save /home/films/shot.png", 14, false), "…ilms/shot.png");
        assert_eq!(fit_end("葬送のフリーレン", 6, false), "…レン");
        assert_eq!(fit_end("abc", 3, false), "abc");
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(from_home(&home.join("Pictures/a.png")), "~/Pictures/a.png");
        assert_eq!(from_home(std::path::Path::new("/tmp/a.png")), "/tmp/a.png");
    }

    #[test]
    fn fit_respects_wide_characters() {
        let s = "葬送のフリーレン";
        assert_eq!(width(s), 16);
        let cut = fit(s, 9, false);
        assert!(width(&cut) <= 9, "{cut}");
        assert!(cut.ends_with('…'));
        assert_eq!(fit("short", 10, true), "short");
        assert_eq!(fit("abcdefgh", 6, true), "abc...");
    }

    #[test]
    fn redaction_hides_credentials_and_signed_queries() {
        for (text, shown) in [
            ("plain text", "plain text"),
            ("what? a = b", "what? a = b"),
            (
                "open https://cdn.x/v.m3u8?token=abc failed",
                "open https://cdn.x/v.m3u8?… failed",
            ),
            (
                "Opening 'https://cdn.x/v.ts?k=a b&t=c' for reading",
                "Opening 'https://cdn.x/v.ts?…' for reading",
            ),
            (
                "url=\"https://x/it's.mkv?k=1\", next",
                "url=\"https://x/it's.mkv?…\", next",
            ),
            ("rtsp://me:pw@cam.local/live#t=1", "rtsp://cam.local/live?…"),
            ("https://me:p@w@x.org", "https://x.org"),
            (
                "https://proxy/https://me:pw@x.org/a?k=1 end",
                "https://proxy/https://x.org/a?… end",
            ),
            ("a.mkv?ticket=abc: Not found\n", "a.mkv?… Not found\n"),
            (
                "https://cdn.x/a.srt?name=My Subs&token=s end",
                "https://cdn.x/a.srt?… Subs?… end",
            ),
            ("rtsp://admin:s#1@cam/live", "rtsp://cam/live"),
            ("rtsp://admin:s?1@cam/live?t=1", "rtsp://cam/live?…"),
            ("https://cdn.x:443?u=a@b", "https://…"),
            ("edl://https://me:s@cdn.x/v.mkv", "edl://https://cdn.x/v.mkv"),
            ("fish & chips = lunch", "fish & chips = lunch"),
            ("Q&A=questions", "Q&A=questions"),
            ("https://bob:20#pw@cam/live", "https://…"),
            ("http://cam:8080?token=ab@zz9secret", "http://…"),
            ("http://me:pw@cam?sig=ab@zz9secret", "http://…"),
            ("http://cam?to=ab@zz9secret", "http://cam?…"),
            ("https://bob:p/w@cam/live", "https://cam/live"),
            ("https://proxy/https://me:p?w@cam/a", "https://proxy/https://cam/a"),
            ("two http://a/?x=1 http://b/?y=2", "two http://a/?… http://b/?…"),
            ("open https://bob:12 p/w@cam/live", "open https://cam/live"),
        ] {
            assert_eq!(redact(text), shown);
        }
    }

    #[test]
    fn streams_are_named_without_their_keys() {
        for (address, name) in [
            ("https://me:pw@cdn.x/films/Night%20train.mkv?key=s", "Night train.mkv"),
            ("https://cdn.x:8443/hls/master.m3u8?key=s", "cdn.x:8443"),
            ("https://cdn.x/watch?v=s", "cdn.x"),
            ("https://cdn.x/a%3Fkey=s.mkv", "cdn.x"),
            ("http://[::1]:80/live", "[::1]:80"),
            ("http://[::1]/live", "[::1]"),
            ("edl://%30%https://cdn.x/live?key=s", "Stream"),
            ("http://me:p/w@cdn.x/live", "cdn.x"),
            ("file:///films/a%20b.mkv", "a b.mkv"),
        ] {
            assert_eq!(address_name(address), name);
        }
        let signed = "https://cdn.x/a.mkv?key=x%2Fsecret";
        assert_eq!(media_name("secret", signed), "a.mkv");
        assert_eq!(media_name("a.mkv?key=x%2Fsecret", signed), "a.mkv");
        assert_eq!(media_name("", signed), "a.mkv");
        assert_eq!(media_name("Night train", signed), "Night train");
        assert_eq!(media_name("Alien", "https://cdn.x/films/Alien.mkv"), "Alien");
        assert_eq!(media_name("3f9a8b7c", "https://cdn.x/d/3f9a8b7c"), "cdn.x");
        assert_eq!(media_name("master.m3u8", "https://cdn.x/a/master.m3u8"), "cdn.x");
        assert_eq!(media_name("what?.mkv", "/films/what?.mkv"), "what?.mkv");
        assert_eq!(media_name("lavfi:testsrc", "av://lavfi:testsrc"), "lavfi:testsrc");
    }

    #[test]
    fn clocks_round_trip() {
        assert_eq!(clock(754.9), "12:34");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(parse_clock("12:34"), Some(754.0));
        assert_eq!(parse_clock("1:02:05"), Some(3725.0));
        assert_eq!(parse_clock("90.5"), Some(90.5));
        assert_eq!(parse_clock("1:75"), None);
        assert_eq!(parse_clock(""), None);
        assert_eq!(parse_clock("a:b"), None);
    }

    #[test]
    fn no_address_shows_its_password_or_its_query() {
        const HIDDEN: &str = "zz9";
        let parts = ["a", "7", ":", "/", "@", "?", "#", "&", "=", "%40", "'", "\"", ".", "é"];
        let schemes = ["http", "rtsp", "edl://https", "https://proxy/https", "ytdl"];
        let around = [
            "",
            "Opening '",
            "'",
            " failed",
            "url=",
            "\"",
            ", ",
            "(",
            " two http://b/ ",
        ];
        crate::fuzz::written(20_000, &["x"], &["x"], |_, dice| {
            let [before, behind, name, start, end] =
                [&around[..], &around, &parts[..2], &parts, &parts].map(|from| dice.text(from, 3));
            let (scheme, path) = (dice.pick(&schemes), dice.text(&["a", "/", ".", "7"], 4));
            let address = match dice.below(2) {
                0 => [scheme, "://u", &name, ":", &start, HIDDEN, &end, "@", "cdn.x/", &path].concat(),
                _ => format!("{scheme}://cdn.x/{path}?k{name}={HIDDEN}{end}"),
            };
            let text = format!("{before}{address}{behind}");
            let shown = redact(&text);
            assert!(!shown.contains(HIDDEN), "{text}\n{shown}");
        });
    }
}
