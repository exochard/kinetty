//! What each part of the interface looks like in the colours of the theme.

use ratatui::style::{Color as TColor, Modifier, Style};

use super::Part;
use crate::app::App;
use crate::config::{Color, Palette, Rgb, mix};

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
    let palette = app.palette();
    let colour = |role: &Role| match style(&palette, false, *role, false).fg {
        Some(TColor::Rgb(r, g, b)) => [r, g, b],
        _ => palette.accent,
    };
    app.ui.layout.line.iter().map(colour).collect()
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
