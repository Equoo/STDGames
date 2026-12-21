//! Plays videos in the window: Slint has no video element, so `ffmpeg`
//! decodes, writes raw RGBA frames to a pipe and plays the sound itself
//! (`-f pulse`). A reader thread shows each frame at its time; the sound
//! card paces the sound, so both stay together. Pause stops the process
//! (SIGSTOP): neither side moves until it continues.
//!
//! Steam's trailers are HLS streams: the master playlist is read here to pick
//! one variant (near 720p) and its audio, because ffmpeg alone opens every
//! variant first, which takes seconds.

use std::{
    cell::RefCell,
    io::{BufRead as _, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use slint::{ComponentHandle as _, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};

use crate::{AppWindow, Player, images};

/// Frames are at most this wide, at the video's aspect ratio.
const MAX_WIDTH: u32 = 960;
const FPS: f64 = 30.0;
/// The variant height to pick in an HLS stream.
const TARGET_HEIGHT: u32 = 720;

/// The playback, owned by the UI thread.
struct Playback {
    child: Child,
    /// Shared with its reader thread.
    clock: Arc<Clock>,
    ambient: bool,
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.clock.cancel();
        // Continued first: a stopped process does not act on SIGKILL until then.
        signal(&self.child, libc::SIGCONT);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// When each frame is due, paused or not.
struct Clock {
    state: Mutex<ClockState>,
    changed: Condvar,
}

struct ClockState {
    /// When frame 0 is (was) due, pauses left out; set by the first frame.
    zero: Option<Instant>,
    paused_at: Option<Instant>,
    cancelled: bool,
}

impl Clock {
    fn new() -> Self {
        Self {
            state: Mutex::new(ClockState {
                zero: None,
                paused_at: None,
                cancelled: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn set(&self, f: impl FnOnce(&mut ClockState)) {
        if let Ok(mut state) = self.state.lock() {
            f(&mut state);
        }
        self.changed.notify_all();
    }

    fn cancel(&self) {
        self.set(|s| s.cancelled = true);
    }

    fn pause(&self) {
        self.set(|s| {
            s.paused_at.get_or_insert_with(Instant::now);
        });
    }

    fn resume(&self) {
        self.set(|s| {
            if let (Some(at), Some(zero)) = (s.paused_at.take(), s.zero.as_mut()) {
                *zero += at.elapsed();
            }
        });
    }

    /// Waits until frame `n` is due; `false` once cancelled.
    fn wait_for(&self, n: u64) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let zero = *state.zero.get_or_insert_with(Instant::now);
        let due = zero + Duration::from_secs_f64(n as f64 / FPS);
        loop {
            if state.cancelled {
                return false;
            }
            let wait = if state.paused_at.is_some() {
                Duration::from_millis(250)
            } else {
                // A pause moves `zero`.
                let due = state
                    .zero
                    .map_or(due, |zero| zero + Duration::from_secs_f64(n as f64 / FPS));
                match due.checked_duration_since(Instant::now()) {
                    Some(wait) if !wait.is_zero() => wait,
                    _ => return true,
                }
            };
            state = match self.changed.wait_timeout(state, wait) {
                Ok((state, _)) => state,
                Err(_) => return false,
            };
        }
    }
}

thread_local! {
    static PLAYBACK: RefCell<Option<Playback>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

/// Bumped by every start and stop: what an older playback's threads post is
/// dropped.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Wires the `Player` global's callbacks.
pub fn install(ui: &AppWindow) {
    WINDOW.with(|w| *w.borrow_mut() = Some(ui.as_weak()));
    let player = ui.global::<Player>();
    player.on_play(|url, ambient| play(&url, ambient, 0.0));
    player.on_toggle(toggle);
    player.on_stop(stop);
    player.on_seek(|fraction| {
        let Some(ui) = window() else { return };
        let player = ui.global::<Player>();
        let duration = player.get_duration();
        let url = player.get_url();
        let ambient = PLAYBACK.with(|p| p.borrow().as_ref().is_some_and(|p| p.ambient));
        if duration > 0.0 && !url.is_empty() {
            play(
                &url,
                ambient,
                f64::from(fraction.clamp(0.0, 1.0) * duration),
            );
        }
    });
}

fn window() -> Option<AppWindow> {
    WINDOW.with(|w| w.borrow().as_ref().and_then(slint::Weak::upgrade))
}

/// Stops the video, if one plays.
pub fn stop() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    PLAYBACK.with(|p| p.borrow_mut().take());
    if let Some(ui) = window() {
        let player = ui.global::<Player>();
        player.set_url(SharedString::new());
        player.set_state(SharedString::new());
        player.set_frame(Image::default());
        player.set_position(0.0);
        player.set_duration(0.0);
    }
}

/// Pause, continue, or play again once ended.
fn toggle() {
    let Some(ui) = window() else { return };
    let player = ui.global::<Player>();
    match player.get_state().as_str() {
        "playing" => PLAYBACK.with(|p| {
            if let Some(p) = p.borrow().as_ref() {
                p.clock.pause();
                signal(&p.child, libc::SIGSTOP);
                player.set_state("paused".into());
            }
        }),
        "paused" => PLAYBACK.with(|p| {
            if let Some(p) = p.borrow().as_ref() {
                signal(&p.child, libc::SIGCONT);
                p.clock.resume();
                player.set_state("playing".into());
            }
        }),
        "ended" | "error" => {
            let url = player.get_url();
            if !url.is_empty() {
                play(&url, false, 0.0);
            }
        }
        _ => {}
    }
}

/// Plays `url` from `start` seconds: with sound, or muted and looping when
/// `ambient` (Steam's description videos).
fn play(url: &str, ambient: bool, start: f64) {
    stop();
    let generation = GENERATION.load(Ordering::SeqCst);
    let Some(ui) = window() else { return };
    let player = ui.global::<Player>();
    player.set_url(url.into());
    player.set_state("loading".into());
    player.set_position(start as f32);
    let url = url.to_owned();
    // Reading the HLS playlist is a request: off the UI thread.
    thread::spawn(move || {
        let inputs = inputs(&url);
        post(generation, move |_| {
            match spawn(&inputs, ambient, start, !ambient) {
                Ok(child) => started(child, ambient, start, generation, !ambient, inputs),
                Err(error) => failed(&error),
            }
        });
    });
}

/// Runs `f` on the UI thread if no other playback started meanwhile.
fn post(generation: u64, f: impl FnOnce(&Player<'_>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(ui) = window() {
            f(&ui.global::<Player>());
        }
    });
}

fn failed(error: &str) {
    eprintln!("video: {error}");
    if let Some(ui) = window() {
        let player = ui.global::<Player>();
        player.set_state("error".into());
        player.set_error(error.into());
    }
}

/// The ffmpeg inputs for `url`: one, or an HLS variant and its audio.
pub fn inputs(url: &str) -> Vec<String> {
    if is_hls(url)
        && let Some(variant) = hls_variant(url)
    {
        return variant;
    }
    vec![url.to_owned()]
}

fn is_hls(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url
            .split(['?', '#'])
            .next()
            .and_then(|path| path.rsplit_once('.'))
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("m3u8"))
}

/// The variant nearest [`TARGET_HEIGHT`] of an HLS master playlist, and its
/// audio when separate; `None` when it is not a master playlist.
fn hls_variant(url: &str) -> Option<Vec<String>> {
    let body = images::agent()
        .ok()?
        .get(url)
        .call()
        .ok()?
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .ok()?;
    let (video, audio) = pick_variant(&body)?;
    Some(
        [Some(video), audio]
            .into_iter()
            .flatten()
            .map(|uri| join(url, &uri))
            .collect(),
    )
}

/// `(video URI, audio URI)` from a master playlist's text.
fn pick_variant(playlist: &str) -> Option<(String, Option<String>)> {
    let mut audio_groups: Vec<(String, String)> = Vec::new();
    let mut variants: Vec<(u32, Option<String>, String)> = Vec::new();
    let mut lines = playlist.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if let Some(attrs) = line.strip_prefix("#EXT-X-MEDIA:") {
            if hls_attr(attrs, "TYPE").as_deref() == Some("AUDIO")
                && let (Some(group), Some(uri)) =
                    (hls_attr(attrs, "GROUP-ID"), hls_attr(attrs, "URI"))
            {
                audio_groups.push((group, uri));
            }
        } else if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let height = hls_attr(attrs, "RESOLUTION")
                .and_then(|r| r.split_once('x').and_then(|(_, h)| h.parse().ok()))
                .unwrap_or(0);
            if let Some(uri) = lines.find(|l| !l.is_empty() && !l.starts_with('#')) {
                variants.push((height, hls_attr(attrs, "AUDIO"), uri.to_owned()));
            }
        }
    }
    let (_, group, uri) = variants
        .into_iter()
        .min_by_key(|(height, _, _)| height.abs_diff(TARGET_HEIGHT))?;
    let audio = group.and_then(|group| {
        audio_groups
            .into_iter()
            .find(|(g, _)| *g == group)
            .map(|(_, uri)| uri)
    });
    Some((uri, audio))
}

/// `KEY=value` or `KEY="value"` in an HLS attribute list.
fn hls_attr(attrs: &str, key: &str) -> Option<String> {
    let mut rest = attrs;
    while !rest.is_empty() {
        let (name, after) = rest.split_once('=')?;
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            let end = quoted.find('"')?;
            (&quoted[..end], quoted[end + 1..].trim_start_matches(','))
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (&after[..end], after[end..].trim_start_matches(','))
        };
        if name.trim() == key {
            return Some(value.to_owned());
        }
        rest = next;
    }
    None
}

/// `uri` relative to the playlist at `base`.
fn join(base: &str, uri: &str) -> String {
    if uri.contains("://") {
        return uri.to_owned();
    }
    let base = base.split(['?', '#']).next().unwrap_or(base);
    if let Some(path) = uri.strip_prefix('/') {
        let origin_end = base
            .find("://")
            .and_then(|i| base[i + 3..].find('/').map(|j| i + 3 + j))
            .unwrap_or(base.len());
        return format!("{}/{path}", &base[..origin_end]);
    }
    let dir = base.rsplit_once('/').map_or(base, |(dir, _)| dir);
    format!("{dir}/{uri}")
}

fn spawn(inputs: &[String], ambient: bool, start: f64, sound: bool) -> Result<Child, String> {
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-nostdin", "-loglevel", "info", "-nostats"]);
    for input in inputs {
        if ambient {
            command.args(["-stream_loop", "-1"]);
        }
        if start > 0.0 {
            command.args(["-ss", &format!("{start:.3}")]);
        }
        command.args(["-i", input]);
    }
    command.args([
        "-map",
        "0:v:0",
        "-vf",
        &format!("fps={FPS},scale=w='min({MAX_WIDTH},iw)':h=-2"),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]);
    if sound {
        let audio = format!("{}:a:0", inputs.len() - 1);
        command.args(["-map", &audio, "-f", "pulse", "STDGames"]);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                "ffmpeg is not installed: install it to play videos".to_owned()
            }
            _ => format!("starting ffmpeg: {error}"),
        })
}

/// Reads the new process's frames and messages.
fn started(
    mut child: Child,
    ambient: bool,
    start: f64,
    generation: u64,
    sound: bool,
    inputs: Vec<String>,
) {
    let clock = Arc::new(Clock::new());
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        failed("ffmpeg has no output");
        return;
    };
    // Its messages: the frame size (written before the first frame), the
    // duration, and the last error.
    let last_error = Arc::new(Mutex::new(String::new()));
    let (size_tx, size_rx) = std::sync::mpsc::channel();
    {
        let last_error = last_error.clone();
        thread::spawn(move || {
            let mut output = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let line = line.trim().to_owned();
                output |= line.starts_with("Output #0");
                if output
                    && line.starts_with("Stream #")
                    && let Some(size) = parse_size(&line)
                {
                    let _ = size_tx.send(size);
                    output = false;
                } else if let Some(duration) = parse_duration(&line) {
                    post(generation, move |player| {
                        if player.get_duration() <= 0.0 {
                            player.set_duration(duration as f32);
                        }
                    });
                } else if !line.starts_with("Stream")
                    && !line.starts_with("Input")
                    && let Ok(mut last) = last_error.lock()
                {
                    *last = line;
                }
            }
        });
    }
    {
        let clock = clock.clone();
        thread::spawn(move || {
            // No size: ffmpeg failed before writing anything.
            let frames = size_rx
                .recv_timeout(Duration::from_secs(60))
                .map_or(0, |size| {
                    read_frames(stdout, size, &clock, generation, start)
                });
            if clock.state.lock().is_ok_and(|s| s.cancelled) {
                return;
            }
            let error = last_error.lock().map(|e| e.clone()).unwrap_or_default();
            post(generation, move |player| {
                if frames == 0 && sound {
                    // No sound device, or a video without sound: muted.
                    eprintln!("video: {error}; trying without sound");
                    match spawn(&inputs, ambient, start, false) {
                        Ok(child) => started(child, ambient, start, generation, false, inputs),
                        Err(error) => failed(&error),
                    }
                } else if frames == 0 {
                    failed(if error.is_empty() {
                        "the video could not be read"
                    } else {
                        &error
                    });
                } else {
                    player.set_state("ended".into());
                }
            });
        });
    }
    PLAYBACK.with(|p| {
        *p.borrow_mut() = Some(Playback {
            child,
            clock,
            ambient,
        });
    });
}

/// Shows each frame at its time; returns how many were read.
fn read_frames(
    mut stdout: impl std::io::Read,
    (width, height): (u32, u32),
    clock: &Clock,
    generation: u64,
    start: f64,
) -> u64 {
    let mut n = 0;
    loop {
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
        if stdout.read_exact(buffer.make_mut_bytes()).is_err() || !clock.wait_for(n) {
            return n;
        }
        let position = start + n as f64 / FPS;
        post(generation, move |player| {
            player.set_frame(Image::from_rgba8(buffer));
            player.set_position(position as f32);
            if player.get_state() == "loading" {
                player.set_state("playing".into());
            }
        });
        n += 1;
    }
}

/// `(width, height)` of ffmpeg's output stream line:
/// `Stream #0:0: Video: rawvideo (RGBA / 0x41424752), rgba(pc, ...), 960x540, q=2-31, ...`.
pub(crate) fn parse_size(line: &str) -> Option<(u32, u32)> {
    line.split([',', ' '])
        .filter_map(|token| token.split_once('x'))
        .find_map(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .filter(|&(w, h): &(u32, u32)| w > 0 && h > 0 && w <= 8192 && h <= 8192)
}

/// Seconds from ffmpeg's `Duration: 00:01:03.20, start: ...` line.
fn parse_duration(line: &str) -> Option<f64> {
    let value = line.strip_prefix("Duration: ")?.split(',').next()?;
    let mut parts = value.split(':').map(|p| p.trim().parse::<f64>().ok());
    let (h, m, s) = (parts.next()??, parts.next()??, parts.next()??);
    Some(h * 3600.0 + m * 60.0 + s)
}

fn signal(child: &Child, signal: libc::c_int) {
    let Ok(pid) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    // SAFETY: kill(2) on our own child's pid; no memory is shared.
    #[expect(unsafe_code, reason = "std has no way to send SIGSTOP")]
    unsafe {
        libc::kill(pid, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::{is_hls, join, parse_duration, parse_size, pick_variant};

    const MASTER: &str = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio",NAME="Default",AUTOSELECT=YES,DEFAULT=YES,URI="hls_264_4_audio.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=5800000,CODECS="avc1.640029,mp4a.40.2",RESOLUTION=1920x1080,FRAME-RATE=30,AUDIO="audio"
hls_264_0_video.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2600000,CODECS="avc1.640029,mp4a.40.2",RESOLUTION=1280x720,FRAME-RATE=30,AUDIO="audio"
hls_264_1_video.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1000000,CODECS="avc1.640029,mp4a.40.2",RESOLUTION=640x360,FRAME-RATE=30,AUDIO="audio"
hls_264_3_video.m3u8
"#;

    #[test]
    fn picks_the_720p_variant_and_its_audio() {
        assert_eq!(
            pick_variant(MASTER),
            Some((
                "hls_264_1_video.m3u8".to_owned(),
                Some("hls_264_4_audio.m3u8".to_owned())
            ))
        );
        assert_eq!(pick_variant("#EXTM3U\n#EXTINF:6,\nseg0.ts\n"), None);
    }

    #[test]
    fn joins_playlist_uris() {
        let base = "https://v.example/a/b/master.m3u8?t=1";
        assert_eq!(join(base, "v.m3u8"), "https://v.example/a/b/v.m3u8");
        assert_eq!(join(base, "/x/v.m3u8"), "https://v.example/x/v.m3u8");
        assert_eq!(join(base, "https://o/v.m3u8"), "https://o/v.m3u8");
    }

    #[test]
    fn recognizes_hls_urls() {
        assert!(is_hls("https://v/master.m3u8?t=1"));
        assert!(!is_hls("https://v/movie.webm"));
        assert!(!is_hls("/local/master.m3u8"));
    }

    #[test]
    fn reads_the_output_size() {
        assert_eq!(
            parse_size(
                "Stream #0:0: Video: rawvideo (RGBA / 0x41424752), rgba(pc, gbr/unknown/unknown, progressive), 620x348 [SAR 1:1 DAR 155:87], q=2-31, 207187 kb/s, 30 fps"
            ),
            Some((620, 348))
        );
        assert_eq!(
            parse_size("Stream #0:1: Audio: aac, 48000 Hz, stereo"),
            None
        );
    }

    #[test]
    fn reads_the_duration() {
        assert_eq!(
            parse_duration("Duration: 00:01:03.20, start: -0.021354, bitrate: 0 kb/s"),
            Some(63.2)
        );
        assert_eq!(parse_duration("Duration: N/A, bitrate: N/A"), None);
    }
}
