//! Markdown: headings, paragraphs, quotes, list items and footnote definitions become blocks.
//! Inline markup is dropped, raw HTML and front matter are ignored, soft breaks become spaces
//! and hard breaks become line breaks (a paragraph with one is verse).

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::{
    error::{ImportError, ProjectError},
    manuscript::{BlockKind, RawBlock},
    text::LineIndex,
};

use super::assign_chapters_by_heading;

#[derive(Default)]
struct State {
    raw: Vec<RawBlock>,
    buf: String,
    /// Source bytes the buffered text came from: first start, last end.
    span: Option<(usize, usize)>,
    index: Option<LineIndex>,
    heading: Option<u8>,
    quote: u32,
    item: u32,
    footnote: u32,
    ignored: u32,
    has_break: bool,
}

impl State {
    fn flush(&mut self) {
        let text = std::mem::take(&mut self.buf);
        let span = self.span.take();
        let has_break = std::mem::take(&mut self.has_break);
        if text.trim().is_empty() {
            return;
        }
        let kind = if let Some(level) = self.heading {
            BlockKind::Heading { level }
        } else if self.footnote > 0 {
            BlockKind::Footnote
        } else if self.quote > 0 {
            BlockKind::Quote
        } else if self.item > 0 {
            BlockKind::ListItem
        } else if has_break {
            BlockKind::Verse
        } else {
            BlockKind::Paragraph
        };
        self.raw.push(RawBlock {
            kind,
            text,
            chapter: 0,
            lines: span
                .zip(self.index.as_ref())
                .map(|((a, b), i)| i.lines(a, b)),
        });
    }

    fn push(&mut self, s: &str, at: std::ops::Range<usize>) {
        if self.ignored == 0 {
            self.buf.push_str(s);
            self.span = Some(self.span.map_or((at.start, at.end), |(a, _)| (a, at.end)));
        }
    }

    fn line_break(&mut self, at: std::ops::Range<usize>) {
        if self.ignored == 0 {
            self.buf.push('\n');
            self.has_break = true;
            self.span = Some(self.span.map_or((at.start, at.end), |(a, _)| (a, at.end)));
        }
    }
}

const fn level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<RawBlock>, ProjectError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ImportError::InvalidEncoding)?;
    let options = Options::ENABLE_FOOTNOTES
        | Options::ENABLE_TABLES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut s = State {
        index: Some(LineIndex::new(text.as_bytes())),
        ..State::default()
    };
    for (event, at) in Parser::new_ext(text, options).into_offset_iter() {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level: l, .. } => {
                    s.flush();
                    s.heading = Some(level(l));
                }
                Tag::BlockQuote(_) => {
                    s.flush();
                    s.quote += 1;
                }
                Tag::Item => {
                    s.flush();
                    s.item += 1;
                }
                Tag::FootnoteDefinition(_) => {
                    s.flush();
                    s.footnote += 1;
                }
                Tag::Image { .. } => s.ignored += 1,
                Tag::HtmlBlock | Tag::MetadataBlock(_) => {
                    s.flush();
                    s.ignored += 1;
                }
                Tag::Paragraph
                | Tag::CodeBlock(_)
                | Tag::List(_)
                | Tag::Table(_)
                | Tag::TableHead
                | Tag::TableRow
                | Tag::TableCell => s.flush(),
                _ => {}
            },
            Event::End(end) => {
                if !matches!(
                    end,
                    TagEnd::Emphasis
                        | TagEnd::Strong
                        | TagEnd::Strikethrough
                        | TagEnd::Superscript
                        | TagEnd::Subscript
                        | TagEnd::Link
                        | TagEnd::Image
                ) {
                    s.flush();
                }
                match end {
                    TagEnd::Heading(_) => s.heading = None,
                    TagEnd::BlockQuote(_) => s.quote = s.quote.saturating_sub(1),
                    TagEnd::Item => s.item = s.item.saturating_sub(1),
                    TagEnd::FootnoteDefinition => s.footnote = s.footnote.saturating_sub(1),
                    TagEnd::Image | TagEnd::HtmlBlock | TagEnd::MetadataBlock(_) => {
                        s.ignored = s.ignored.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            Event::Text(t) | Event::Code(t) => s.push(&t, at),
            Event::SoftBreak => s.push(" ", at),
            Event::HardBreak => s.line_break(at),
            Event::InlineHtml(h) if h.trim_start().to_ascii_lowercase().starts_with("<br") => {
                s.line_break(at);
            }
            _ => {}
        }
    }
    s.flush();
    let mut raw = s.raw;
    assign_chapters_by_heading(&mut raw);
    Ok(raw)
}
