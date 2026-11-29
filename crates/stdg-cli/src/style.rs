//! ANSI colors for terminal output; off for pipes and with `NO_COLOR`.

use std::io::IsTerminal as _;

/// `--color`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ColorChoice {
    /// When stdout is a terminal and `NO_COLOR` is unset.
    #[default]
    Auto,
    Always,
    Never,
}

/// Paints text when colors are on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Style {
    on: bool,
}

/// Colors given to layers, in order.
const PALETTE: [&str; 6] = ["36", "35", "33", "34", "32", "96"];

impl Style {
    pub(crate) fn new(choice: ColorChoice) -> Self {
        let on = match choice {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => {
                std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
            }
        };
        Self { on }
    }

    fn paint(self, codes: &str, text: &str) -> String {
        if self.on {
            format!("\x1b[{codes}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub(crate) fn heading(self, text: &str) -> String {
        self.paint("1;4", text)
    }

    pub(crate) fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    pub(crate) fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    pub(crate) fn warn(self, text: &str) -> String {
        self.paint("33", text)
    }

    /// The color of layer number `n`.
    pub(crate) fn layer(self, n: usize, text: &str) -> String {
        self.paint(PALETTE[n % PALETTE.len()], text)
    }

    /// Layer color, bold.
    pub(crate) fn layer_bold(self, n: usize, text: &str) -> String {
        self.paint(&format!("1;{}", PALETTE[n % PALETTE.len()]), text)
    }
}

/// Visible width, without ANSI codes.
pub(crate) fn width(text: &str) -> usize {
    let mut n = 0;
    let mut in_code = false;
    for c in text.chars() {
        match (in_code, c) {
            (false, '\x1b') => in_code = true,
            (true, 'm') => in_code = false,
            (false, _) => n += 1,
            _ => {}
        }
    }
    n
}

/// `text` padded with spaces to `cols` visible columns.
pub(crate) fn pad(text: &str, cols: usize) -> String {
    format!("{text}{}", " ".repeat(cols.saturating_sub(width(text))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_ignores_colors() {
        let s = Style { on: true };
        assert_eq!(width(&s.layer(1, "proton")), 6);
        assert_eq!(width(&pad(&s.bold("ab"), 5)), 5);
        assert_eq!(Style { on: false }.heading("x"), "x");
    }
}
