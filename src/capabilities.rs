//! Terminal feature hints that applications can use to choose rendering and input fallbacks.

use crate::terminal_io::KeyboardSupport;

/// The color palette an application should use, respecting `NO_COLOR`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorDepth {
    Monochrome,
    Ansi16,
    Ansi256,
    TrueColor,
}

/// A conservative terminal profile. Optional protocols need a positive signal because
/// unsupported escape sequences can show up as text in the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalCapabilities {
    pub colors: ColorDepth,
    /// Only a keyboard query can establish support for the Kitty keyboard protocol.
    pub keyboard: KeyboardSupport,
    /// OSC 8 hyperlinks.
    pub hyperlinks: bool,
    /// Mouse input is available to the application. Regular sessions leave it to the shell.
    pub mouse: bool,
    pub bracketed_paste: bool,
    /// DEC private mode 2026.
    pub synchronized_updates: bool,
    pub kitty_graphics: bool,
    pub iterm2_graphics: bool,
    /// Width and height of a single cell in pixels, when reported by the terminal.
    pub cell_pixels: Option<(u16, u16)>,
}

impl TerminalCapabilities {
    /// Reads environment hints without writing to the terminal or consuming input.
    /// Use [`crate::terminal_io::TerminalSession::capabilities`] for negotiated input and cell size.
    pub fn detect() -> Self {
        Self::detect_with(|name| std::env::var(name).ok())
    }

    /// Builds a profile from a supplied environment, for example that of a remote terminal.
    pub fn detect_with(variable: impl Fn(&str) -> Option<String>) -> Self {
        let value = |name| {
            variable(name)
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        };
        let present = |name| !value(name).is_empty();
        let term = value("TERM");
        let program = value("TERM_PROGRAM");
        let dumb = matches!(term.as_str(), "dumb" | "unknown");
        let multiplexed = term.starts_with("screen")
            || term.starts_with("tmux")
            || ["TMUX", "STY", "ZELLIJ"].into_iter().any(present);
        // A multiplexer can inherit the outer terminal's identity without forwarding its protocols.
        let direct = !dumb && !multiplexed;
        let kitty_graphics = direct
            && (matches!(program.as_str(), "kitty" | "ghostty" | "wezterm")
                || matches!(term.as_str(), "xterm-kitty" | "xterm-ghostty" | "wezterm")
                || ["KITTY_WINDOW_ID", "GHOSTTY_RESOURCES_DIR", "WEZTERM_PANE"]
                    .into_iter()
                    .any(present));
        let iterm2_graphics = direct && (program == "iterm.app" || present("ITERM_SESSION_ID"));
        let synchronized_updates = kitty_graphics
            || iterm2_graphics
            || (direct && (term.starts_with("alacritty") || program == "alacritty"));
        let hyperlinks =
            synchronized_updates || (direct && (program == "vscode" || present("WT_SESSION")));
        let colors = if dumb || variable("NO_COLOR").is_some_and(|s| !s.is_empty()) {
            ColorDepth::Monochrome
        } else if matches!(value("COLORTERM").as_str(), "truecolor" | "24bit")
            || term.ends_with("-direct")
            || kitty_graphics
            || iterm2_graphics
        {
            ColorDepth::TrueColor
        } else if term.contains("256color") {
            ColorDepth::Ansi256
        } else if !term.is_empty() || hyperlinks {
            ColorDepth::Ansi16
        } else {
            ColorDepth::Monochrome
        };
        let interactive = !dumb
            && (hyperlinks || multiplexed || term.starts_with("xterm") || term.starts_with("rxvt"));
        Self {
            colors,
            keyboard: KeyboardSupport::Unknown,
            hyperlinks,
            mouse: interactive,
            bracketed_paste: interactive,
            synchronized_updates,
            kitty_graphics,
            iterm2_graphics,
            cell_pixels: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(vars: &[(&str, &str)]) -> TerminalCapabilities {
        TerminalCapabilities::detect_with(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn color_hints_respect_terminal_limits_and_opt_out() {
        use ColorDepth::*;
        for (term, colorterm, no_color, expected) in [
            ("dumb", "truecolor", "", Monochrome),
            ("xterm", "", "", Ansi16),
            ("screen-256color", "", "", Ansi256),
            ("xterm-256color", "24BIT", "", TrueColor),
            ("xterm-direct", "truecolor", "0", Monochrome),
        ] {
            let caps = profile(&[
                ("TERM", term),
                ("COLORTERM", colorterm),
                ("NO_COLOR", no_color),
            ]);
            assert_eq!(caps.colors, expected, "{term}");
        }
    }

    #[test]
    fn profiles_distinguish_input_from_direct_terminal_protocols() {
        let basic = profile(&[("TERM", "xterm-256color")]);
        assert!(basic.mouse && basic.bracketed_paste);
        assert!(!basic.hyperlinks && !basic.synchronized_updates);

        let kitty = profile(&[("TERM", "xterm-kitty"), ("NO_COLOR", "1")]);
        assert_eq!(kitty.colors, ColorDepth::Monochrome);
        assert!(kitty.hyperlinks && kitty.synchronized_updates && kitty.kitty_graphics);
        assert_eq!(kitty.keyboard, KeyboardSupport::Unknown);
        assert_eq!(kitty.cell_pixels, None);

        let iterm = profile(&[("TERM_PROGRAM", "iTerm.app")]);
        assert!(iterm.iterm2_graphics && !iterm.kitty_graphics);

        let pane = profile(&[("TERM", "tmux-256color"), ("KITTY_WINDOW_ID", "3")]);
        assert!(pane.mouse && pane.bracketed_paste);
        assert!(!pane.hyperlinks && !pane.synchronized_updates && !pane.kitty_graphics);

        let dumb = profile(&[("TERM", "dumb"), ("TERM_PROGRAM", "iTerm.app")]);
        assert!(!dumb.mouse && !dumb.bracketed_paste && !dumb.hyperlinks && !dumb.iterm2_graphics);
    }
}
