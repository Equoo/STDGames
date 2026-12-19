//! The open game's screenshots, videos and description (`Store.media` and
//! `Store.about`). Only the open game's are loaded: its pictures are
//! downloaded into the image cache and decoded on a worker thread, and shown
//! as each arrives. Videos without a still get one from ffmpeg, as do
//! pictures the image decoders do not read (Steam's AVIF posters).

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use slint::{ComponentHandle as _, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use stdg_launcher::metadata::{ImageSource, Metadata};

use crate::{
    AboutBlock, AppWindow, MediaItem, Store,
    html::{self, Block},
    images, player,
    state::{cache_dir, cache_file_name},
};

/// Pictures are scaled down to this width: enough for the full-window viewer.
const MAX_WIDTH: u32 = 1600;

/// A picture to show: an image, or a still taken from a video.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Picture {
    Image(ImageSource),
    Still(ImageSource),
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
}

thread_local! {
    static GALLERY: RefCell<Option<Gallery>> = const { RefCell::new(None) };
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
    let mut pictures = GALLERY
        .with(|g| g.borrow_mut().take())
        .filter(|g| g.game == game)
        .map(|g| g.pictures)
        .unwrap_or_default();
    let wanted: Vec<Picture> = wanted(&content);
    pictures.retain(|p, _| wanted.contains(p));
    let missing: Vec<Picture> = wanted
        .into_iter()
        .filter(|p| !pictures.contains_key(p))
        .collect();
    GALLERY.with(|g| {
        *g.borrow_mut() = Some(Gallery {
            game: game.to_owned(),
            content,
            pictures,
        });
    });
    apply(ui);
    if missing.is_empty() {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for picture in missing {
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            let Some(buffer) = load(&picture, download) else {
                continue;
            };
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if GENERATION.load(Ordering::SeqCst) != generation {
                    return;
                }
                GALLERY.with(|g| {
                    if let Some(g) = g.borrow_mut().as_mut() {
                        g.pictures.insert(picture, Image::from_rgba8(buffer));
                    }
                });
                if let Some(ui) = weak.upgrade() {
                    apply(&ui);
                }
            });
        }
    });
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
    wanted.dedup();
    wanted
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
                let image = picture(block_picture(block).as_ref());
                let ratio = image.as_ref().map_or(16.0 / 9.0, |i| {
                    let size = i.size();
                    size.width as f32 / size.height.max(1) as f32
                });
                let (kind, bold, text, url) = match block {
                    Block::Heading(text) => ("heading", "", text.as_str(), ""),
                    Block::Text { bold, text } => ("text", bold.as_str(), text.as_str(), ""),
                    Block::Item { bold, text } => ("item", bold.as_str(), text.as_str(), ""),
                    Block::Image { .. } => ("image", "", "", ""),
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
    store.set_media(ModelRc::new(VecModel::from(media)));
    store.set_summary(summary.into());
    store.set_about(ModelRc::new(VecModel::from(about)));
}

/// Downloads (when `download`) and decodes a picture, on a worker thread.
fn load(picture: &Picture, download: bool) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    try_load(picture, download)
        .map_err(|error| eprintln!("picture {picture:?}: {error:#}"))
        .ok()
}

fn try_load(picture: &Picture, download: bool) -> anyhow::Result<SharedPixelBuffer<Rgba8Pixel>> {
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

fn decode(path: &Path) -> anyhow::Result<SharedPixelBuffer<Rgba8Pixel>> {
    let mut image = image::ImageReader::open(path)?
        .with_guessed_format()?
        .decode()?;
    if image.width() > MAX_WIDTH {
        image = image.resize(MAX_WIDTH, u32::MAX, image::imageops::FilterType::Triangle);
    }
    let rgba = image.into_rgba8();
    Ok(SharedPixelBuffer::clone_from_slice(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
    ))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use stdg_launcher::metadata::{ImageSource, Images, Metadata, Movie};

    use super::{Block, Picture, content, wanted};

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
