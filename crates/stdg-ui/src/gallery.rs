//! The open game's screenshots, videos and description (`Store.media` and
//! `Store.about`). Only the open game's are loaded: its pictures are
//! downloaded into the image cache and decoded on a worker thread, and shown
//! as each arrives. Videos without a still get one from ffmpeg, as do
//! pictures the image decoders do not read (Steam's AVIF posters).
//! Animated pictures (GIF, WebP, APNG) play in a loop, as in a browser, and
//! so do the description's short muted videos (Steam's GIFs are now `WebM`
//! loops), decoded once by ffmpeg into frames.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    io::{BufRead as _, BufReader, Read as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use image::{
    AnimationDecoder as _, ImageFormat,
    codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder},
};
use slint::{
    ComponentHandle as _, Image, Model as _, ModelRc, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
    Timer, TimerMode, VecModel,
};
use stdg_launcher::metadata::{ImageSource, Metadata};

use crate::{
    AboutBlock, AppWindow, MediaItem, Store,
    html::{self, Block},
    images, player,
    state::{cache_dir, cache_file_name},
};

/// At most this many pictures load at once.
const MAX_WORKERS: usize = 4;
/// Pictures are scaled down to this width: enough for the full-window viewer.
const MAX_WIDTH: u32 = 1600;
/// An animation decoded past this many bytes stays still on its first frame.
const MAX_ANIMATION_BYTES: usize = 256 * 1024 * 1024;
/// Frame delays below this are taken as 100 ms, as browsers do.
const MIN_DELAY: Duration = Duration::from_millis(20);

/// A description's loop is decoded at most this wide (its column's width),
const LOOP_WIDTH: u32 = 640;
/// at this rate,
const LOOP_FPS: u32 = 15;
/// and in this many bytes: past them, one frame in two is dropped.
const MAX_LOOP_BYTES: usize = 64 * 1024 * 1024;
/// A loop still too big at this rate divisor keeps its poster.
const MAX_LOOP_STEP: u32 = 4;

/// One decoded frame: videos have no alpha, and take 3 bytes a pixel.
enum Pixels {
    Rgba(SharedPixelBuffer<Rgba8Pixel>),
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
}

impl Pixels {
    fn image(self) -> Image {
        match self {
            Self::Rgba(buffer) => Image::from_rgba8(buffer),
            Self::Rgb(buffer) => Image::from_rgb8(buffer),
        }
    }
}

/// A decoded picture: one frame, or an animation's frames and their delays.
type Frames = Vec<(Pixels, Duration)>;

/// An animated picture's frames; `Gallery::pictures` holds the shown one.
struct Animation {
    frames: Vec<(Image, Duration)>,
    shown: usize,
}

impl Animation {
    /// The frame shown at `elapsed` into the loop.
    fn frame_at(&self, elapsed: Duration) -> usize {
        let total: Duration = self.frames.iter().map(|(_, delay)| *delay).sum();
        let mut at = Duration::from_nanos(
            (elapsed.as_nanos() % total.as_nanos().max(1))
                .try_into()
                .unwrap_or(0),
        );
        for (index, (_, delay)) in self.frames.iter().enumerate() {
            if at < *delay {
                return index;
            }
            at -= *delay;
        }
        0
    }
}

/// A picture to show: an image, or a still taken from a video.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Picture {
    Image(ImageSource),
    Still(ImageSource),
    /// A description's video, played as an animated picture.
    Loop(ImageSource),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Media {
    /// The video to play; `None` for a screenshot.
    video: Option<String>,
    picture: Option<Picture>,
}

/// What the page shows of one game.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Content {
    media: Vec<Media>,
    summary: String,
    blocks: Vec<Block>,
}

struct Gallery {
    game: String,
    content: Content,
    pictures: HashMap<Picture, Image>,
    animations: HashMap<Picture, Animation>,
    /// When the animations' loops started.
    started: Instant,
}

thread_local! {
    static GALLERY: RefCell<Option<Gallery>> = const { RefCell::new(None) };
    /// Steps the animations while there are some.
    static TICKER: Timer = Timer::default();
}

/// Bumped when another game opens: older workers stop.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Shows `game`'s media and description; a no-op when they are already shown.
/// `download`: fetch the pictures missing from the cache.
pub fn open(ui: &AppWindow, game: &str, metadata: &Metadata, download: bool) {
    let content = content(metadata);
    let same = GALLERY.with(|g| {
        g.borrow()
            .as_ref()
            .is_some_and(|g| g.game == game && g.content == content)
    });
    if same {
        return;
    }
    let other_game = GALLERY.with(|g| g.borrow().as_ref().is_none_or(|g| g.game != game));
    if other_game {
        player::stop();
        ui.global::<Store>().set_media_index(0);
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    // The pictures already decoded stay.
    let (mut pictures, mut animations, started) = GALLERY
        .with(|g| g.borrow_mut().take())
        .filter(|g| g.game == game)
        .map_or_else(
            || (HashMap::new(), HashMap::new(), Instant::now()),
            |g| (g.pictures, g.animations, g.started),
        );
    let wanted: Vec<Picture> = wanted(&content);
    pictures.retain(|p, _| wanted.contains(p));
    animations.retain(|p, _| wanted.contains(p));
    let missing: VecDeque<Picture> = by_priority(&content)
        .into_iter()
        .filter(|p| !pictures.contains_key(p))
        .collect();
    GALLERY.with(|g| {
        *g.borrow_mut() = Some(Gallery {
            game: game.to_owned(),
            content,
            pictures,
            animations,
            started,
        });
    });
    apply(ui);
    if missing.is_empty() {
        return;
    }
    let weak = ui.as_weak();
    // A few workers, which take the pictures in order.
    let workers = std::thread::available_parallelism()
        .map_or(2, |n| n.get() / 2)
        .clamp(1, MAX_WORKERS)
        .min(missing.len());
    let queue = Arc::new(Mutex::new(missing));
    for _ in 0..workers {
        let (queue, weak) = (queue.clone(), weak.clone());
        std::thread::spawn(move || load_queue(&queue, &weak, generation, download));
    }
}

/// Loads `queue`'s pictures until it is empty or another game opened.
fn load_queue(
    queue: &Mutex<VecDeque<Picture>>,
    weak: &slint::Weak<AppWindow>,
    generation: u64,
    download: bool,
) {
    loop {
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        let Some(picture) = queue.lock().ok().and_then(|mut q| q.pop_front()) else {
            return;
        };
        {
            let Some(frames) = load(&picture, download) else {
                continue;
            };
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if GENERATION.load(Ordering::SeqCst) != generation {
                    return;
                }
                let mut frames: Vec<(Image, Duration)> = frames
                    .into_iter()
                    .map(|(pixels, delay)| (pixels.image(), delay))
                    .collect();
                GALLERY.with(|g| {
                    if let Some(g) = g.borrow_mut().as_mut() {
                        if frames.len() > 1 {
                            let animation = Animation { frames, shown: 0 };
                            let shown = animation.frame_at(g.started.elapsed());
                            g.pictures
                                .insert(picture.clone(), animation.frames[shown].0.clone());
                            g.animations
                                .insert(picture, Animation { shown, ..animation });
                        } else if let Some((image, _)) = frames.pop() {
                            g.pictures.insert(picture, image);
                        }
                    }
                });
                if let Some(ui) = weak.upgrade() {
                    apply(&ui);
                    animate(&ui);
                }
            });
        }
    }
}

/// No game open: nothing shown, nothing loading.
pub fn close(ui: &AppWindow) {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    player::stop();
    GALLERY.with(|g| g.borrow_mut().take());
    apply(ui);
}

fn content(metadata: &Metadata) -> Content {
    let mut media: Vec<Media> = metadata
        .movies
        .iter()
        .map(|movie| Media {
            video: Some(location(&movie.source)),
            picture: Some(
                movie
                    .thumbnail
                    .clone()
                    .map_or_else(|| Picture::Still(movie.source.clone()), Picture::Image),
            ),
        })
        .collect();
    media.extend(metadata.images.screenshots.iter().map(|shot| Media {
        video: None,
        picture: Some(Picture::Image(shot.clone())),
    }));
    let summary = metadata
        .short_description
        .as_deref()
        .map(|s| {
            html::parse(s)
                .into_iter()
                .filter_map(|b| match b {
                    Block::Text { bold, text } | Block::Item { bold, text } => {
                        Some(format!("{bold} {text}").trim().to_owned())
                    }
                    Block::Heading(text) => Some(text),
                    Block::Image { .. } | Block::Video { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let blocks = metadata
        .description
        .as_deref()
        .filter(|d| Some(*d) != metadata.short_description.as_deref())
        .map(html::parse)
        .unwrap_or_default();
    Content {
        media,
        summary,
        blocks,
    }
}

fn wanted(content: &Content) -> Vec<Picture> {
    let mut wanted: Vec<Picture> = content
        .media
        .iter()
        .filter_map(|m| m.picture.clone())
        .collect();
    wanted.extend(content.blocks.iter().filter_map(block_picture));
    // The loops last: the posters show while they decode.
    wanted.extend(content.blocks.iter().filter_map(block_loop));
    wanted.dedup();
    wanted
}

/// `wanted`, in the order the page shows them: the description (at the top)
/// and its loops, then the carousel's shown media and its neighbours, then
/// the rest.
fn by_priority(content: &Content) -> Vec<Picture> {
    let media: Vec<Picture> = content
        .media
        .iter()
        .filter_map(|m| m.picture.clone())
        .collect();
    let near = [0, 1, media.len().saturating_sub(1)]
        .into_iter()
        .filter_map(|i| media.get(i).cloned());
    let mut seen = HashSet::new();
    content
        .blocks
        .iter()
        .flat_map(|block| [block_picture(block), block_loop(block)])
        .flatten()
        .chain(near)
        .chain(media.iter().cloned())
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

fn block_loop(block: &Block) -> Option<Picture> {
    match block {
        Block::Video { src, .. } => Some(Picture::Loop(ImageSource::Url(src.clone()))),
        _ => None,
    }
}

/// What a description block shows: its loop once decoded, else its picture.
fn shown_picture(block: &Block, pictures: &HashMap<Picture, Image>) -> Option<Picture> {
    block_loop(block)
        .filter(|p| pictures.contains_key(p))
        .or_else(|| block_picture(block))
}

fn block_picture(block: &Block) -> Option<Picture> {
    match block {
        Block::Image { src } => Some(Picture::Image(ImageSource::Url(src.clone()))),
        Block::Video { src, poster } => Some(poster.as_ref().map_or_else(
            || Picture::Still(ImageSource::Url(src.clone())),
            |poster| Picture::Image(ImageSource::Url(poster.clone())),
        )),
        Block::Heading(_) | Block::Text { .. } | Block::Item { .. } => None,
    }
}

/// What ffmpeg (or the player) opens for a source.
pub fn location(source: &ImageSource) -> String {
    match source {
        ImageSource::Url(url) => url.clone(),
        ImageSource::File(path) => path.display().to_string(),
    }
}

/// Rebuilds `Store.media` and `Store.about`.
fn apply(ui: &AppWindow) {
    let store = ui.global::<Store>();
    let (media, summary, about) = GALLERY.with(|g| {
        let g = g.borrow();
        let Some(g) = g.as_ref() else {
            return (Vec::new(), String::new(), Vec::new());
        };
        let picture = |p: Option<&Picture>| p.and_then(|p| g.pictures.get(p)).cloned();
        let media = g
            .content
            .media
            .iter()
            .map(|m| {
                let image = picture(m.picture.as_ref());
                MediaItem {
                    video: m.video.is_some(),
                    url: m.video.clone().unwrap_or_default().into(),
                    has_image: image.is_some(),
                    image: image.unwrap_or_default(),
                }
            })
            .collect();
        let about = g
            .content
            .blocks
            .iter()
            .map(|block| {
                let shown = shown_picture(block, &g.pictures);
                // Playing as a loop: a picture, without the play button.
                let looping = matches!(shown, Some(Picture::Loop(_)));
                let image = picture(shown.as_ref());
                let ratio = image.as_ref().map_or(16.0 / 9.0, |i| {
                    let size = i.size();
                    size.width as f32 / size.height.max(1) as f32
                });
                let (kind, bold, text, url) = match block {
                    Block::Heading(text) => ("heading", "", text.as_str(), ""),
                    Block::Text { bold, text } => ("text", bold.as_str(), text.as_str(), ""),
                    Block::Item { bold, text } => ("item", bold.as_str(), text.as_str(), ""),
                    Block::Image { .. } => ("image", "", "", ""),
                    Block::Video { .. } if looping => ("image", "", "", ""),
                    Block::Video { src, .. } => ("video", "", "", src.as_str()),
                };
                AboutBlock {
                    kind: kind.into(),
                    bold: bold.into(),
                    text: text.into(),
                    url: url.into(),
                    ratio,
                    has_image: image.is_some(),
                    image: image.unwrap_or_default(),
                }
            })
            .collect();
        (media, g.content.summary.clone(), about)
    });
    // The same rows: only those that changed, so the shown ones stay.
    let media_rows = store.get_media();
    if media_rows.row_count() == media.len() {
        update_rows(&media_rows, media);
    } else {
        store.set_media(ModelRc::new(VecModel::from(media)));
    }
    store.set_summary(summary.into());
    let about_rows = store.get_about();
    if about_rows.row_count() == about.len() {
        update_rows(&about_rows, about);
    } else {
        store.set_about(ModelRc::new(VecModel::from(about)));
    }
}

fn update_rows<T: Clone + PartialEq + 'static>(rows: &ModelRc<T>, new: Vec<T>) {
    for (row, item) in new.into_iter().enumerate() {
        if rows.row_data(row).as_ref() != Some(&item) {
            rows.set_row_data(row, item);
        }
    }
}

/// Downloads (when `download`) and decodes a picture, on a worker thread.
fn load(picture: &Picture, download: bool) -> Option<Frames> {
    try_load(picture, download)
        .map_err(|error| eprintln!("picture {picture:?}: {error:#}"))
        .ok()
}

fn try_load(picture: &Picture, download: bool) -> anyhow::Result<Frames> {
    match picture {
        Picture::Image(source) => image_file(source, download).and_then(|path| {
            decode(&path).or_else(|_| {
                // A format the decoders do not read (AVIF): ffmpeg's PNG.
                let png = png_beside(&path);
                if !png.is_file() {
                    ffmpeg_png(&path.display().to_string(), &png, false)?;
                }
                decode(&png)
            })
        }),
        Picture::Still(source) => {
            let video = location(source);
            let png = cache_dir()
                .map(|dir| dir.join(format!("{}.png", cache_file_name(&video))))
                .ok_or_else(|| anyhow::anyhow!("no cache dir"))?;
            if !png.is_file() {
                if !download && matches!(source, ImageSource::Url(_)) {
                    anyhow::bail!("not cached");
                }
                let input = player::inputs(&video).into_iter().next().unwrap_or(video);
                ffmpeg_png(&input, &png, true)?;
            }
            decode(&png)
        }
        Picture::Loop(source) => ffmpeg_frames(&image_file(source, download)?),
    }
}

/// A short video's frames, at most `LOOP_WIDTH` wide and `LOOP_FPS` a
/// second, without its sound.
fn ffmpeg_frames(video: &Path) -> anyhow::Result<Frames> {
    let mut child = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-nostats", "-i"])
        .arg(video)
        .args([
            "-an",
            "-vf",
            &format!("fps={LOOP_FPS},scale='min({LOOP_WIDTH},iw)':-2"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| anyhow::anyhow!("ffmpeg: {error}"))?;
    let result = read_loop(&mut child);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn read_loop(child: &mut std::process::Child) -> anyhow::Result<Frames> {
    let (Some(mut stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        anyhow::bail!("ffmpeg has no output");
    };
    // The output size, written before the first frame; the rest is drained.
    let (size_tx, size_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut output = false;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let line = line.trim();
            output |= line.starts_with("Output #0");
            if output
                && line.starts_with("Stream #")
                && let Some(size) = player::parse_size(line)
            {
                let _ = size_tx.send(size);
                output = false;
            }
        }
    });
    let (width, height) = size_rx
        .recv_timeout(Duration::from_secs(30))
        .map_err(|_| anyhow::anyhow!("ffmpeg could not read it"))?;
    let frame_bytes = width as usize * height as usize * 3;
    let mut frames = Vec::new();
    // Every `step`th frame is kept.
    let mut step = 1;
    for index in 0.. {
        let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
        if stdout.read_exact(buffer.make_mut_bytes()).is_err() {
            break;
        }
        if index % step != 0 {
            continue;
        }
        frames.push(buffer);
        if frames.len() * frame_bytes > MAX_LOOP_BYTES {
            anyhow::ensure!(step < MAX_LOOP_STEP, "too long to loop");
            step *= 2;
            let mut keep = false;
            frames.retain(|_| {
                keep = !keep;
                keep
            });
        }
    }
    anyhow::ensure!(frames.len() > 1, "no frames");
    let delay = Duration::from_secs(u64::from(step)) / LOOP_FPS;
    Ok(frames
        .into_iter()
        .map(|buffer| (Pixels::Rgb(buffer), delay))
        .collect())
}

/// Starts stepping the animations, if any and not already.
fn animate(ui: &AppWindow) {
    let any = GALLERY.with(|g| {
        g.borrow()
            .as_ref()
            .is_some_and(|g| !g.animations.is_empty())
    });
    TICKER.with(|ticker| {
        if !any || ticker.running() {
            return;
        }
        let weak = ui.as_weak();
        ticker.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            if let Some(ui) = weak.upgrade() {
                step(&ui);
            }
        });
    });
}

/// Shows each animation's current frame; stops when there are none.
fn step(ui: &AppWindow) {
    let changed = GALLERY.with(|g| {
        let mut g = g.borrow_mut();
        let g = g.as_mut()?;
        let elapsed = g.started.elapsed();
        let mut changed = HashMap::new();
        for (picture, animation) in &mut g.animations {
            let shown = animation.frame_at(elapsed);
            if shown != animation.shown {
                animation.shown = shown;
                let image = animation.frames[shown].0.clone();
                g.pictures.insert(picture.clone(), image.clone());
                changed.insert(picture.clone(), image);
            }
        }
        if g.animations.is_empty() {
            return None;
        }
        let media: Vec<_> = g.content.media.iter().map(|m| m.picture.clone()).collect();
        let about: Vec<_> = g
            .content
            .blocks
            .iter()
            .map(|block| shown_picture(block, &g.pictures))
            .collect();
        Some((changed, media, about))
    });
    let Some((changed, media, about)) = changed else {
        TICKER.with(Timer::stop);
        return;
    };
    if changed.is_empty() {
        return;
    }
    let store = ui.global::<Store>();
    let image = |p: &Option<Picture>| p.as_ref().and_then(|p| changed.get(p)).cloned();
    let rows = store.get_media();
    for (row, picture) in media.iter().enumerate() {
        if let (Some(image), Some(mut item)) = (image(picture), rows.row_data(row)) {
            item.image = image;
            rows.set_row_data(row, item);
        }
    }
    let rows = store.get_about();
    for (row, picture) in about.iter().enumerate() {
        if let (Some(image), Some(mut block)) = (image(picture), rows.row_data(row)) {
            block.image = image;
            rows.set_row_data(row, block);
        }
    }
}

/// A local file, or a URL in the image cache (downloaded if `download`).
fn image_file(source: &ImageSource, download: bool) -> anyhow::Result<PathBuf> {
    match source {
        ImageSource::File(path) => Ok(path.clone()),
        ImageSource::Url(url) => {
            let path = cache_dir()
                .ok_or_else(|| anyhow::anyhow!("no cache dir"))?
                .join(cache_file_name(url));
            if !path.is_file() {
                anyhow::ensure!(download, "not cached");
                images::download(url, &path)?;
            }
            Ok(path)
        }
    }
}

fn png_beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".png");
    PathBuf::from(name)
}

/// One frame of `input` as a PNG: a video's, 2 s in when `seek`.
fn ffmpeg_png(input: &str, png: &Path, seek: bool) -> anyhow::Result<()> {
    let partial = png.with_extension("part.png");
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
    if seek {
        command.args(["-ss", "2"]);
    }
    let status = command
        .args(["-i", input, "-frames:v", "1", "-update", "1"])
        .arg(&partial)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(|error| anyhow::anyhow!("ffmpeg: {error}"))?;
    anyhow::ensure!(status.success(), "ffmpeg: {status}");
    std::fs::rename(&partial, png)?;
    Ok(())
}

fn decode(path: &Path) -> anyhow::Result<Frames> {
    let reader = image::ImageReader::open(path)?.with_guessed_format()?;
    if let Some(format) = reader.format() {
        match frames(path, format) {
            Ok(Some(frames)) => return Ok(frames),
            Ok(None) => {}
            Err(error) => eprintln!("animation {}: {error:#}", path.display()),
        }
    }
    let image = reader.decode()?.into_rgba8();
    Ok(vec![(Pixels::Rgba(pixels(image)), Duration::ZERO)])
}

/// An animated GIF, WebP or PNG's frames; `None` for one that is not.
fn frames(path: &Path, format: ImageFormat) -> anyhow::Result<Option<Frames>> {
    let file = || -> anyhow::Result<_> { Ok(BufReader::new(File::open(path)?)) };
    let frames = match format {
        ImageFormat::Gif => GifDecoder::new(file()?)?.into_frames(),
        ImageFormat::Png => {
            let decoder = PngDecoder::new(file()?)?;
            if !decoder.is_apng()? {
                return Ok(None);
            }
            decoder.apng()?.into_frames()
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(file()?)?;
            if !decoder.has_animation() {
                return Ok(None);
            }
            decoder.into_frames()
        }
        _ => return Ok(None),
    };
    let mut decoded = Frames::new();
    let mut bytes = 0;
    for frame in frames {
        let frame = frame?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let delay = Duration::from_millis(u64::from(numer / denom.max(1)));
        let delay = if delay < MIN_DELAY {
            Duration::from_millis(100)
        } else {
            delay
        };
        let buffer = pixels(frame.into_buffer());
        bytes += buffer.as_bytes().len();
        if bytes > MAX_ANIMATION_BYTES {
            eprintln!("animation {}: too big, shown still", path.display());
            return Ok(None);
        }
        decoded.push((Pixels::Rgba(buffer), delay));
    }
    Ok((decoded.len() > 1).then_some(decoded))
}

/// At most `MAX_WIDTH` wide.
fn pixels(mut image: image::RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    if image.width() > MAX_WIDTH {
        let height =
            (u64::from(image.height()) * u64::from(MAX_WIDTH) / u64::from(image.width())).max(1);
        image = image::imageops::resize(
            &image,
            MAX_WIDTH,
            u32::try_from(height).unwrap_or(u32::MAX),
            image::imageops::FilterType::Triangle,
        );
    }
    SharedPixelBuffer::clone_from_slice(image.as_raw(), image.width(), image.height())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use stdg_launcher::metadata::{ImageSource, Images, Metadata, Movie};

    use std::time::Duration;

    use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};

    use super::{
        Animation, Block, LOOP_FPS, LOOP_WIDTH, Picture, Pixels, content, decode, ffmpeg_frames,
        wanted,
    };

    #[test]
    fn loads_the_description_then_the_shown_media_first() {
        let url = |s: &str| ImageSource::Url(s.to_owned());
        let shot = |s: &str| super::Media {
            video: None,
            picture: Some(Picture::Image(url(s))),
        };
        let content = super::Content {
            media: ["0", "1", "2", "3", "4"].map(shot).to_vec(),
            summary: String::new(),
            blocks: vec![
                Block::Image {
                    src: "a".to_owned(),
                },
                Block::Video {
                    src: "v".to_owned(),
                    poster: Some("p".to_owned()),
                },
            ],
        };
        let order = super::by_priority(&content);
        assert_eq!(
            order,
            [
                Picture::Image(url("a")),
                Picture::Image(url("p")),
                Picture::Loop(url("v")),
                Picture::Image(url("0")),
                Picture::Image(url("1")),
                Picture::Image(url("4")),
                Picture::Image(url("2")),
                Picture::Image(url("3")),
            ]
        );
        let mut wanted = wanted(&content);
        wanted.sort_by_key(|p| format!("{p:?}"));
        let mut sorted = order;
        sorted.sort_by_key(|p| format!("{p:?}"));
        assert_eq!(sorted, wanted);
    }

    #[test]
    fn decodes_a_short_video_into_a_loop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let video = dir.path().join("loop.webm");
        // A 1 s, 30 fps, 800 px wide test pattern; no ffmpeg, no test.
        let Ok(status) = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=800x400:rate=30:duration=1")
            .arg(&video)
            .status()
        else {
            return;
        };
        assert!(status.success());
        let frames = ffmpeg_frames(&video).expect("frames");
        assert_eq!(frames.len(), LOOP_FPS as usize);
        let Pixels::Rgb(first) = &frames[0].0 else {
            panic!("not RGB");
        };
        assert_eq!((first.width(), first.height()), (LOOP_WIDTH, 320));
        assert_eq!(frames[0].1, Duration::from_secs(1) / LOOP_FPS);
    }

    #[test]
    fn plays_an_animated_gif_in_a_loop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gif = dir.path().join("a.gif");
        let png = dir.path().join("still.png");
        {
            let mut encoder = GifEncoder::new(std::fs::File::create(&gif).expect("create"));
            for (color, ms) in [(0, 50), (255, 0)] {
                let image = RgbaImage::from_pixel(4, 2, Rgba([color, 0, 0, 255]));
                let delay = Delay::from_numer_denom_ms(ms, 1);
                encoder
                    .encode_frame(Frame::from_parts(image, 0, 0, delay))
                    .expect("frame");
            }
        }
        RgbaImage::from_pixel(4, 2, Rgba([0, 0, 0, 255]))
            .save(&png)
            .expect("png");

        let frames = decode(&gif).expect("gif");
        let delays: Vec<_> = frames.iter().map(|(_, delay)| delay.as_millis()).collect();
        // No delay is taken as 100 ms.
        assert_eq!(delays, [50, 100]);
        let Pixels::Rgba(second) = &frames[1].0 else {
            panic!("not RGBA");
        };
        assert_eq!(second.as_bytes()[0], 255);
        assert_eq!(decode(&png).expect("png").len(), 1);

        let animation = Animation {
            frames: frames
                .into_iter()
                .map(|(_, delay)| (slint::Image::default(), delay))
                .collect(),
            shown: 0,
        };
        let at = |ms| animation.frame_at(Duration::from_millis(ms));
        assert_eq!(
            [at(0), at(49), at(50), at(149), at(150), at(210)],
            [0, 0, 1, 1, 0, 1]
        );
    }

    #[test]
    fn videos_come_first_and_the_summary_is_not_repeated() {
        let url = |s: &str| ImageSource::Url(s.to_owned());
        let metadata = Metadata {
            name: "Game".to_owned(),
            short_description: Some("Short &amp; sweet.".to_owned()),
            description: Some("Short &amp; sweet.".to_owned()),
            tags: Vec::new(),
            images: Images {
                screenshots: vec![url("https://s/1.jpg")],
                ..Images::default()
            },
            movies: vec![Movie {
                source: ImageSource::File(PathBuf::from("/g/m.webm")),
                thumbnail: None,
            }],
        };
        let content = content(&metadata);
        assert_eq!(content.summary, "Short & sweet.");
        assert_eq!(content.blocks, Vec::<Block>::new());
        assert_eq!(content.media[0].video.as_deref(), Some("/g/m.webm"));
        assert_eq!(content.media[1].video, None);
        assert_eq!(
            wanted(&content),
            [
                Picture::Still(ImageSource::File(PathBuf::from("/g/m.webm"))),
                Picture::Image(url("https://s/1.jpg")),
            ]
        );
    }
}
