//! Downloads and long setup steps seen in a launch's output, for the
//! download indicator: Conty fetching and installing the host's NVIDIA driver
//! (`Downloading the Nvidia driver 580.95.05...`, then `curl -#` bars), or
//! any other `curl -#` bar the wrapped command prints; and `stdgames run`
//! installing the game and its packages first.
//!
//! Pure: [`Activity::line`] reads one line and says what changed.

/// What a launch is busy with besides the game, shown by the indicator.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Activity {
    /// What it does ("Downloading the NVIDIA driver 580.95.05"); empty: nothing.
    pub label: String,
    /// 0..1, or `None` while unknown.
    pub progress: Option<f32>,
}

/// What one line of output means for the indicator.
#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    /// Not about a download: log it as usual.
    Other,
    /// A progress bar redraw: log it in place of the previous one.
    Progress,
    /// A step started or ended: log it as usual.
    Step,
}

impl Activity {
    /// Whether something is in progress.
    pub fn active(&self) -> bool {
        !self.label.is_empty()
    }

    /// Reads one line (without its end) and updates the activity.
    pub fn line(&mut self, text: &str) -> Seen {
        let text = text.trim();
        if let Some((names, progress)) = install_line(text) {
            self.label = format!("{INSTALL}{names}");
            self.progress = progress;
            return Seen::Progress;
        }
        if let Some(bar) = curl_bar(text) {
            if !self.active() {
                "Downloading".clone_into(&mut self.label);
            }
            self.progress = match bar {
                Bar::Percent(p) => Some((p / 100.0).clamp(0.0, 1.0)),
                Bar::Unknown => None,
            };
            return Seen::Progress;
        }
        if let Some(version) = text
            .strip_prefix("Downloading the Nvidia driver ")
            .map(|rest| rest.trim_end_matches('.').trim())
        {
            self.label = if version.is_empty() {
                "Downloading the NVIDIA driver".into()
            } else {
                format!("Downloading the NVIDIA driver {version}")
            };
            self.progress = None;
            return Seen::Step;
        }
        if text.starts_with("Installing the Nvidia driver") {
            "Installing the NVIDIA driver".clone_into(&mut self.label);
            self.progress = None;
            return Seen::Step;
        }
        if text.starts_with("Copying Nvidia libraries from the host system") {
            "Copying the NVIDIA libraries".clone_into(&mut self.label);
            self.progress = None;
            return Seen::Step;
        }
        let ends = [
            "The driver installed successfully",
            "Failed to install the driver",
            "Failed to extract the driver",
            "Failed to download the driver",
            "Failed to copy Nvidia libraries",
            "Nvidia libraries not found on the host system",
        ];
        if ends.iter().any(|end| text.starts_with(end)) {
            *self = Self::default();
            return Seen::Step;
        }
        // Another line after a bare `curl -#` bar or an install: that
        // download is over. Conty's own steps end with their own lines above.
        if self.label == "Downloading" || self.label.starts_with(INSTALL) {
            *self = Self::default();
        }
        // The copy prints nothing when it is done: the next line ends it.
        if self.label == "Copying the NVIDIA libraries" {
            *self = Self::default();
        }
        Seen::Other
    }
}

/// The label of an install, before the names.
const INSTALL: &str = "Downloading files: ";

/// `downloading repo + proton-1: 34% (1.2 GB / 3.5 GB, 30.1 MB/s)`, or
/// `...: checking` while the size is unknown, as `stdgames run` prints it.
fn install_line(text: &str) -> Option<(&str, Option<f32>)> {
    let (names, state) = text.strip_prefix("downloading ")?.split_once(": ")?;
    if state == "checking" {
        return Some((names, None));
    }
    let (percent, _) = state.split_once("% (")?;
    let percent: f32 = percent.parse().ok()?;
    Some((names, Some((percent / 100.0).clamp(0.0, 1.0))))
}

/// A `curl -#` progress bar.
enum Bar {
    /// `####       31.2%`.
    Percent(f32),
    /// The `#=#=#`/`-=O=-` animation, before the size is known.
    Unknown,
}

fn curl_bar(text: &str) -> Option<Bar> {
    if text.is_empty() {
        return None;
    }
    let (bar, percent) = match text.rsplit_once(char::is_whitespace) {
        Some((bar, last)) if last.ends_with('%') => (bar.trim_end(), Some(last)),
        _ if text.ends_with('%') => ("", Some(text)),
        _ => (text, None),
    };
    if let Some(percent) = percent {
        if !bar.chars().all(|c| c == '#') {
            return None;
        }
        let value = percent.trim_end_matches('%').trim().parse::<f32>().ok()?;
        return Some(Bar::Percent(value));
    }
    // The animation: only `#`, `=`, `O`, `-` and spaces, with a `#` or `O`.
    let animation = text
        .chars()
        .all(|c| matches!(c, '#' | '=' | 'O' | '-' | ' '))
        && text.contains(['#', 'O'])
        && text.len() >= 3;
    animation.then_some(Bar::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conty_nvidia_download() {
        let mut a = Activity::default();
        assert_eq!(a.line("Found Nvidia driver 580.95.05"), Seen::Other);
        assert!(!a.active());
        assert_eq!(
            a.line("Downloading the Nvidia driver 580.95.05..."),
            Seen::Step
        );
        assert_eq!(a.label, "Downloading the NVIDIA driver 580.95.05");
        assert_eq!(a.progress, None);
        assert_eq!(a.line("#=#=#"), Seen::Progress);
        assert_eq!(a.progress, None);
        assert_eq!(
            a.line("##########                                                  14.3%"),
            Seen::Progress
        );
        assert!((a.progress.unwrap() - 0.143).abs() < 1e-4);
        assert_eq!(a.label, "Downloading the NVIDIA driver 580.95.05");
        assert_eq!(a.line("#### 100.0%"), Seen::Progress);
        assert_eq!(
            a.line("Installing the Nvidia driver, please wait..."),
            Seen::Step
        );
        assert_eq!(a.label, "Installing the NVIDIA driver");
        assert_eq!(a.progress, None);
        assert_eq!(a.line("The driver installed successfully"), Seen::Step);
        assert!(!a.active());
    }

    #[test]
    fn a_failed_download_ends_it() {
        let mut a = Activity::default();
        a.line("Downloading the Nvidia driver 550.1...");
        a.line("Failed to download the driver");
        assert!(!a.active());
    }

    #[test]
    fn a_bare_curl_bar_is_a_download() {
        let mut a = Activity::default();
        assert_eq!(a.line("  0.0%"), Seen::Progress);
        assert_eq!(a.label, "Downloading");
        assert_eq!(a.line("######## 50%"), Seen::Progress);
        assert_eq!(a.progress, Some(0.5));
        assert_eq!(a.line("game: started"), Seen::Other);
        assert!(!a.active());
    }

    #[test]
    fn an_install_before_the_game_is_a_download() {
        let mut a = Activity::default();
        assert_eq!(
            a.line("downloading repo + proton-1: checking"),
            Seen::Progress
        );
        assert_eq!(a.label, "Downloading files: repo + proton-1");
        assert_eq!(a.progress, None);
        let line = "downloading repo: 34% (1.2 GB / 3.5 GB, 30.1 MB/s)";
        assert_eq!(a.line(line), Seen::Progress);
        assert_eq!(a.label, "Downloading files: repo");
        assert_eq!(a.progress, Some(0.34));
        assert_eq!(a.line("launching repo (steam)"), Seen::Other);
        assert!(!a.active());
        assert_eq!(a.line("downloading something else"), Seen::Other);
    }

    #[test]
    fn ordinary_lines_are_not_bars() {
        for line in [
            "command: conty.sh ./game",
            "INFO stdgames: launching repo (default)",
            "--------",
            "load 50%",
            "# comment 3%",
            "",
        ] {
            let mut a = Activity::default();
            assert_eq!(a.line(line), Seen::Other, "{line:?}");
            assert!(!a.active(), "{line:?}");
        }
    }
}
