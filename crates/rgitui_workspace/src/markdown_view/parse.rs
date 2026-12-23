//! Markdown source to a small document tree the renderer lays out.
//!
//! The tree keeps only what the renderer draws: block structure, and for each
//! run of text one flat string with the style ranges and link targets over it.
//! A flat string per block is what makes selection and copying simple — a
//! position in the rendered text is a byte offset into one of these strings.
//!
//! GitHub bodies are written for github.com, so the parser follows GFM where it
//! matters: tables, task lists, strikethrough, alerts (`> [!NOTE]`), and the
//! handful of HTML tags people actually type (`<br>`, `<kbd>`, `<details>`,
//! `<sub>`, `<img>`, and the comments PR templates are full of).

use std::ops::Range;

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd,
};

/// A parsed Markdown document.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Document {
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Block {
    Heading {
        level: u8,
        content: Inline,
    },
    Paragraph(Inline),
    Code {
        language: Option<String>,
        code: String,
    },
    Quote {
        kind: Option<QuoteKind>,
        blocks: Vec<Block>,
    },
    List(List),
    Table(Table),
    /// A paragraph made of nothing but images, shown as images.
    Images(Vec<ImageRef>),
    Rule,
}

/// The GitHub alert a block quote opens with (`> [!NOTE]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuoteKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl From<BlockQuoteKind> for QuoteKind {
    fn from(kind: BlockQuoteKind) -> Self {
        match kind {
            BlockQuoteKind::Note => QuoteKind::Note,
            BlockQuoteKind::Tip => QuoteKind::Tip,
            BlockQuoteKind::Important => QuoteKind::Important,
            BlockQuoteKind::Warning => QuoteKind::Warning,
            BlockQuoteKind::Caution => QuoteKind::Caution,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct List {
    pub ordered: bool,
    pub start: u64,
    /// Items separated by blank lines in the source; they get more space.
    pub loose: bool,
    pub items: Vec<ListItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListItem {
    /// `Some(done)` for a task-list item (`- [x] …`).
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColumnAlign {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Table {
    pub alignments: Vec<ColumnAlign>,
    pub header: Vec<Inline>,
    pub rows: Vec<Vec<Inline>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ImageRef {
    pub url: String,
    pub alt: String,
    /// Where the image leads when it sits inside a link, as a badge does.
    pub link: Option<String>,
}

/// One run of text — a paragraph, a heading, a table cell — as a flat string
/// with styles and link targets laid over byte ranges of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Inline {
    pub text: String,
    /// Contiguous, non-overlapping and covering `text` from start to end.
    pub spans: Vec<Span>,
    /// Sorted and non-overlapping.
    pub links: Vec<LinkSpan>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Span {
    pub range: Range<usize>,
    pub style: InlineStyle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct InlineStyle {
    pub strong: bool,
    pub emphasis: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LinkSpan {
    pub range: Range<usize>,
    pub url: String,
}

impl Inline {
    /// Unstyled text, such as the contents of a code block.
    pub(crate) fn from_text(text: &str) -> Self {
        let mut builder = InlineBuilder::new(InlineKind::Paragraph);
        builder.push(text, InlineStyle::default(), None);
        builder.inline
    }

    /// `text` as one link to `url`.
    pub(crate) fn linked(text: &str, url: &str) -> Self {
        let mut builder = InlineBuilder::new(InlineKind::Paragraph);
        let style = InlineStyle {
            link: true,
            ..InlineStyle::default()
        };
        builder.push(text, style, Some((0, url)));
        builder.inline
    }

    #[cfg(test)]
    pub(crate) fn plain(text: &str) -> Self {
        Self::from_text(text)
    }

    pub(crate) fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// The URL of the link covering byte `offset`, if any.
    #[cfg(test)]
    pub(crate) fn link_at(&self, offset: usize) -> Option<&str> {
        self.links
            .iter()
            .find(|link| link.range.contains(&offset))
            .map(|link| link.url.as_str())
    }
}

pub(super) fn parser_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
}

/// Parses a Markdown document, where a single line break is a space.
pub(crate) fn parse(source: &str) -> Document {
    parse_with(source, Builder::default())
}

/// Parses an issue, pull request or comment. GitHub shows every line break
/// typed into one, unlike those of a Markdown file.
pub(super) fn parse_comment(source: &str) -> Document {
    parse_with(
        source,
        Builder {
            hard_breaks: true,
            ..Builder::default()
        },
    )
}

fn parse_with(source: &str, mut builder: Builder) -> Document {
    for event in Parser::new_ext(source, parser_options()) {
        builder.event(event);
    }
    builder.finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InlineKind {
    Paragraph,
    /// Text directly inside a tight list item, or loose text from an HTML
    /// block: a paragraph nobody opened explicitly.
    Implicit,
    Heading(u8),
    Cell,
}

struct InlineBuilder {
    kind: InlineKind,
    inline: Inline,
    /// Id of the link the last run belonged to, so two adjacent links stay two.
    open_link: Option<usize>,
    /// Whether anything other than images and whitespace was added.
    has_text: bool,
    images: Vec<ImageRef>,
}

impl InlineBuilder {
    fn new(kind: InlineKind) -> Self {
        Self {
            kind,
            inline: Inline::default(),
            open_link: None,
            has_text: false,
            images: Vec::new(),
        }
    }

    fn push(&mut self, text: &str, style: InlineStyle, link: Option<(usize, &str)>) {
        if text.is_empty() {
            return;
        }
        let inline = &mut self.inline;
        let start = inline.text.len();
        inline.text.push_str(text);
        let end = inline.text.len();
        match inline.spans.last_mut() {
            Some(last) if last.style == style && last.range.end == start => last.range.end = end,
            _ => inline.spans.push(Span {
                range: start..end,
                style,
            }),
        }
        match link {
            Some((id, url)) => {
                let continues = self.open_link == Some(id)
                    && inline
                        .links
                        .last()
                        .is_some_and(|last| last.range.end == start);
                if continues {
                    if let Some(last) = inline.links.last_mut() {
                        last.range.end = end;
                    }
                } else {
                    inline.links.push(LinkSpan {
                        range: start..end,
                        url: url.to_string(),
                    });
                }
                self.open_link = Some(id);
            }
            None => self.open_link = None,
        }
    }

    /// Drops trailing whitespace (an HTML block's last line break, a hard break
    /// at the end of a paragraph) so blocks do not end in an empty line.
    fn trim_end(&mut self) {
        let inline = &mut self.inline;
        let trimmed = inline.text.trim_end().len();
        if trimmed == inline.text.len() {
            return;
        }
        inline.text.truncate(trimmed);
        inline.spans.retain_mut(|span| {
            span.range.end = span.range.end.min(trimmed);
            span.range.start < span.range.end
        });
        inline.links.retain_mut(|link| {
            link.range.end = link.range.end.min(trimmed);
            link.range.start < link.range.end
        });
    }
}

enum Frame {
    Root(Vec<Block>),
    Quote {
        kind: Option<QuoteKind>,
        blocks: Vec<Block>,
    },
    List(List),
    Item(ListItem),
}

#[derive(Default)]
struct TableBuilder {
    alignments: Vec<ColumnAlign>,
    header: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    row: Vec<Inline>,
}

struct ImageBuilder {
    url: String,
    alt: String,
}

#[derive(Default)]
struct StyleState {
    strong: u32,
    emphasis: u32,
    strikethrough: u32,
    code: u32,
    /// Open links, innermost last, with the id each was given.
    links: Vec<(usize, String)>,
    next_link_id: usize,
}

impl StyleState {
    fn current(&self) -> InlineStyle {
        InlineStyle {
            strong: self.strong > 0,
            emphasis: self.emphasis > 0,
            strikethrough: self.strikethrough > 0,
            code: self.code > 0,
            link: !self.links.is_empty(),
        }
    }

    fn open_link(&mut self, url: String) {
        let id = self.next_link_id;
        self.next_link_id += 1;
        self.links.push((id, url));
    }
}

/// How many quotes, lists and list items may sit inside one another. Markdown
/// sets no limit and a comment can be tens of thousands of `>` long; the
/// renderer, layout and paint all recurse once per level, so content nested
/// deeper than anything written by hand joins the deepest level kept.
const MAX_NESTING: usize = 32;

pub(super) struct Builder {
    /// Show every line break in the source.
    hard_breaks: bool,
    frames: Vec<Frame>,
    /// Containers opened past [`MAX_NESTING`], which have no frame of their
    /// own to close.
    flattened: usize,
    inline: Option<InlineBuilder>,
    style: StyleState,
    code: Option<(Option<String>, String)>,
    table: Option<TableBuilder>,
    image: Option<ImageBuilder>,
    /// Inside an HTML comment that spans several HTML events.
    in_html_comment: bool,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            hard_breaks: false,
            frames: vec![Frame::Root(Vec::new())],
            flattened: 0,
            inline: None,
            style: StyleState::default(),
            code: None,
            table: None,
            image: None,
            in_html_comment: false,
        }
    }
}

impl Builder {
    pub(super) fn finish(mut self) -> Document {
        self.close_inline();
        while self.frames.len() > 1 {
            self.close_frame();
        }
        match self.frames.pop() {
            Some(Frame::Root(blocks)) => Document { blocks },
            _ => Document::default(),
        }
    }

    pub(super) fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text),
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.style.code += 1;
                self.text(&text);
                self.style.code -= 1;
            }
            Event::Html(html) | Event::InlineHtml(html) => self.html(&html),
            Event::FootnoteReference(label) => self.text(&format!("[{label}]")),
            // A line break in the source reads as a space, except where the
            // line already ended with an explicit break (`<br>` at a line end).
            Event::SoftBreak => {
                if !self.at_line_start() {
                    self.text(if self.hard_breaks { "\n" } else { " " });
                }
            }
            Event::HardBreak => self.text("\n"),
            Event::Rule => {
                self.close_inline();
                self.push_block(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                if let Some(Frame::Item(item)) = self
                    .frames
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame, Frame::Item(_)))
                {
                    item.task = Some(done);
                }
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                self.close_inline();
                if let Some(Frame::Item(_)) = self.frames.last() {
                    self.mark_enclosing_list_loose();
                }
                self.inline = Some(InlineBuilder::new(InlineKind::Paragraph));
            }
            Tag::Heading { level, .. } => {
                self.close_inline();
                self.inline = Some(InlineBuilder::new(InlineKind::Heading(level as u8)));
            }
            Tag::BlockQuote(kind) => self.open_frame(Frame::Quote {
                kind: kind.map(QuoteKind::from),
                blocks: Vec::new(),
            }),
            Tag::FootnoteDefinition(_) => self.open_frame(Frame::Quote {
                kind: None,
                blocks: Vec::new(),
            }),
            Tag::CodeBlock(kind) => {
                self.close_inline();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                        .next()
                        .filter(|lang| !lang.is_empty())
                        .map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((language, String::new()));
            }
            Tag::HtmlBlock => self.close_inline(),
            Tag::List(start) => self.open_frame(Frame::List(List {
                ordered: start.is_some(),
                start: start.unwrap_or(1),
                loose: false,
                items: Vec::new(),
            })),
            Tag::Item => self.open_frame(Frame::Item(ListItem {
                task: None,
                blocks: Vec::new(),
            })),
            Tag::Table(alignments) => {
                self.close_inline();
                self.table = Some(TableBuilder {
                    alignments: alignments
                        .into_iter()
                        .map(|alignment| match alignment {
                            Alignment::Center => ColumnAlign::Center,
                            Alignment::Right => ColumnAlign::End,
                            Alignment::None | Alignment::Left => ColumnAlign::Start,
                        })
                        .collect(),
                    ..TableBuilder::default()
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.row.clear();
                }
            }
            Tag::TableCell => self.inline = Some(InlineBuilder::new(InlineKind::Cell)),
            Tag::Emphasis => self.style.emphasis += 1,
            Tag::Strong => self.style.strong += 1,
            Tag::Strikethrough => self.style.strikethrough += 1,
            Tag::Link { dest_url, .. } => self.style.open_link(dest_url.to_string()),
            Tag::Image { dest_url, .. } => {
                self.image = Some(ImageBuilder {
                    url: dest_url.to_string(),
                    alt: String::new(),
                });
            }
            Tag::Superscript
            | Tag::Subscript
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::HtmlBlock => self.close_inline(),
            TagEnd::TableCell => {
                if let Some(mut builder) = self.inline.take() {
                    builder.trim_end();
                    if let Some(table) = self.table.as_mut() {
                        table.row.push(builder.inline);
                    }
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.header = std::mem::take(&mut table.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.push_block(Block::Table(Table {
                        alignments: table.alignments,
                        header: table.header,
                        rows: table.rows,
                    }));
                }
            }
            TagEnd::CodeBlock => {
                if let Some((language, mut code)) = self.code.take() {
                    if code.ends_with('\n') {
                        code.pop();
                    }
                    self.push_block(Block::Code { language, code });
                }
            }
            TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition | TagEnd::List(_) | TagEnd::Item => {
                self.close_inline();
                if self.flattened > 0 {
                    self.flattened -= 1;
                } else {
                    self.close_frame();
                }
            }
            TagEnd::Emphasis => self.style.emphasis = self.style.emphasis.saturating_sub(1),
            TagEnd::Strong => self.style.strong = self.style.strong.saturating_sub(1),
            TagEnd::Strikethrough => {
                self.style.strikethrough = self.style.strikethrough.saturating_sub(1)
            }
            TagEnd::Link => {
                self.style.links.pop();
            }
            TagEnd::Image => {
                if let Some(image) = self.image.take() {
                    self.add_image(image);
                }
            }
            TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    /// Whether a run of text is open and has something in it.
    pub(super) fn has_open_text(&self) -> bool {
        self.inline
            .as_ref()
            .is_some_and(|builder| !builder.inline.text.is_empty())
    }

    pub(super) fn text(&mut self, text: &str) {
        if let Some((_, code)) = self.code.as_mut() {
            code.push_str(text);
            return;
        }
        if let Some(image) = self.image.as_mut() {
            image.alt.push_str(text);
            return;
        }
        let style = self.style.current();
        let link = self.style.links.last().map(|(id, url)| (*id, url.as_str()));
        let builder = self
            .inline
            .get_or_insert_with(|| InlineBuilder::new(InlineKind::Implicit));
        if !text.trim().is_empty() {
            builder.has_text = true;
        }
        builder.push(text, style, link);
    }

    fn at_line_start(&self) -> bool {
        self.inline.as_ref().is_none_or(|builder| {
            builder.inline.text.is_empty() || builder.inline.text.ends_with('\n')
        })
    }

    /// An image inside running text reads as a link to the image, labelled with
    /// its alt text; a paragraph of nothing but images becomes [`Block::Images`]
    /// when it closes.
    fn add_image(&mut self, image: ImageBuilder) {
        let label = if image.alt.trim().is_empty() {
            image.url.clone()
        } else {
            image.alt.clone()
        };
        // Inside a link the image is the link's label: it leads where the
        // link does, not to its own file.
        let enclosing = self.style.links.last().cloned();
        let (id, target) = match &enclosing {
            Some((id, url)) => (*id, url.as_str()),
            None => {
                let id = self.style.next_link_id;
                self.style.next_link_id += 1;
                (id, image.url.as_str())
            }
        };
        let style = InlineStyle {
            link: true,
            ..self.style.current()
        };
        let builder = self
            .inline
            .get_or_insert_with(|| InlineBuilder::new(InlineKind::Implicit));
        builder.push(&label, style, Some((id, target)));
        builder.images.push(ImageRef {
            url: image.url,
            alt: image.alt,
            link: enclosing.map(|(_, url)| url),
        });
    }

    fn html(&mut self, html: &str) {
        for token in html_tokens(html, &mut self.in_html_comment) {
            match token {
                HtmlToken::Text(text) => {
                    let text = decode_entities(&text);
                    // Source line breaks inside raw HTML are layout, not content.
                    let text = text.replace(['\r', '\n'], " ");
                    let text = if self.at_line_start() {
                        text.trim_start()
                    } else {
                        text.as_str()
                    };
                    if text.is_empty() || (self.inline.is_none() && text.trim().is_empty()) {
                        continue;
                    }
                    self.text(text);
                }
                HtmlToken::Tag(tag) => self.html_tag(tag),
            }
        }
    }

    fn html_tag(&mut self, tag: HtmlTag) {
        let HtmlTag {
            name,
            closing,
            attributes,
        } = tag;
        match name.as_str() {
            "br" => self.text("\n"),
            // A summary is a line of its own, shown as a lead-in.
            "summary" => {
                self.break_for_html_block();
                adjust(&mut self.style.strong, closing);
            }
            "b" | "strong" => adjust(&mut self.style.strong, closing),
            "i" | "em" => adjust(&mut self.style.emphasis, closing),
            "s" | "del" | "strike" => adjust(&mut self.style.strikethrough, closing),
            "code" | "kbd" | "samp" | "tt" => adjust(&mut self.style.code, closing),
            "a" => {
                if closing {
                    self.style.links.pop();
                } else if let Some(href) = attribute(&attributes, "href") {
                    self.style.open_link(href.to_string());
                }
            }
            "img" => {
                if let Some(src) = attribute(&attributes, "src") {
                    let alt = attribute(&attributes, "alt").unwrap_or_default();
                    self.add_image(ImageBuilder {
                        url: src.to_string(),
                        alt: decode_entities(alt),
                    });
                }
            }
            // Block-level tags end the paragraph they interrupt.
            "p" | "div" | "details" | "table" | "tr" | "ul" | "ol" | "li" | "h1" | "h2" | "h3"
            | "h4" | "h5" | "h6" | "hr" | "blockquote" | "pre" => self.break_for_html_block(),
            _ => {}
        }
    }

    /// Ends the paragraph a block-level HTML tag interrupts. A table cell has
    /// no paragraph to end short of ending the cell, which would spill the
    /// rest of its content out of the table, so there the tag starts a line.
    fn break_for_html_block(&mut self) {
        let in_cell = self
            .inline
            .as_ref()
            .is_some_and(|builder| matches!(builder.kind, InlineKind::Cell));
        if !in_cell {
            self.close_inline();
        } else if !self.at_line_start() {
            self.text("\n");
        }
    }

    /// Opens a quote, list or list item, unless that would nest deeper than
    /// [`MAX_NESTING`]; then its content goes into the container already open.
    fn open_frame(&mut self, frame: Frame) {
        self.close_inline();
        if self.frames.len() > MAX_NESTING {
            self.flattened += 1;
        } else {
            self.frames.push(frame);
        }
    }

    fn close_inline(&mut self) {
        let Some(mut builder) = self.inline.take() else {
            return;
        };
        builder.trim_end();
        match builder.kind {
            InlineKind::Heading(level) => {
                if !builder.inline.is_blank() {
                    self.push_block(Block::Heading {
                        level,
                        content: builder.inline,
                    });
                }
            }
            InlineKind::Paragraph | InlineKind::Implicit => {
                if builder.inline.is_blank() {
                    return;
                }
                if !builder.has_text && !builder.images.is_empty() {
                    self.push_block(Block::Images(builder.images));
                } else {
                    self.push_block(Block::Paragraph(builder.inline));
                }
            }
            InlineKind::Cell => {
                if let Some(table) = self.table.as_mut() {
                    table.row.push(builder.inline);
                }
            }
        }
    }

    fn close_frame(&mut self) {
        if self.frames.len() <= 1 {
            return;
        }
        let Some(frame) = self.frames.pop() else {
            return;
        };
        match frame {
            Frame::Root(blocks) => self.frames.push(Frame::Root(blocks)),
            Frame::Quote { kind, blocks } => self.push_block(Block::Quote { kind, blocks }),
            Frame::List(list) => self.push_block(Block::List(list)),
            Frame::Item(item) => match self.frames.last_mut() {
                Some(Frame::List(list)) => list.items.push(item),
                _ => {
                    for block in item.blocks {
                        self.push_block(block);
                    }
                }
            },
        }
    }

    fn push_block(&mut self, block: Block) {
        match self.frames.last_mut() {
            Some(Frame::Root(blocks)) | Some(Frame::Quote { blocks, .. }) => blocks.push(block),
            Some(Frame::Item(item)) => item.blocks.push(block),
            Some(Frame::List(list)) => list.items.push(ListItem {
                task: None,
                blocks: vec![block],
            }),
            None => self.frames.push(Frame::Root(vec![block])),
        }
    }

    fn mark_enclosing_list_loose(&mut self) {
        if let Some(Frame::List(list)) = self
            .frames
            .iter_mut()
            .rev()
            .find(|frame| matches!(frame, Frame::List(_)))
        {
            list.loose = true;
        }
    }
}

fn adjust(counter: &mut u32, closing: bool) {
    if closing {
        *counter = counter.saturating_sub(1);
    } else {
        *counter += 1;
    }
}

#[derive(Debug, PartialEq)]
struct HtmlTag {
    name: String,
    closing: bool,
    attributes: Vec<(String, String)>,
}

#[derive(Debug, PartialEq)]
enum HtmlToken {
    Text(String),
    Tag(HtmlTag),
}

fn attribute<'a>(attributes: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Splits raw HTML into text and tags. Comments are dropped, including ones
/// that span several HTML events (`in_comment` carries the state across).
/// Anything that does not look like a tag is kept as text.
fn html_tokens(html: &str, in_comment: &mut bool) -> Vec<HtmlToken> {
    let mut tokens = Vec::new();
    let mut rest = html;
    loop {
        if *in_comment {
            match rest.find("-->") {
                Some(end) => {
                    rest = &rest[end + 3..];
                    *in_comment = false;
                }
                None => return tokens,
            }
        }
        let Some(open) = rest.find('<') else {
            if !rest.is_empty() {
                tokens.push(HtmlToken::Text(rest.to_string()));
            }
            return tokens;
        };
        if open > 0 {
            tokens.push(HtmlToken::Text(rest[..open].to_string()));
        }
        rest = &rest[open..];
        if let Some(after) = rest.strip_prefix("<!--") {
            *in_comment = true;
            rest = after;
            continue;
        }
        let Some(close) = tag_end(rest) else {
            tokens.push(HtmlToken::Text(rest.to_string()));
            return tokens;
        };
        let inner = &rest[1..close];
        match parse_tag(inner) {
            Some(tag) => tokens.push(HtmlToken::Tag(tag)),
            None => tokens.push(HtmlToken::Text(rest[..=close].to_string())),
        }
        rest = &rest[close + 1..];
    }
}

/// Byte index of the `>` closing the tag that starts `source`, skipping any
/// inside quoted attribute values.
fn tag_end(source: &str) -> Option<usize> {
    let mut quote = None;
    for (index, c) in source.char_indices().skip(1) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"') | (None, '\'') => quote = Some(c),
            (None, '>') => return Some(index),
            (None, '<') => return None,
            _ => {}
        }
    }
    None
}

fn parse_tag(inner: &str) -> Option<HtmlTag> {
    let inner = inner.trim();
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, inner),
    };
    let inner = inner.strip_suffix('/').unwrap_or(inner);
    let name_end = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let name = &inner[..name_end];
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(HtmlTag {
        name: name.to_ascii_lowercase(),
        closing,
        attributes: parse_attributes(&inner[name_end..]),
    })
}

fn parse_attributes(source: &str) -> Vec<(String, String)> {
    let mut attributes = Vec::new();
    let mut rest = source.trim_start();
    while !rest.is_empty() {
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(rest.len());
        let name = rest[..name_end].to_ascii_lowercase();
        rest = rest[name_end..].trim_start();
        let mut value = String::new();
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let (parsed, remainder) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let body = &after[1..];
                    match body.find(quote) {
                        Some(end) => (&body[..end], &body[end + 1..]),
                        None => (body, ""),
                    }
                }
                _ => {
                    let end = after.find(char::is_whitespace).unwrap_or(after.len());
                    (&after[..end], &after[end..])
                }
            };
            value = parsed.to_string();
            rest = remainder.trim_start();
        }
        if name.is_empty() {
            // Not an attribute at all; skip one character so the loop advances.
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str().trim_start();
            continue;
        }
        attributes.push((name, value));
    }
    attributes
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    text.replace("&nbsp;", "\u{a0}")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Every run of text in `document`, in reading order. Used by tests and by
/// "copy as plain text".
pub(crate) fn plain_text(document: &Document) -> String {
    fn walk(blocks: &[Block], out: &mut Vec<String>) {
        for block in blocks {
            match block {
                Block::Heading { content, .. } | Block::Paragraph(content) => {
                    out.push(content.text.clone())
                }
                Block::Code { code, .. } => out.push(code.clone()),
                Block::Quote { blocks, .. } => walk(blocks, out),
                Block::List(list) => {
                    for item in &list.items {
                        walk(&item.blocks, out);
                    }
                }
                Block::Table(table) => {
                    let row_text = |row: &[Inline]| {
                        row.iter()
                            .map(|cell| cell.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\t")
                    };
                    out.push(row_text(&table.header));
                    for row in &table.rows {
                        out.push(row_text(row));
                    }
                }
                Block::Images(images) => {
                    for image in images {
                        out.push(image.alt.clone());
                    }
                }
                Block::Rule => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&document.blocks, &mut out);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraph(block: &Block) -> &Inline {
        match block {
            Block::Paragraph(inline) => inline,
            other => panic!("expected a paragraph, got {other:?}"),
        }
    }

    fn styled(inline: &Inline, text: &str) -> InlineStyle {
        let start = inline
            .text
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} not in {:?}", inline.text));
        inline
            .spans
            .iter()
            .find(|span| span.range.contains(&start))
            .map(|span| span.style)
            .expect("every byte is covered by a span")
    }

    fn spans_cover_text(inline: &Inline) {
        let mut cursor = 0;
        for span in &inline.spans {
            assert_eq!(span.range.start, cursor, "gap or overlap in {inline:?}");
            cursor = span.range.end;
        }
        assert_eq!(cursor, inline.text.len(), "spans stop short in {inline:?}");
    }

    #[test]
    fn empty_source_is_an_empty_document() {
        assert!(parse("").blocks.is_empty());
        assert!(parse("   \n\n").blocks.is_empty());
    }

    #[test]
    fn plain_paragraph() {
        let doc = parse("Hello world");
        assert_eq!(
            doc.blocks,
            vec![Block::Paragraph(Inline::plain("Hello world"))]
        );
    }

    #[test]
    fn headings_keep_their_level_and_inline_code() {
        let doc = parse("# One\n\n## Two with `code`\n\n###### Six");
        let levels: Vec<u8> = doc
            .blocks
            .iter()
            .map(|block| match block {
                Block::Heading { level, .. } => *level,
                other => panic!("expected a heading, got {other:?}"),
            })
            .collect();
        assert_eq!(levels, vec![1, 2, 6]);
        let Block::Heading { content, .. } = &doc.blocks[1] else {
            unreachable!()
        };
        assert_eq!(content.text, "Two with code");
        assert!(styled(content, "code").code);
    }

    #[test]
    fn nested_inline_styles_combine() {
        let doc = parse("**bold `code` and *both*** ~~gone~~ [**link**](https://x.test)");
        let inline = paragraph(&doc.blocks[0]);
        spans_cover_text(inline);
        let code = styled(inline, "code");
        assert!(code.strong && code.code, "{code:?}");
        let both = styled(inline, "both");
        assert!(both.strong && both.emphasis);
        assert!(styled(inline, "gone").strikethrough);
        let link = styled(inline, "link");
        assert!(link.link && link.strong);
        assert_eq!(inline.links.len(), 1);
        assert_eq!(inline.links[0].url, "https://x.test");
        assert_eq!(&inline.text[inline.links[0].range.clone()], "link");
    }

    #[test]
    fn adjacent_links_to_the_same_url_stay_separate() {
        let doc = parse("[a](https://x.test)[b](https://x.test)");
        let inline = paragraph(&doc.blocks[0]);
        assert_eq!(inline.links.len(), 2);
    }

    #[test]
    fn fenced_code_keeps_its_language_and_whitespace() {
        let doc = parse("```rust title=\"x\"\nfn main() {\n    x;   \n}\n```");
        assert_eq!(
            doc.blocks,
            vec![Block::Code {
                language: Some("rust".into()),
                code: "fn main() {\n    x;   \n}".into(),
            }]
        );
        let doc = parse("    indented\n");
        assert_eq!(
            doc.blocks,
            vec![Block::Code {
                language: None,
                code: "indented".into(),
            }]
        );
    }

    #[test]
    fn a_nested_list_follows_its_parent_item_text() {
        let doc = parse("- **Parent** text\n  - child\n  - child two\n- next");
        let Block::List(list) = &doc.blocks[0] else {
            panic!("expected a list")
        };
        assert!(!list.loose);
        let first = &list.items[0].blocks;
        assert_eq!(paragraph(&first[0]).text, "Parent text");
        assert!(matches!(&first[1], Block::List(nested) if nested.items.len() == 2));
        assert_eq!(list.items.len(), 2);
    }

    #[test]
    fn text_after_a_nested_list_stays_in_its_item_in_order() {
        let doc = parse("- lead\n  - child\n\n  tail\n- next");
        let Block::List(list) = &doc.blocks[0] else {
            panic!("expected a list")
        };
        let first = &list.items[0].blocks;
        assert_eq!(first.len(), 3, "{first:?}");
        assert_eq!(paragraph(&first[0]).text, "lead");
        assert!(matches!(first[1], Block::List(_)));
        assert_eq!(paragraph(&first[2]).text, "tail");
        assert!(list.loose);
    }

    #[test]
    fn ordered_lists_keep_their_start_number() {
        let doc = parse("3. three\n4. four");
        let Block::List(list) = &doc.blocks[0] else {
            panic!("expected a list")
        };
        assert!(list.ordered);
        assert_eq!(list.start, 3);
    }

    #[test]
    fn task_list_items_carry_their_state() {
        let doc = parse("- [x] done\n- [ ] open\n- plain");
        let Block::List(list) = &doc.blocks[0] else {
            panic!("expected a list")
        };
        let tasks: Vec<Option<bool>> = list.items.iter().map(|item| item.task).collect();
        assert_eq!(tasks, vec![Some(true), Some(false), None]);
        assert_eq!(paragraph(&list.items[0].blocks[0]).text, "done");
    }

    #[test]
    fn block_quotes_nest_and_carry_alert_kinds() {
        let doc = parse("> outer\n>\n> > inner");
        let Block::Quote { kind, blocks } = &doc.blocks[0] else {
            panic!("expected a quote")
        };
        assert_eq!(*kind, None);
        assert!(matches!(blocks[1], Block::Quote { .. }));

        let doc = parse("> [!WARNING]\n> Careful.");
        assert!(matches!(
            &doc.blocks[0],
            Block::Quote { kind: Some(QuoteKind::Warning), blocks } if paragraph(&blocks[0]).text == "Careful."
        ));
    }

    #[test]
    fn tables_keep_header_rows_and_alignment() {
        let doc = parse("| a | b | c |\n|:--|:-:|--:|\n| 1 | `2` | **3** |");
        let Block::Table(table) = &doc.blocks[0] else {
            panic!("expected a table")
        };
        assert_eq!(
            table.alignments,
            vec![ColumnAlign::Start, ColumnAlign::Center, ColumnAlign::End]
        );
        let header: Vec<&str> = table.header.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(header, vec!["a", "b", "c"]);
        assert_eq!(table.rows.len(), 1);
        assert!(styled(&table.rows[0][1], "2").code);
        assert!(styled(&table.rows[0][2], "3").strong);
    }

    #[test]
    fn breaks_soft_and_hard() {
        let doc = parse("one  \ntwo\nthree");
        assert_eq!(paragraph(&doc.blocks[0]).text, "one\ntwo three");
    }

    #[test]
    fn a_comment_shows_the_line_breaks_typed_into_it() {
        let doc = parse_comment("one\ntwo<br>\nthree\n\n- a\n  b");
        assert_eq!(plain_text(&doc), "one\ntwo\nthree\na\nb");
    }

    #[test]
    fn inline_html_maps_to_styles_and_breaks() {
        let doc = parse("Press <kbd>Ctrl</kbd>+<kbd>C</kbd>.<br>Next <b>bold</b> H<sub>2</sub>O");
        let inline = paragraph(&doc.blocks[0]);
        assert_eq!(inline.text, "Press Ctrl+C.\nNext bold H2O");

        let doc = parse("Line one<br>\nLine two");
        assert_eq!(paragraph(&doc.blocks[0]).text, "Line one\nLine two");
        assert!(styled(inline, "Ctrl").code);
        assert!(!styled(inline, "+").code);
        assert!(styled(inline, "bold").strong);
        spans_cover_text(inline);
    }

    #[test]
    fn html_comments_vanish_even_across_lines() {
        let doc = parse("<!--\nPR template\nnotes\n-->\n\nBody text <!-- hidden --> stays.");
        assert_eq!(doc.blocks.len(), 1, "{doc:?}");
        assert_eq!(paragraph(&doc.blocks[0]).text, "Body text  stays.");
    }

    #[test]
    fn details_shows_its_summary_and_content() {
        let doc = parse("<details>\n<summary>More</summary>\n\nHidden `code`.\n\n</details>");
        let texts: Vec<&str> = doc
            .blocks
            .iter()
            .map(|block| paragraph(block).text.as_str())
            .collect();
        assert_eq!(texts, vec!["More", "Hidden code."]);
        assert!(styled(paragraph(&doc.blocks[0]), "More").strong);
    }

    #[test]
    fn an_image_only_paragraph_is_an_image_block() {
        let doc = parse("![shot](https://example.com/a.png)");
        assert_eq!(
            doc.blocks,
            vec![Block::Images(vec![ImageRef {
                url: "https://example.com/a.png".into(),
                alt: "shot".into(),
                link: None,
            }])]
        );
    }

    #[test]
    fn an_image_in_running_text_is_a_link_labelled_by_its_alt_text() {
        let doc = parse("See ![the diagram](https://example.com/d.png) here.");
        let inline = paragraph(&doc.blocks[0]);
        assert_eq!(inline.text, "See the diagram here.");
        assert_eq!(inline.link_at(5), Some("https://example.com/d.png"));
    }

    #[test]
    fn html_img_tags_are_images() {
        let doc =
            parse("<img width=\"300\" alt=\"Screen shot\" src=\"https://example.com/s.png\">");
        assert_eq!(
            doc.blocks,
            vec![Block::Images(vec![ImageRef {
                url: "https://example.com/s.png".into(),
                alt: "Screen shot".into(),
                link: None,
            }])]
        );
    }

    #[test]
    fn an_image_inside_a_link_leads_where_the_link_does() {
        let badge = parse("[![CI](https://example.com/badge.svg)](https://example.com/run)");
        assert_eq!(
            badge.blocks,
            vec![Block::Images(vec![ImageRef {
                url: "https://example.com/badge.svg".into(),
                alt: "CI".into(),
                link: Some("https://example.com/run".into()),
            }])]
        );

        let doc = parse("Status: [![CI](https://example.com/badge.svg)](https://example.com/run)");
        let inline = paragraph(&doc.blocks[0]);
        assert_eq!(inline.text, "Status: CI");
        assert_eq!(inline.link_at(8), Some("https://example.com/run"));
    }

    #[test]
    fn nesting_past_the_limit_is_flattened_instead_of_followed() {
        fn depth(blocks: &[Block]) -> usize {
            blocks
                .iter()
                .map(|block| match block {
                    Block::Quote { blocks, .. } => 1 + depth(blocks),
                    Block::List(list) => {
                        1 + list
                            .items
                            .iter()
                            .map(|item| depth(&item.blocks))
                            .max()
                            .unwrap_or(0)
                    }
                    _ => 0,
                })
                .max()
                .unwrap_or(0)
        }

        let quotes = parse(&format!("{} deep", ">".repeat(5_000)));
        assert!(
            depth(&quotes.blocks) <= MAX_NESTING,
            "{}",
            depth(&quotes.blocks)
        );
        let mut innermost = &quotes.blocks;
        while let Some(Block::Quote { blocks, .. }) = innermost.first() {
            innermost = blocks;
        }
        assert_eq!(paragraph(&innermost[0]).text, "deep");

        let lists = parse(&format!("{}deep", "- ".repeat(2_000)));
        assert!(
            depth(&lists.blocks) <= MAX_NESTING,
            "{}",
            depth(&lists.blocks)
        );

        let shallow = parse("> > - still nested");
        assert_eq!(depth(&shallow.blocks), 3);
    }

    #[test]
    fn block_html_inside_a_table_cell_stays_in_the_cell() {
        let doc = parse("| a | b |\n|---|---|\n| x | <ul><li>one</li><li>two</li></ul> |\n");
        assert_eq!(doc.blocks.len(), 1, "{:?}", doc.blocks);
        let Block::Table(table) = &doc.blocks[0] else {
            panic!("{:?}", doc.blocks[0]);
        };
        assert_eq!(table.rows.len(), 1);
        let cells: Vec<&str> = table.rows[0]
            .iter()
            .map(|cell| cell.text.as_str())
            .collect();
        assert_eq!(cells, vec!["x", "one\ntwo"]);
    }

    #[test]
    fn rules_split_blocks() {
        let doc = parse("a\n\n---\n\nb");
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(doc.blocks[1], Block::Rule);
    }

    #[test]
    fn plain_text_reads_in_order() {
        let doc = parse("# T\n\n- a\n  - b\n\n| x | y |\n|---|---|\n| 1 | 2 |");
        assert_eq!(plain_text(&doc), "T\na\nb\nx\ty\n1\t2");
    }

    #[test]
    fn the_owners_pr_body_parses_every_bullet_in_order() {
        let source = "## Bugs fixed on the way\n\n\
- **Typed outcomes instead of string matching.**\n  \
- Merge, pull and rebase signalled a conflict by prefixing `\"CONFLICT:\"`.\n  \
- All four now return a flag.\n\
- **Counts take the singular at one:** \"1 conflict detected\".\n\n\
## Verified\n\n\
- `cargo clippy --workspace --all-targets -D warnings`: clean.\n";
        let doc = parse(source);
        let text = plain_text(&doc);
        let typed = text.find("Typed outcomes").expect("lead-in kept");
        let merge = text.find("Merge, pull").expect("nested item kept");
        assert!(typed < merge, "the lead-in comes before its nested list");
        let Block::List(verified) = &doc.blocks[3] else {
            panic!("expected the Verified list, got {:?}", doc.blocks[3])
        };
        let first = paragraph(&verified.items[0].blocks[0]);
        assert!(styled(first, "cargo clippy --workspace").code);
        assert!(!styled(first, ": clean").code);
    }
}
