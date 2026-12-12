//! Game descriptions as blocks the game page can draw: Steam's are store-page
//! HTML, which Slint's `Text` cannot render (no spans, no inline images), and
//! configs hold plain text. Ported from the `slint` branch's `html.rs`, with
//! `<video>` (Steam's muted loops) and plain text added.

/// One block of a description (`AboutBlock` in `ui/theme.slint`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading(String),
    /// A paragraph; `bold` is its `<strong>Label</strong>` lead-in, if any.
    Text {
        bold: String,
        text: String,
    },
    /// A list item.
    Item {
        bold: String,
        text: String,
    },
    Image {
        src: String,
    },
    /// A video: its first source, and its still image if it has one.
    Video {
        src: String,
        poster: Option<String>,
    },
}

#[derive(Default)]
struct Current {
    bold: String,
    text: String,
    in_bold: bool,
    heading: bool,
    item: bool,
}

impl Current {
    /// A bold run only becomes the lead-in while nothing else was written to
    /// the block: Steam's `<strong>Label</strong> - text` keeps its emphasis.
    fn push(&mut self, c: char) {
        if self.in_bold && self.text.trim().is_empty() {
            self.bold.push(c);
        } else {
            self.text.push(c);
        }
    }

    fn take(&mut self) -> Option<Block> {
        let cur = std::mem::take(self);
        let bold = decode_entities(&collapse_whitespace(&cur.bold));
        let text = decode_entities(&collapse_whitespace(&cur.text));
        if bold.is_empty() && text.is_empty() {
            return None;
        }
        Some(if cur.heading {
            Block::Heading(
                [bold, text]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        } else if cur.item {
            Block::Item { bold, text }
        } else {
            Block::Text { bold, text }
        })
    }
}

/// Parses a description: HTML when it has tags, else plain text where each
/// line is a paragraph.
pub fn parse(description: &str) -> Vec<Block> {
    let plain = !description.contains('<');
    let mut blocks = Vec::new();
    let mut cur = Current::default();
    // Inside `<video>`: its poster, and its first `<source>`.
    let mut video: Option<(Option<String>, Option<String>)> = None;
    let mut chars = description.chars();
    let mut tag = String::new();
    let flush = |cur: &mut Current, blocks: &mut Vec<Block>| blocks.extend(cur.take());

    while let Some(c) = chars.next() {
        if c != '<' || plain {
            if plain && c == '\n' {
                flush(&mut cur, &mut blocks);
            } else if video.is_none() {
                cur.push(c);
            }
            continue;
        }
        tag.clear();
        for c in chars.by_ref() {
            if c == '>' {
                break;
            }
            tag.push(c);
        }
        let raw = tag.trim();
        let closing = raw.starts_with('/');
        let name = raw
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        match name.as_str() {
            "br" | "p" | "div" | "ul" | "ol" => flush(&mut cur, &mut blocks),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                flush(&mut cur, &mut blocks);
                cur.heading = !closing;
            }
            "li" => {
                flush(&mut cur, &mut blocks);
                cur.item = !closing;
            }
            "strong" | "b" => cur.in_bold = !closing,
            "img" => {
                if let Some(src) = attribute(raw, "src") {
                    flush(&mut cur, &mut blocks);
                    blocks.push(Block::Image { src });
                }
            }
            "video" if !closing => {
                flush(&mut cur, &mut blocks);
                video = Some((attribute(raw, "poster"), attribute(raw, "src")));
            }
            "source" => {
                if let Some((_, src @ None)) = &mut video {
                    *src = attribute(raw, "src");
                }
            }
            "video" => {
                if let Some((poster, Some(src))) = video.take() {
                    blocks.push(Block::Video { src, poster });
                }
            }
            _ => {}
        }
    }
    flush(&mut cur, &mut blocks);
    blocks
}

/// `attr="value"`, `attr='value'` or `attr=value` in a raw tag. Matches whole
/// attribute names only (`src` is not found in `data-src`).
fn attribute(raw_tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=");
    let mut from = 0;
    let rest = loop {
        let at = from + raw_tag[from..].find(&needle)?;
        let starts_word = raw_tag[..at]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        if starts_word {
            break &raw_tag[at + needle.len()..];
        }
        from = at + needle.len();
    };
    let first = rest.chars().next()?;
    let value = if first == '"' || first == '\'' {
        let end = rest[1..].find(first)?;
        &rest[1..=end]
    } else {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(rest.len());
        &rest[..end]
    };
    let value = decode_entities(value.trim());
    (!value.is_empty()).then_some(value)
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::{Block, parse};

    fn text(s: &str) -> Block {
        Block::Text {
            bold: String::new(),
            text: s.to_owned(),
        }
    }

    #[test]
    fn empty_stays_empty() {
        assert_eq!(parse(""), []);
    }

    #[test]
    fn plain_text_lines_are_paragraphs() {
        assert_eq!(
            parse("First line.\n\nSecond  one\n"),
            [text("First line."), text("Second one")]
        );
    }

    #[test]
    fn headings_and_breaks() {
        assert_eq!(
            parse("<h2 class=\"bb_tag\">A Heading</h2>Body text.<br><br>Second &amp; last."),
            [
                Block::Heading("A Heading".to_owned()),
                text("Body text."),
                text("Second & last."),
            ]
        );
    }

    #[test]
    fn a_leading_bold_run_is_the_lead_in() {
        assert_eq!(
            parse("<strong>Features:</strong> many.<br>Some <b>bold</b> inside."),
            [
                Block::Text {
                    bold: "Features:".to_owned(),
                    text: "many.".to_owned(),
                },
                text("Some bold inside."),
            ]
        );
    }

    #[test]
    fn list_items() {
        assert_eq!(
            parse("<ul class=\"bb_ul\"><li><strong>One</strong> first</li><li>Two</li></ul>"),
            [
                Block::Item {
                    bold: "One".to_owned(),
                    text: "first".to_owned(),
                },
                Block::Item {
                    bold: String::new(),
                    text: "Two".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn images() {
        assert_eq!(
            parse(
                "<span class=\"bb_img_ctn\"><img class=\"bb_img\" data-src=\"x\" src=\"https://x/a.gif?t=1\" width=630 height=122 /></span>"
            ),
            [Block::Image {
                src: "https://x/a.gif?t=1".to_owned()
            }]
        );
    }

    #[test]
    fn steam_videos_take_their_first_source() {
        let html = "Intro<br><span class=\"bb_img_ctn\"><video class=\"bb_img\" autoplay muted loop playsinline poster=\"https://x/p.poster.avif?t=1\" width=620 height=348 ><source src=\"https://x/v.webm?t=1\" type=\"video/webm; codecs=vp9\"><source src=\"https://x/v.mp4?t=1\" type=\"video/mp4\"></video></span><br>After";
        assert_eq!(
            parse(html),
            [
                text("Intro"),
                Block::Video {
                    src: "https://x/v.webm?t=1".to_owned(),
                    poster: Some("https://x/p.poster.avif?t=1".to_owned()),
                },
                text("After"),
            ]
        );
    }

    #[test]
    fn a_video_without_source_is_dropped() {
        assert_eq!(parse("<video poster=\"p\"></video>Text"), [text("Text")]);
    }
}
