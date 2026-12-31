//! What each part of the interface looks like in the colours of the theme.

use ratatui::style::{Color as TColor, Modifier, Style};

use super::Part;
use crate::app::App;
use crate::config::{Color, Palette, Rgb, mix, raise};
use crate::halo::{MUTED, PLAIN, QUIET, WORDS};

/// Colour roles; the theme maps them to colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The colour of a theme, on the panel and on the row under the cursor.
    Swatch(Color),
    RowSwatch(Color),
    Text,
    Muted,
    Accent,
    /// The first row of a panel, the name of a group of rows, and what a
    /// search found in a line.
    Title,
    Heading,
    Match,
    /// The row under the cursor, and the edge and words that stand out on it.
    Row,
    RowAccent,
    RowDanger,
    RowMatch,
    /// Waiting for data, or a doubtful state.
    Warning,
    Danger,
    /// The line between the picture and a panel, and the one under its title.
    Edge,
    /// The timeline: its cells, a spoken line, the one under the cursor, the
    /// letter of a mark and the play head.
    Line(Part),
    Tick(Part),
    Chosen,
    Mark,
    Head,
}

/// The colour of each cell of the timeline.
pub fn line_colours(app: &App) -> Vec<Rgb> {
    let (palette, layout) = (app.palette(), &app.ui.layout);
    let bar = layout.bar.unwrap_or_default();
    let colour = |(col, role): (u16, &Role)| {
        let film = layout.film().is_some_and(|film| film.contains((col, bar.y).into()));
        let look = if film {
            on_film(&palette, *role)
        } else {
            style(&palette, false, *role, false)
        };
        match look.fg {
            Some(TColor::Rgb(r, g, b)) => [r, g, b],
            _ => palette.accent,
        }
    };
    (bar.x..).zip(&layout.line).map(colour).collect()
}

/// On the film text is always light, whatever the terminal is, and has no
/// ground. A halo darkens the picture where it is too bright for that.
pub(super) fn on_film(p: &Palette, role: Role) -> Style {
    let least = match role {
        Role::Line(Part::Buffered | Part::Rest) | Role::Tick(Part::Buffered | Part::Rest) => QUIET,
        Role::Text | Role::Heading | Role::Chosen | Role::Mark => PLAIN,
        Role::Muted | Role::Warning => MUTED,
        _ => WORDS,
    };
    let bright = |c: TColor| match c {
        TColor::Rgb(r, g, b) => {
            let [r, g, b] = raise([r, g, b], least);
            TColor::Rgb(r, g, b)
        }
        other => other,
    };
    // The block a mark has elsewhere would lie under the halo.
    let role = if role == Role::Mark { Role::Heading } else { role };
    let look = style(p, false, role, false);
    look.fg(look.fg.map_or(TColor::Reset, bright))
}

pub(super) fn style(p: &Palette, nc: bool, role: Role, panel: bool) -> Style {
    if nc {
        let plain = Style::default();
        return match role {
            Role::Row | Role::RowAccent | Role::RowSwatch(_) | Role::Mark => plain.add_modifier(Modifier::REVERSED),
            Role::RowMatch => plain.add_modifier(Modifier::REVERSED | Modifier::BOLD | Modifier::UNDERLINED),
            Role::Match => plain.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            Role::Title
            | Role::Accent
            | Role::Warning
            | Role::Heading
            | Role::Head
            | Role::Chosen
            | Role::Line(Part::Played | Part::Loop)
            | Role::Tick(Part::Played | Part::Loop) => plain.add_modifier(Modifier::BOLD),
            Role::Danger => plain.add_modifier(Modifier::BOLD | Modifier::REVERSED),
            Role::RowDanger => plain.add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
            Role::Line(Part::Rest) => plain.add_modifier(Modifier::DIM),
            Role::Text | Role::Muted | Role::Edge | Role::Line(_) | Role::Tick(_) | Role::Swatch(_) => plain,
        };
    }
    let rgb = |[r, g, b]: Rgb| TColor::Rgb(r, g, b);
    let on = |fg: Rgb, bg: Rgb| Style::default().fg(rgb(fg)).bg(rgb(bg));
    let base = |fg: Rgb| {
        if panel {
            on(fg, p.panel)
        } else {
            Style::default().fg(rgb(fg))
        }
    };
    let bold = |fg: Rgb| base(fg).add_modifier(Modifier::BOLD);
    match role {
        Role::Swatch(Color::Rgb(r, g, b)) => base([r, g, b]),
        Role::RowSwatch(Color::Rgb(r, g, b)) => on([r, g, b], p.row),
        Role::Swatch(Color::Terminal) | Role::Text => base(p.text),
        Role::Muted => base(p.muted),
        Role::Accent => base(p.accent),
        Role::Title => bold(p.accent),
        Role::Heading | Role::Chosen => bold(p.text),
        Role::Head => bold(p.accent),
        Role::Match => base(p.accent).add_modifier(Modifier::UNDERLINED),
        Role::Warning => base(p.warning),
        Role::Danger => base(p.danger),
        Role::Edge => base(mix(p.muted, p.panel, 2, 5)),
        Role::Row | Role::RowSwatch(Color::Terminal) => on(p.text, p.row),
        Role::RowAccent => on(p.accent, p.row),
        Role::RowDanger => on(p.danger, p.row),
        Role::RowMatch => on(p.accent, p.row).add_modifier(Modifier::UNDERLINED),
        Role::Line(Part::Played | Part::Loop) | Role::Tick(Part::Played | Part::Loop) => base(p.accent),
        Role::Line(Part::Buffered) => base(mix(p.accent, p.panel, 4, 5)),
        Role::Line(Part::Rest) => base(mix(mix(p.accent, p.muted, 1, 2), p.panel, 5, 8)),
        Role::Tick(_) => base(p.muted),
        Role::Mark => on(p.panel, p.accent).add_modifier(Modifier::BOLD),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_colour_what_differs_still_looks_different() {
        let p = crate::config::Theme::default().palette(None, None);
        let look = |role| style(&p, true, role, false);
        assert_ne!(look(Role::Line(Part::Buffered)), look(Role::Line(Part::Rest)));
        for other in [Role::Accent, Role::Warning, Role::Text, Role::Match, Role::Row] {
            assert_ne!(look(Role::Danger), look(other));
        }
        for other in [Role::Row, Role::RowMatch, Role::RowAccent] {
            assert_ne!(look(Role::RowDanger), look(other));
        }
    }
}
