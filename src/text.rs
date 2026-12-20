//! Display text: untrusted strings cleaned for the terminal, widths and times.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Remove control characters (including ESC) so metadata cannot drive the
/// terminal. Tabs and newlines become spaces.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' | '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            // Bidi overrides and isolates can reorder surrounding UI text.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Cut to at most `max` columns, ending with an ellipsis when cut.
pub fn fit(s: &str, max: usize, ascii: bool) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let ell = if ascii { "..." } else { "…" };
    let budget = max.saturating_sub(width(ell));
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        out.push(c);
    }
    if max >= width(ell) {
        out.push_str(ell);
    }
    out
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

/// Append a diagnostic line to `$KINETTY_TRACE` when it is set.
/// Tests read it to count commands; it never holds headers.
pub fn trace(line: &str) {
    use std::io::Write as _;
    if let Some(path) = std::env::var_os("KINETTY_TRACE")
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_escapes_and_bidi() {
        assert_eq!(clean("a\x1b[31mb\u{202e}c\td"), "a[31mbc d");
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
}
