//! Semantic styles inherited by a panel's widgets.

use crate::ColorDepth;
use ratatui::style::{Color, Modifier, Style};

/// Assign a meaning to a widget instead of baking colors into its builder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    #[default]
    Inherit,
    Text,
    Muted,
    Accent,
    Success,
    Warning,
    Error,
    Border,
    Surface,
    Focus,
    Selection,
}

/// A theme is opt-in. The default retains the terminal palette and the
/// traditional reversed selection. Explicit widget styles take precedence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    styles: [Style; Role::Selection as usize + 1],
}

impl Default for Theme {
    fn default() -> Self {
        let mut theme = Self {
            styles: [Style::default(); Role::Selection as usize + 1],
        };
        theme = theme.with(
            Role::Selection,
            Style::default().add_modifier(Modifier::REVERSED),
        );
        theme
    }
}

impl Theme {
    pub fn with(mut self, role: Role, style: Style) -> Self {
        self.styles[role as usize] = style;
        self
    }

    pub fn style(&self, role: Role) -> Style {
        self.styles[role as usize]
    }

    /// A portable palette with readable monochrome emphasis for status and focus.
    pub fn terminal(depth: ColorDepth) -> Self {
        let mut theme = Self::default()
            .with(Role::Muted, Style::default().add_modifier(Modifier::DIM))
            .with(Role::Border, Style::default().fg(Color::DarkGray))
            .with(Role::Focus, Style::default().add_modifier(Modifier::BOLD));
        for (role, color, emphasis) in [
            (Role::Success, Color::Green, Modifier::BOLD),
            (Role::Accent, Color::Cyan, Modifier::UNDERLINED),
            (
                Role::Warning,
                Color::Yellow,
                Modifier::BOLD | Modifier::UNDERLINED,
            ),
            (Role::Error, Color::Red, Modifier::BOLD | Modifier::REVERSED),
        ] {
            theme = theme.with(
                role,
                if depth == ColorDepth::Monochrome {
                    Style::default().add_modifier(emphasis)
                } else {
                    Style::default().fg(color)
                },
            );
        }
        theme.adapted(depth)
    }

    /// Adapt the semantic palette once when choosing a theme. Application-owned
    /// Ratatui spans and explicitly styled widgets keep their original colors.
    pub fn adapted(mut self, depth: ColorDepth) -> Self {
        for style in &mut self.styles {
            style.fg = style.fg.and_then(|color| adapt(color, depth));
            style.bg = style.bg.and_then(|color| adapt(color, depth));
        }
        if depth == ColorDepth::Monochrome {
            let selection = &mut self.styles[Role::Selection as usize];
            *selection = selection.add_modifier(Modifier::REVERSED);
        }
        self
    }
}

const NAMED: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];

fn rgb(index: u8) -> [u8; 3] {
    match index {
        7 => [192; 3],
        8 => [128; 3],
        0..=15 => [1, 2, 4].map(|mask| {
            if index & mask == 0 {
                0
            } else if index < 8 {
                128
            } else {
                255
            }
        }),
        16..=231 => [36, 6, 1].map(|scale| match (index - 16) / scale % 6 {
            0 => 0,
            level => 55 + level * 40,
        }),
        _ => [8 + (index - 232) * 10; 3],
    }
}

fn adapt(color: Color, depth: ColorDepth) -> Option<Color> {
    let range = match depth {
        ColorDepth::TrueColor => return Some(color),
        ColorDepth::Monochrome => return None,
        ColorDepth::Ansi256 => 16..=255,
        ColorDepth::Ansi16 => 0..=15,
    };
    let target = match color {
        Color::Rgb(r, g, b) => [r, g, b],
        Color::Indexed(i) if depth == ColorDepth::Ansi16 => rgb(i),
        _ => return Some(color),
    };
    let index = range.min_by_key(|&index| {
        rgb(index)
            .into_iter()
            .zip(target)
            .map(|(a, b)| u32::from(a.abs_diff(b)).pow(2))
            .sum::<u32>()
    })?;
    Some(if depth == ColorDepth::Ansi16 {
        NAMED[usize::from(index)]
    } else {
        Color::Indexed(index)
    })
}
