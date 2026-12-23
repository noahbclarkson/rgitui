//! Lays a parsed [`Document`] out as gpui elements.
//!
//! Every run of text gets an explicit colour. Nothing is left to inherit,
//! because the panels these bodies sit in do not all set a text colour, and
//! gpui's default is black — which is how plain paragraphs in pull-request
//! descriptions came out black on a dark panel.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, image_cache, img, px, relative, rems, retain_all, AnyElement, App, ElementId, FontStyle,
    FontWeight, Global, HighlightStyle, Hsla, ImageSource, InteractiveText, ObjectFit, Rems, Rgba,
    SharedString, SharedUri, StrikethroughStyle, StyledImage, StyledText, UnderlineStyle,
};
use rgitui_i18n::t;
use rgitui_theme::contrast::{contrast_ratio, MIN_SECONDARY_TEXT_CONTRAST, MIN_TEXT_CONTRAST};
use rgitui_theme::{ActiveTheme, Color, StatusColors, StyledExt, ThemeColors};
use rgitui_ui::{
    Icon, IconName, IconSize, SelectableText, SelectionColors, Separator, TextKey, Tooltip,
};

use super::parse::{Block, ColumnAlign, Document, ImageRef, Inline, LinkSpan, List, QuoteKind};
use super::SelectionScope;

/// The address a link may hand to the system, or `None` for one it may not.
///
/// The text can be anyone's: a `file:` link would open a local file or app,
/// and an app's own scheme would drive that app. What is opened is the address
/// as it was parsed for this check, not the text it was read from.
fn openable(url: &str) -> Option<String> {
    let url = http_client::Url::parse(url).ok()?;
    matches!(url.scheme(), "http" | "https" | "mailto").then(|| url.into())
}

fn open_link(url: &str, cx: &App) {
    if let Some(url) = openable(url) {
        cx.open_url(&url);
    }
}

/// What pointing at a link says: where it goes, and whether clicking it does
/// anything.
fn link_tooltip(url: &str) -> SharedString {
    if openable(url).is_some() {
        url.to_string().into()
    } else {
        t!("markdown.link_not_opened", url = url)
    }
}

/// Which images on the web a body loads by itself. One that it does not load
/// shows as a button that does, except with [`RemoteImages::Never`], where it
/// shows as a link.
///
/// Loading an image tells the site that hosts it who is reading, and when.
/// Anyone who can comment on a pull request can put one there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RemoteImages {
    #[default]
    Never,
    /// Those GitHub hosts itself, which knows the text was opened anyway.
    GithubOnly,
    Anywhere,
}

/// Whether GitHub itself serves the image at `url`: an attachment, a file in a
/// repository, a workflow badge, or an image behind its proxy.
///
/// Only paths known to serve files count on `github.com`, so that nothing else
/// there can send the request on to another site.
fn is_hosted_by_github(url: &http_client::Url) -> bool {
    if url.scheme() != "https" || url.port().is_some() || !url.username().is_empty() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.ends_with(".githubusercontent.com") || host == "github.githubassets.com" {
        return true;
    }
    let mut path = url.path_segments().into_iter().flatten();
    host == "github.com"
        && match (path.next(), path.next(), path.next()) {
            (Some("user-attachments"), Some("assets"), Some(_)) => true,
            (_, Some(_), Some("assets" | "raw")) => true,
            (_, Some(_), Some("actions" | "workflows")) => url.path().ends_with("/badge.svg"),
            _ => false,
        }
}

/// The images from other sites the user asked to see, until the app exits.
#[derive(Default)]
struct RequestedImages(HashSet<String>);

impl Global for RequestedImages {}

fn request_image(url: String, cx: &mut App) {
    cx.default_global::<RequestedImages>().0.insert(url);
    cx.refresh_windows();
}

/// What becomes of one image on the web.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteImage {
    Load(String),
    /// Load it when asked to; `host` is who would learn of it.
    Offer {
        url: String,
        host: String,
    },
    Link,
}

fn remote_image(url: &str, images: RemoteImages, requested: &HashSet<String>) -> RemoteImage {
    let parsed = match http_client::Url::parse(url) {
        Ok(parsed) if parsed.scheme() == "https" => parsed,
        _ => return RemoteImage::Link,
    };
    let load = match images {
        RemoteImages::Never => return RemoteImage::Link,
        RemoteImages::GithubOnly => {
            is_hosted_by_github(&parsed) || requested.contains(parsed.as_str())
        }
        RemoteImages::Anywhere => true,
    };
    if load {
        return RemoteImage::Load(parsed.into());
    }
    let host = parsed.host_str().unwrap_or_default().to_string();
    RemoteImage::Offer {
        url: parsed.into(),
        host,
    }
}

/// How large the text is set: `Compact` for side panels, `Document` for a
/// reading pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MarkdownScale {
    #[default]
    Compact,
    Document,
}

/// What kind of text a body is, which decides how its line breaks and stray
/// markup read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MarkdownFlavor {
    /// A Markdown file: a single line break is a space.
    #[default]
    Document,
    /// An issue, pull request or comment: every line break shows, as on
    /// github.com.
    Comment,
    /// A commit message: shown as typed wherever Markdown would drop or
    /// rearrange what the author wrote.
    CommitMessage,
}

/// Resolves an image destination to something gpui can draw, or `None` to
/// show the image's alt text as a link instead.
pub type ImageResolver = Rc<dyn Fn(&str) -> Option<ImageSource>>;

/// A GitHub repository `#123` and commit SHAs link into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRepoRef {
    pub owner: String,
    pub repo: String,
}

/// How a body is rendered. `MarkdownOptions::default()` is what
/// [`super::render_markdown`] uses.
#[derive(Clone, Default)]
pub struct MarkdownOptions {
    pub scale: MarkdownScale,
    pub flavor: MarkdownFlavor,
    /// Colour of body text; the theme's text colour when `None`.
    pub text_color: Option<Hsla>,
    /// Links `#123`, `owner/repo#123` and commit SHAs to this repository.
    pub github: Option<GithubRepoRef>,
    /// Asked first for every image. The viewer resolves repository-relative
    /// paths with it.
    pub image_resolver: Option<ImageResolver>,
    /// What to do with `https` images the resolver did not handle.
    pub remote_images: RemoteImages,
    /// Makes the text selectable with the given handle; see
    /// [`super::MarkdownSelection::container`].
    pub selection: Option<SelectionScope>,
}

#[derive(Debug, Clone, Copy)]
struct Metrics {
    body: Rems,
    code: Rems,
    /// h1 to h6.
    headings: [Rems; 6],
    line_height: f32,
    heading_line_height: f32,
    block_gap: Rems,
    /// Added above a heading, so a heading sits closer to what it introduces
    /// than to what came before.
    heading_space: Rems,
    item_gap: Rems,
    marker_gap: Rems,
    /// Longest comfortable line for prose, in a wide pane.
    measure: Option<Rems>,
}

impl MarkdownScale {
    fn metrics(self) -> Metrics {
        match self {
            // 13px body in a 430px panel: about 50 characters of monospace a
            // line, the low end of a comfortable measure.
            MarkdownScale::Compact => Metrics {
                body: rems(0.8125),
                code: rems(0.75),
                headings: [
                    rems(1.0625),
                    rems(0.9375),
                    rems(0.875),
                    rems(0.8125),
                    rems(0.8125),
                    rems(0.8125),
                ],
                line_height: 1.55,
                heading_line_height: 1.3,
                block_gap: rems(0.5),
                heading_space: rems(0.375),
                item_gap: rems(0.125),
                marker_gap: rems(0.375),
                measure: None,
            },
            MarkdownScale::Document => Metrics {
                body: rems(0.875),
                code: rems(0.8125),
                headings: [
                    rems(1.5),
                    rems(1.25),
                    rems(1.0625),
                    rems(0.9375),
                    rems(0.875),
                    rems(0.875),
                ],
                line_height: 1.6,
                heading_line_height: 1.25,
                block_gap: rems(0.75),
                heading_space: rems(0.75),
                item_gap: rems(0.25),
                marker_gap: rems(0.5),
                measure: Some(rems(48.)),
            },
        }
    }
}

/// The colours a body is drawn in, resolved once per render from the theme.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Palette {
    pub body: Hsla,
    pub heading: Hsla,
    pub muted: Hsla,
    pub link: Hsla,
    pub code_text: Hsla,
    /// Translucent, laid over whatever the body sits on.
    pub code_background: Hsla,
    pub code_block_background: Hsla,
    pub table_header_background: Hsla,
    pub border: Hsla,
    pub quote_bar: Hsla,
    pub selection: SelectionColors,
    pub alerts: AlertColors,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AlertColors {
    pub note: Hsla,
    pub tip: Hsla,
    pub important: Hsla,
    pub warning: Hsla,
    pub caution: Hsla,
}

impl AlertColors {
    fn get(&self, kind: QuoteKind) -> Hsla {
        match kind {
            QuoteKind::Note => self.note,
            QuoteKind::Tip => self.tip,
            QuoteKind::Important => self.important,
            QuoteKind::Warning => self.warning,
            QuoteKind::Caution => self.caution,
        }
    }
}

impl Palette {
    pub(crate) fn new(colors: &ThemeColors, status: &StatusColors, body: Option<Hsla>) -> Self {
        // Bodies sit on panels and on raised cards; a colour the theme picked
        // for short labels is nudged toward the text colour until it also
        // reads as running text on both.
        let grounds = [colors.panel_background, colors.elevated_surface_background];
        Self {
            body: body.unwrap_or(colors.text),
            heading: colors.text,
            muted: legible(
                colors.text_muted,
                colors.text,
                &grounds,
                MIN_SECONDARY_TEXT_CONTRAST,
            ),
            link: legible(colors.text_accent, colors.text, &grounds, MIN_TEXT_CONTRAST),
            code_text: colors.text,
            code_background: colors.text.opacity(0.08),
            code_block_background: colors.editor_background,
            table_header_background: colors.text.opacity(0.04),
            border: colors.border_variant,
            quote_bar: colors.border,
            selection: SelectionColors {
                focused: colors.text_accent.opacity(0.3),
                unfocused: colors.text_muted.opacity(0.2),
            },
            alerts: AlertColors {
                note: status.info,
                tip: status.success,
                important: colors.text_accent,
                warning: status.warning,
                caution: status.error,
            },
        }
    }
}

/// `color`, mixed toward `toward` in tenths until it reaches `floor` against
/// every ground — or `toward` itself, the theme's own text colour.
fn legible(color: Hsla, toward: Hsla, grounds: &[Hsla], floor: f32) -> Hsla {
    let reaches = |candidate: Hsla| {
        grounds
            .iter()
            .all(|ground| contrast_ratio(candidate, *ground) >= floor)
    };
    if reaches(color) {
        return color;
    }
    let (from, to) = (Rgba::from(color), Rgba::from(toward));
    (1..=10)
        .map(|step| {
            let t = step as f32 / 10.;
            Hsla::from(Rgba {
                r: from.r + (to.r - from.r) * t,
                g: from.g + (to.g - from.g) * t,
                b: from.b + (to.b - from.b) * t,
                a: from.a + (to.a - from.a) * t,
            })
        })
        .find(|candidate| reaches(*candidate))
        .unwrap_or(toward)
}

/// The styled runs of one piece of text: highlights covering every byte with
/// an explicit colour, the ranges set in the code font, and the links.
#[derive(Debug, Default)]
pub(crate) struct Runs {
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
    pub monospace: Vec<Range<usize>>,
    pub links: Vec<LinkSpan>,
}

/// Styles `inline` drawn in `base`, with `extra_links` (autolinks) on top of
/// the links written in the source.
pub(crate) fn runs(
    inline: &Inline,
    extra_links: &[LinkSpan],
    base: Hsla,
    palette: &Palette,
) -> Runs {
    let mut links: Vec<LinkSpan> = inline.links.iter().chain(extra_links).cloned().collect();
    links.sort_by_key(|link| link.range.start);

    // Split the spans wherever a link starts or ends, so each piece is either
    // wholly inside one link or outside all of them.
    let mut cuts: Vec<usize> = links
        .iter()
        .flat_map(|link| [link.range.start, link.range.end])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let mut out = Runs {
        links,
        ..Runs::default()
    };
    for span in &inline.spans {
        let mut start = span.range.start;
        let mut pieces = Vec::new();
        for &cut in cuts
            .iter()
            .filter(|&&cut| cut > span.range.start && cut < span.range.end)
        {
            pieces.push(start..cut);
            start = cut;
        }
        pieces.push(start..span.range.end);

        for piece in pieces {
            let in_link = span.style.link
                || out
                    .links
                    .iter()
                    .any(|link| link.range.start <= piece.start && piece.end <= link.range.end);
            let color = if in_link {
                palette.link
            } else if span.style.code {
                palette.code_text
            } else {
                base
            };
            let mut style = HighlightStyle {
                color: Some(color),
                ..HighlightStyle::default()
            };
            if span.style.strong {
                style.font_weight = Some(FontWeight::SEMIBOLD);
            }
            if span.style.emphasis {
                style.font_style = Some(FontStyle::Italic);
            }
            if span.style.strikethrough {
                style.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(color),
                });
            }
            if in_link {
                style.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(palette.link.opacity(0.5)),
                    wavy: false,
                });
            }
            if span.style.code {
                style.background_color = Some(palette.code_background);
                out.monospace.push(piece.clone());
            }
            out.highlights.push((piece, style));
        }
    }
    out
}

/// Highlights for a code block of `len` bytes: the grammar's colours where it
/// has them — each brought up to body-text contrast on the code ground, since
/// syntax themes draw comments dim — and the code colour everywhere else.
pub(crate) fn code_highlights(
    len: usize,
    syntax: &[(Range<usize>, HighlightStyle)],
    palette: &Palette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let plain = |range: Range<usize>| {
        (
            range,
            HighlightStyle {
                color: Some(palette.code_text),
                ..HighlightStyle::default()
            },
        )
    };
    let mut out = Vec::with_capacity(syntax.len() * 2 + 1);
    let mut cursor = 0;
    for (range, style) in syntax {
        let mut style = *style;
        let range = range.start.max(cursor)..range.end.min(len);
        if range.start >= range.end {
            continue;
        }
        if cursor < range.start {
            out.push(plain(cursor..range.start));
        }
        let color = style.color.unwrap_or(palette.code_text);
        style.color = Some(legible(
            color,
            palette.code_text,
            &[palette.code_block_background],
            MIN_TEXT_CONTRAST,
        ));
        cursor = range.end;
        out.push((range, style));
    }
    if cursor < len {
        out.push(plain(cursor..len));
    }
    out
}

/// Bare URLs, and — when the repository is known — `#123`, `owner/repo#123`
/// and commit SHAs, in the parts of `inline` that are neither code nor already
/// a link.
pub(crate) fn autolinks(inline: &Inline, github: Option<&GithubRepoRef>) -> Vec<LinkSpan> {
    let mut found = Vec::new();
    for span in &inline.spans {
        if span.style.code || span.style.link {
            continue;
        }
        let text = &inline.text[span.range.clone()];
        let mut offset = 0;
        for word in text.split_inclusive(|c: char| c.is_whitespace()) {
            let word_start = span.range.start + offset;
            offset += word.len();
            let trimmed = word.trim_end();
            let leading =
                trimmed.len() - trimmed.trim_start_matches(['(', '[', '"', '\'', '<']).len();
            let core = trimmed[leading..]
                .trim_end_matches([')', ']', '"', '\'', '>', '.', ',', ';', ':', '!', '?']);
            if core.is_empty() {
                continue;
            }
            let start = word_start + leading;
            let range = start..start + core.len();
            if let Some(url) = link_for_word(core, github) {
                found.push(LinkSpan { range, url });
            }
        }
    }
    found.retain(|candidate| {
        !inline.links.iter().any(|link| {
            link.range.start < candidate.range.end && candidate.range.start < link.range.end
        })
    });
    found
}

fn link_for_word(word: &str, github: Option<&GithubRepoRef>) -> Option<String> {
    if (word.starts_with("https://") || word.starts_with("http://")) && word.len() > 8 {
        return Some(word.to_string());
    }
    let github = github?;
    if let Some(number) = word.strip_prefix('#') {
        if is_issue_number(number) {
            return Some(format!(
                "https://github.com/{}/{}/issues/{number}",
                github.owner, github.repo
            ));
        }
        return None;
    }
    if let Some((repo, number)) = word.split_once('#') {
        let (owner, name) = repo.split_once('/')?;
        let valid = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if valid(owner) && valid(name) && is_issue_number(number) {
            return Some(format!("https://github.com/{owner}/{name}/issues/{number}"));
        }
        return None;
    }
    if is_commit_sha(word) {
        return Some(format!(
            "https://github.com/{}/{}/commit/{word}",
            github.owner, github.repo
        ));
    }
    None
}

fn is_issue_number(text: &str) -> bool {
    !text.is_empty() && text.len() <= 9 && text.chars().all(|c| c.is_ascii_digit())
}

/// Seven to forty lowercase hex digits with at least one digit and one
/// letter, which keeps ordinary words ("defaced", "1234567") out.
fn is_commit_sha(text: &str) -> bool {
    (7..=40).contains(&text.len())
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        && text.chars().any(|c| c.is_ascii_digit())
        && text.chars().any(|c| c.is_ascii_alphabetic())
}

pub(crate) struct Renderer<'a> {
    appearance: rgitui_theme::Appearance,
    options: &'a MarkdownOptions,
    palette: Palette,
    metrics: Metrics,
    /// The user's code font, for inline code and code blocks.
    code_font: gpui::Font,
    requested_images: Option<&'a RequestedImages>,
    next_text: u32,
}

impl<'a> Renderer<'a> {
    pub(crate) fn new(options: &'a MarkdownOptions, cx: &'a App) -> Self {
        Self {
            appearance: cx.theme().appearance,
            code_font: cx.typography().code_font().clone(),
            options,
            palette: Palette::new(cx.colors(), cx.status(), options.text_color),
            metrics: options.scale.metrics(),
            requested_images: cx.try_global::<RequestedImages>(),
            next_text: 0,
        }
    }

    pub(crate) fn render(mut self, document: &Document, id: ElementId) -> AnyElement {
        let metrics = self.metrics;
        let palette = self.palette;
        let body = palette.body;
        let blocks = self.blocks(&document.blocks, body, Separator::Block);
        let document_element = div()
            .id(id.clone())
            .v_flex()
            .w_full()
            .min_w_0()
            .gap(metrics.block_gap)
            .text_size(metrics.body)
            .line_height(relative(metrics.line_height))
            .text_color(body)
            .children(blocks);
        if self.options.remote_images == RemoteImages::Never {
            return document_element.into_any_element();
        }
        // Images fetched from the web are decoded into a cache of this
        // document's own, kept in its element state: when the document is no
        // longer drawn the cache is released, and with it the decoded pixels
        // and their textures. gpui's shared asset cache, which `img` uses
        // otherwise, keeps every image it has decoded until the app exits.
        image_cache(retain_all(id))
            .w_full()
            .min_w_0()
            .child(document_element)
            .into_any_element()
    }

    /// `text` as a single run, not interpreted as Markdown.
    pub(crate) fn plain(mut self, text: &str) -> AnyElement {
        let base = self.palette.body;
        self.text(&Inline::from_text(text), base, Separator::Block)
    }

    fn blocks(
        &mut self,
        blocks: &[Block],
        base: Hsla,
        first_separator: Separator,
    ) -> Vec<AnyElement> {
        blocks
            .iter()
            .enumerate()
            .map(|(ix, block)| {
                let separator = if ix == 0 {
                    first_separator
                } else {
                    Separator::Block
                };
                self.block(block, ix == 0, base, separator)
            })
            .collect()
    }

    fn prose(&self, element: gpui::Div) -> gpui::Div {
        match self.metrics.measure {
            Some(measure) => element.max_w(measure),
            None => element,
        }
    }

    fn block(
        &mut self,
        block: &Block,
        first: bool,
        base: Hsla,
        separator: Separator,
    ) -> AnyElement {
        let metrics = self.metrics;
        let palette = self.palette;
        match block {
            Block::Paragraph(inline) => {
                let text = self.text(inline, base, separator);
                self.prose(div().w_full().min_w_0())
                    .child(text)
                    .into_any_element()
            }
            Block::Heading { level, content } => {
                let level = (*level).clamp(1, 6);
                let color = if level == 6 {
                    palette.muted
                } else {
                    palette.heading
                };
                let text = self.text(content, color, separator);
                self.prose(div().w_full().min_w_0())
                    .when(!first, |el| el.mt(metrics.heading_space))
                    .text_size(metrics.headings[usize::from(level) - 1])
                    .line_height(relative(metrics.heading_line_height))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text)
                    .into_any_element()
            }
            Block::Code { code, language } => self.code_block(code, language.as_deref(), separator),
            Block::Quote { kind, blocks } => self.quote(*kind, blocks, base, separator),
            Block::List(list) => self.list(list, 0, base, separator),
            Block::Table(table) => self.table(table, separator),
            Block::Images(images) => self.images(images, separator),
            Block::Rule => div()
                .w_full()
                .h(px(1.))
                .bg(palette.border)
                .into_any_element(),
        }
    }

    /// One run of text: styled, its links clickable with the URL on hover,
    /// and selectable when the options carry a selection.
    fn text(&mut self, inline: &Inline, base: Hsla, separator: Separator) -> AnyElement {
        let extra = autolinks(inline, self.options.github.as_ref());
        let runs = runs(inline, &extra, base, &self.palette);
        self.text_element(SharedString::from(inline.text.clone()), runs, separator)
    }

    fn text_element(&mut self, text: SharedString, runs: Runs, separator: Separator) -> AnyElement {
        let index = self.next_text;
        self.next_text += 1;
        let Runs {
            highlights,
            monospace,
            links,
        } = runs;
        let mut styled = StyledText::new(text.clone()).with_highlights(highlights);
        if !monospace.is_empty() {
            let family = self.code_font.family.clone();
            styled = styled.with_font_family_overrides(
                monospace.into_iter().map(|range| (range, family.clone())),
            );
        }
        let layout = styled.layout().clone();

        let element = if links.is_empty() {
            styled.into_any_element()
        } else {
            let ranges: Vec<Range<usize>> = links.iter().map(|link| link.range.clone()).collect();
            let urls: Rc<Vec<LinkSpan>> = Rc::new(links);
            let open = urls.clone();
            InteractiveText::new(
                ElementId::NamedInteger("md-text".into(), u64::from(index)),
                styled,
            )
            .on_click(ranges, move |ix, _window, cx| {
                if let Some(link) = open.get(ix) {
                    open_link(&link.url, cx);
                }
            })
            .tooltip(move |offset, window, cx| {
                let link = urls.iter().find(|link| link.range.contains(&offset))?;
                Some(Tooltip::text(link_tooltip(&link.url))(window, cx))
            })
            .into_any_element()
        };

        match &self.options.selection {
            Some(scope) => SelectableText::new(
                TextKey {
                    scope: scope.scope,
                    index,
                },
                scope.selection.text_selection().clone(),
                text,
                separator,
                layout,
                element,
                self.palette.selection,
            )
            .into_any_element(),
            None => element,
        }
    }

    fn code_block(
        &mut self,
        code: &str,
        language: Option<&str>,
        separator: Separator,
    ) -> AnyElement {
        let metrics = self.metrics;
        let palette = self.palette;
        let index = self.next_text;
        let syntax = language
            .map(|language| rgitui_diff::highlight_code_block(code, language, self.appearance))
            .unwrap_or_default();
        let runs = Runs {
            highlights: code_highlights(code.len(), &syntax, &palette),
            ..Runs::default()
        };
        let text = self.text_element(SharedString::from(code.to_string()), runs, separator);
        let code_for_copy: SharedString = code.to_string().into();
        let group: SharedString = format!("md-code-{index}").into();
        div()
            .group(group.clone())
            .relative()
            .w_full()
            .rounded_medium()
            .border_1()
            .border_color(palette.border)
            .bg(palette.code_block_background)
            .child(
                div()
                    .id(ElementId::NamedInteger("md-code".into(), u64::from(index)))
                    .flex()
                    .flex_row()
                    .w_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(
                        div()
                            .flex_1()
                            .px_3()
                            .py_2()
                            .font(self.code_font.clone())
                            .text_size(metrics.code)
                            .line_height(relative(1.5))
                            .whitespace_nowrap()
                            .child(text),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top_1()
                    .right_1()
                    .opacity(0.)
                    .group_hover(group, |style| style.opacity(1.))
                    .child(
                        rgitui_ui::IconButton::new(
                            ElementId::NamedInteger("md-copy-code".into(), u64::from(index)),
                            IconName::Copy,
                        )
                        .size(rgitui_ui::ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("markdown.copy_code"))
                        .on_click(move |_, _window, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                code_for_copy.to_string(),
                            ));
                        }),
                    ),
            )
            .into_any_element()
    }

    fn quote(
        &mut self,
        kind: Option<QuoteKind>,
        blocks: &[Block],
        base: Hsla,
        separator: Separator,
    ) -> AnyElement {
        let metrics = self.metrics;
        let palette = self.palette;
        let (bar, text_color) = match kind {
            Some(kind) => (palette.alerts.get(kind), base),
            None => (palette.quote_bar, palette.muted),
        };
        let title = kind.map(|kind| {
            let (icon, label) = match kind {
                QuoteKind::Note => (IconName::Info, t!("markdown.alert.note")),
                QuoteKind::Tip => (IconName::CheckCircle, t!("markdown.alert.tip")),
                QuoteKind::Important => (IconName::Info, t!("markdown.alert.important")),
                QuoteKind::Warning => (IconName::AlertTriangle, t!("markdown.alert.warning")),
                QuoteKind::Caution => (IconName::AlertTriangle, t!("markdown.alert.caution")),
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .text_color(bar)
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    Icon::new(icon)
                        .size(IconSize::XSmall)
                        .color(Color::Custom(bar)),
                )
                .child(label)
        });
        let children = self.blocks(blocks, text_color, separator);
        self.prose(div().w_full().min_w_0())
            .v_flex()
            .gap(metrics.block_gap)
            .border_l_2()
            .border_color(bar)
            .pl_3()
            .text_color(text_color)
            .children(title)
            .children(children)
            .into_any_element()
    }

    fn list(&mut self, list: &List, depth: usize, base: Hsla, separator: Separator) -> AnyElement {
        let metrics = self.metrics;
        let palette = self.palette;
        let last_number = list.start + list.items.len().saturating_sub(1) as u64;
        // Wide enough for the longest number, so every item's text lines up.
        let marker_width = if list.ordered {
            let chars = last_number.to_string().len() + 1;
            rems(metrics.body.0 * 0.62 * chars as f32)
        } else {
            rems(metrics.body.0 * 0.8)
        };
        let line_box = rems(metrics.body.0 * metrics.line_height);
        let bullet = match depth {
            0 => "\u{2022}",
            1 => "\u{25e6}",
            _ => "\u{25aa}",
        };

        let mut items = Vec::with_capacity(list.items.len());
        for (ix, item) in list.items.iter().enumerate() {
            let item_separator = if ix == 0 { separator } else { Separator::Line };
            let marker = match item.task {
                Some(done) => self.task_box(done, line_box),
                None => {
                    let label: SharedString = if list.ordered {
                        format!("{}.", list.start + ix as u64).into()
                    } else {
                        bullet.into()
                    };
                    div()
                        .when(list.ordered, |el| el.text_right())
                        .when(!list.ordered, |el| el.text_center())
                        .text_color(palette.muted)
                        .child(label)
                        .into_any_element()
                }
            };
            let mut children = Vec::new();
            for (block_ix, block) in item.blocks.iter().enumerate() {
                let block_separator = if block_ix == 0 {
                    item_separator
                } else {
                    Separator::Block
                };
                children.push(match block {
                    Block::List(nested) => self.list(nested, depth + 1, base, block_separator),
                    block => self.block(block, block_ix == 0, base, block_separator),
                });
            }
            let marker_slot = match item.task {
                Some(_) => rems(metrics.body.0 * 1.1),
                None => marker_width,
            };
            items.push(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(metrics.marker_gap)
                    .child(div().flex_none().w(marker_slot).child(marker))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .v_flex()
                            .gap(if list.loose {
                                metrics.block_gap
                            } else {
                                metrics.item_gap
                            })
                            .children(children),
                    ),
            );
        }
        self.prose(div().w_full().min_w_0())
            .v_flex()
            .gap(if list.loose {
                metrics.block_gap
            } else {
                metrics.item_gap
            })
            .children(items)
            .into_any_element()
    }

    /// A read-only checkbox the height of one line of text.
    fn task_box(&self, done: bool, line_box: Rems) -> AnyElement {
        let palette = self.palette;
        let size = rems(self.metrics.body.0 * 0.85);
        div()
            .h(line_box)
            .flex()
            .items_center()
            .child(
                div()
                    .size(size)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_small()
                    .border_1()
                    .border_color(if done { palette.link } else { palette.muted })
                    .when(done, |el| el.bg(palette.link.opacity(0.15)))
                    .when(done, |el| {
                        el.child(
                            Icon::new(IconName::Check)
                                .size(IconSize::XSmall)
                                .color(Color::Custom(palette.link)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn table(&mut self, table: &super::parse::Table, separator: Separator) -> AnyElement {
        let palette = self.palette;
        let columns = table
            .header
            .len()
            .max(table.rows.iter().map(Vec::len).max().unwrap_or(0))
            .max(1);
        let index = self.next_text;
        let mut cells = Vec::new();
        let rows = std::iter::once(&table.header).chain(table.rows.iter());
        for (row_ix, row) in rows.enumerate() {
            for column in 0..columns {
                let cell_separator = match (row_ix, column) {
                    (0, 0) => separator,
                    (_, 0) => Separator::Line,
                    _ => Separator::Cell,
                };
                let content = row
                    .get(column)
                    .map(|cell| self.text(cell, palette.body, cell_separator));
                let align = table
                    .alignments
                    .get(column)
                    .copied()
                    .unwrap_or(ColumnAlign::Start);
                cells.push(
                    div()
                        .min_w_0()
                        .px_2()
                        .py_1()
                        .border_color(palette.border)
                        .when(row_ix > 0, |el| el.border_t_1())
                        .when(column > 0, |el| el.border_l_1())
                        .when(row_ix == 0, |el| {
                            el.bg(palette.table_header_background)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .map(|el| match align {
                            ColumnAlign::Start => el,
                            ColumnAlign::Center => el.text_center(),
                            ColumnAlign::End => el.text_right(),
                        })
                        .children(content),
                );
            }
        }
        // Columns never shrink below their longest word; a table wider than the
        // panel scrolls sideways instead of crushing its cells.
        div()
            .id(ElementId::NamedInteger("md-table".into(), u64::from(index)))
            .w_full()
            .flex()
            .flex_row()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(
                div()
                    .flex_1()
                    .grid()
                    .grid_cols_min_content(columns as u16)
                    .rounded_medium()
                    .border_1()
                    .border_color(palette.border)
                    .overflow_hidden()
                    .children(cells),
            )
            .into_any_element()
    }

    fn images(&mut self, images: &[ImageRef], separator: Separator) -> AnyElement {
        let palette = self.palette;
        let nothing_requested = HashSet::new();
        let requested = self
            .requested_images
            .map_or(&nothing_requested, |requested| &requested.0);
        let mut children = Vec::with_capacity(images.len());
        for (ix, image) in images.iter().enumerate() {
            let image_separator = if ix == 0 { separator } else { Separator::Line };
            let id = u64::from(self.next_text) * 64 + ix as u64;
            let resolved = self
                .options
                .image_resolver
                .as_ref()
                .and_then(|resolve| resolve(&image.url));
            let remote = match resolved {
                Some(_) => RemoteImage::Link,
                None => remote_image(&image.url, self.options.remote_images, requested),
            };
            let label: SharedString = if image.alt.trim().is_empty() {
                t!("markdown.image_untitled")
            } else {
                t!("markdown.image", alt = image.alt.as_str())
            };
            let source = match remote {
                RemoteImage::Load(url) => Some(ImageSource::from(SharedUri::from(url))),
                RemoteImage::Link => resolved,
                RemoteImage::Offer { url, host } => {
                    children.push(self.image_offer(id, label, url, host));
                    continue;
                }
            };
            match source {
                Some(source) => {
                    let loading_label = label.clone();
                    let failed_label = label.clone();
                    let muted = palette.muted;
                    let link = image.link.clone();
                    let tooltip: SharedString = match &link {
                        Some(link) => link_tooltip(link),
                        None => label,
                    };
                    children.push(
                        div()
                            .id(ElementId::NamedInteger("md-image".into(), id))
                            .max_w_full()
                            .tooltip(Tooltip::text(tooltip))
                            .when_some(link, |element, link| {
                                element
                                    .cursor_pointer()
                                    .on_click(move |_, _window, cx| open_link(&link, cx))
                            })
                            .child(
                                img(source)
                                    .max_w_full()
                                    .max_h(rems(28.))
                                    .object_fit(ObjectFit::ScaleDown)
                                    .rounded_small()
                                    .with_loading(move || {
                                        div()
                                            .text_color(muted)
                                            .child(loading_label.clone())
                                            .into_any_element()
                                    })
                                    .with_fallback(move || {
                                        div()
                                            .text_color(muted)
                                            .child(failed_label.clone())
                                            .into_any_element()
                                    }),
                            )
                            .into_any_element(),
                    );
                }
                None => {
                    let inline =
                        Inline::linked(&label, image.link.as_deref().unwrap_or(&image.url));
                    children.push(self.text(&inline, palette.body, image_separator));
                }
            }
        }
        div()
            .v_flex()
            .w_full()
            .gap(self.metrics.block_gap)
            .children(children)
            .into_any_element()
    }

    /// Stands in for an image on a site other than GitHub, and loads it when
    /// clicked.
    fn image_offer(&self, id: u64, label: SharedString, url: String, host: String) -> AnyElement {
        let palette = self.palette;
        div()
            .id(ElementId::NamedInteger("md-image-offer".into(), id))
            .v_flex()
            .max_w_full()
            .px(rems(0.75))
            .py(rems(0.5))
            .border_1()
            .border_color(palette.border)
            .rounded_medium()
            .cursor_pointer()
            .hover(|style| style.bg(palette.code_background))
            .tooltip(Tooltip::text(SharedString::from(url.clone())))
            .on_click(move |_, _window, cx| request_image(url.clone(), cx))
            .child(div().text_color(palette.body).child(label))
            .child(
                div()
                    .text_color(palette.link)
                    .child(t!("markdown.load_image", host = host)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown_view::parse::{parse, Block, Span};
    use rgitui_theme::builtin_themes;

    const EVERY_CONSTRUCT: &str = include_str!("fixture.md");

    #[test]
    fn only_web_and_mail_links_are_handed_to_the_system() {
        for url in [
            "https://example.com/x",
            "http://example.com",
            "HTTPS://EXAMPLE.COM",
            "mailto:ada@example.com",
        ] {
            assert!(openable(url).is_some(), "{url}");
        }
        // What was checked is what is opened.
        assert_eq!(
            openable("ht\ttps://example.com/a\nb").as_deref(),
            Some("https://example.com/ab")
        );
        for url in [
            "file:///Applications/Calculator.app",
            "smb://evil.test/share",
            "vscode://extension/install",
            "javascript:alert(1)",
            " file:///etc/passwd",
            "docs/README.md",
            "#section",
            "\\\\evil.test\\share\\x.exe",
            "calc.exe",
            "",
        ] {
            assert_eq!(openable(url), None, "{url}");
        }
    }

    /// One body from GitHub, drawn at the top left of a window.
    struct Body(&'static str);

    impl gpui::Render for Body {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let options = MarkdownOptions {
                flavor: MarkdownFlavor::Comment,
                remote_images: super::super::github_images(cx),
                ..MarkdownOptions::default()
            };
            div()
                .size_full()
                .child(super::super::render_markdown_with(self.0, &options, cx))
        }
    }

    fn click_on(body: &'static str) -> rgitui_test_support::ViewTest<Body> {
        let mut host = rgitui_test_support::ViewTest::open(|_, cx| {
            rgitui_settings::init_test(cx);
            Body(body)
        });
        host.draw();
        host.simulate_click(gpui::point(px(16.), px(10.)), gpui::MouseButton::Left);
        host
    }

    #[test]
    fn clicking_a_link_opens_web_addresses_only() {
        let mut host = click_on("[a link to click](https://example.com/x)");
        assert_eq!(
            host.app().opened_url().as_deref(),
            Some("https://example.com/x")
        );
        for body in [
            "[a link to click](file:///etc/passwd)",
            "[a link to click](vscode://extension/install)",
        ] {
            assert_eq!(click_on(body).app().opened_url(), None, "{body}");
        }
    }

    #[test]
    fn an_image_from_another_site_loads_once_clicked() {
        let mut host = click_on("![shot](https://evil.test/a.png)");
        assert_eq!(host.app().opened_url(), None);
        host.read(|_, cx| {
            let requested = &cx.global::<RequestedImages>().0;
            assert_eq!(
                remote_image(
                    "https://evil.test/a.png",
                    super::super::github_images(cx),
                    requested
                ),
                RemoteImage::Load("https://evil.test/a.png".into())
            );
            assert!(!requested.contains("https://evil.test/b.png"));
        });
    }

    #[test]
    fn only_images_github_serves_load_by_themselves() {
        let none = HashSet::new();
        for url in [
            "https://github.com/user-attachments/assets/d4c0313e",
            "https://github.com/o/r/assets/123/abc",
            "https://github.com/o/r/raw/main/shot.png",
            "https://github.com/o/r/actions/workflows/ci.yml/badge.svg",
            "https://raw.githubusercontent.com/o/r/main/shot.png",
            "https://camo.githubusercontent.com/abc/def",
            "https://private-user-images.githubusercontent.com/1/2.png",
        ] {
            assert_eq!(
                remote_image(url, RemoteImages::GithubOnly, &none),
                RemoteImage::Load(url.into())
            );
            assert_eq!(
                remote_image(url, RemoteImages::Never, &none),
                RemoteImage::Link
            );
        }
        for (url, host) in [
            ("https://evil.test/pixel.png", "evil.test"),
            (
                "https://githubusercontent.com.evil.test/a",
                "githubusercontent.com.evil.test",
            ),
            (
                "https://evilgithubusercontent.com/a",
                "evilgithubusercontent.com",
            ),
            (
                "https://github.com@evil.test/user-attachments/assets/a",
                "evil.test",
            ),
            (
                "https://github.com:8443/user-attachments/assets/a",
                "github.com",
            ),
            (
                "https://github.com/login?return_to=https://evil.test",
                "github.com",
            ),
            ("https://img.shields.io/badge/a-b-c", "img.shields.io"),
        ] {
            assert_eq!(
                remote_image(url, RemoteImages::GithubOnly, &none),
                RemoteImage::Offer {
                    url: url.into(),
                    host: host.into()
                }
            );
            assert_eq!(
                remote_image(url, RemoteImages::Anywhere, &none),
                RemoteImage::Load(url.into())
            );
            let asked = HashSet::from([url.to_string()]);
            assert_eq!(
                remote_image(url, RemoteImages::GithubOnly, &asked),
                RemoteImage::Load(url.into())
            );
        }
        for url in ["http://evil.test/a.png", "file:///etc/a.png", "docs/a.png"] {
            assert_eq!(
                remote_image(url, RemoteImages::Anywhere, &none),
                RemoteImage::Link
            );
        }
    }

    fn repo() -> GithubRepoRef {
        GithubRepoRef {
            owner: "noahbclarkson".into(),
            repo: "rgitui".into(),
        }
    }

    #[test]
    fn every_byte_gets_an_explicit_colour() {
        let inline = Inline::plain("plain text with nothing special");
        let palette = Palette::new(
            &rgitui_theme::catppuccin_mocha_colors(),
            &rgitui_theme::catppuccin_mocha_status(),
            None,
        );
        let runs = runs(&inline, &[], palette.body, &palette);
        assert_eq!(runs.highlights.len(), 1);
        assert_eq!(runs.highlights[0].0, 0..inline.text.len());
        assert_eq!(runs.highlights[0].1.color, Some(palette.body));
    }

    #[test]
    fn links_split_spans_and_take_the_link_colour() {
        let doc = parse("see https://example.com/x now `code`");
        let Block::Paragraph(inline) = &doc.blocks[0] else {
            panic!()
        };
        let extra = autolinks(inline, None);
        assert_eq!(extra.len(), 1);
        assert_eq!(
            &inline.text[extra[0].range.clone()],
            "https://example.com/x"
        );
        let palette = Palette::new(
            &rgitui_theme::catppuccin_mocha_colors(),
            &rgitui_theme::catppuccin_mocha_status(),
            None,
        );
        let runs = runs(inline, &extra, palette.body, &palette);
        let link_run = runs
            .highlights
            .iter()
            .find(|(range, _)| &inline.text[range.clone()] == "https://example.com/x")
            .expect("the URL is its own run");
        assert_eq!(link_run.1.color, Some(palette.link));
        assert!(link_run.1.underline.is_some());
        let code_run = runs
            .highlights
            .iter()
            .find(|(range, _)| &inline.text[range.clone()] == "code")
            .expect("the code is its own run");
        assert_eq!(code_run.1.background_color, Some(palette.code_background));
        assert_eq!(runs.monospace.len(), 1);
    }

    #[test]
    fn issue_numbers_and_shas_link_only_with_a_repository() {
        let doc = parse("Closes #92, see 17c9e9a and noahbclarkson/rgitui#91 but not `#93` or 1234567 or defaced.");
        let Block::Paragraph(inline) = &doc.blocks[0] else {
            panic!()
        };
        assert!(autolinks(inline, None).is_empty());
        let links = autolinks(inline, Some(&repo()));
        let linked: Vec<(&str, &str)> = links
            .iter()
            .map(|link| (&inline.text[link.range.clone()], link.url.as_str()))
            .collect();
        assert_eq!(
            linked,
            vec![
                ("#92", "https://github.com/noahbclarkson/rgitui/issues/92"),
                (
                    "17c9e9a",
                    "https://github.com/noahbclarkson/rgitui/commit/17c9e9a"
                ),
                (
                    "noahbclarkson/rgitui#91",
                    "https://github.com/noahbclarkson/rgitui/issues/91"
                ),
            ]
        );
    }

    /// Every piece of text a body can contain, in every theme, sits at a
    /// contrast the theme tests hold labels to — on each surface a body is
    /// shown on. This is the test that would have caught the black paragraphs:
    /// a run without its own colour fails it outright.
    #[test]
    fn every_run_is_legible_in_every_theme() {
        let document = parse(EVERY_CONSTRUCT);
        for theme in builtin_themes() {
            let colors = &theme.colors;
            let palette = Palette::new(colors, &theme.status, None);
            let grounds = [
                ("panel", colors.panel_background),
                ("elevated", colors.elevated_surface_background),
            ];
            for (ground_name, ground) in grounds {
                for_each_text(
                    &document,
                    &palette,
                    &mut |inline, base, floor, on_code_block| {
                        let ground = if on_code_block {
                            ground.blend(palette.code_block_background)
                        } else {
                            ground
                        };
                        let runs = runs(inline, &autolinks(inline, Some(&repo())), base, &palette);
                        let mut covered = 0;
                        for (range, style) in &runs.highlights {
                            assert_eq!(range.start, covered, "gap in runs for {:?}", inline.text);
                            covered = range.end;
                            let color = style.color.unwrap_or_else(|| {
                                panic!(
                                    "{}: {:?} has no colour of its own",
                                    theme.name,
                                    &inline.text[range.clone()]
                                )
                            });
                            let behind = match style.background_color {
                                Some(background) => ground.blend(background),
                                None => ground,
                            };
                            let ratio = contrast_ratio(color, behind);
                            assert!(
                                ratio >= floor,
                                "{} on {ground_name}: {:?} is {ratio:.2}:1, below {floor}",
                                theme.name,
                                &inline.text[range.clone()]
                            );
                        }
                        assert_eq!(covered, inline.text.len());
                    },
                );
            }
        }
    }

    /// Calls `f` with every run of text in `document`, the colour it is drawn
    /// in, the contrast it must reach, and whether it sits on a code block.
    fn for_each_text(
        document: &Document,
        palette: &Palette,
        f: &mut dyn FnMut(&Inline, Hsla, f32, bool),
    ) {
        fn walk(
            blocks: &[Block],
            base: Hsla,
            floor: f32,
            palette: &Palette,
            f: &mut dyn FnMut(&Inline, Hsla, f32, bool),
        ) {
            for block in blocks {
                match block {
                    Block::Paragraph(inline) => f(inline, base, floor, false),
                    Block::Heading { level, content } => {
                        if *level == 6 {
                            f(content, palette.muted, MIN_SECONDARY_TEXT_CONTRAST, false)
                        } else {
                            f(content, palette.heading, MIN_TEXT_CONTRAST, false)
                        }
                    }
                    Block::Code { code, .. } => f(
                        &Inline::from_text(code),
                        palette.code_text,
                        MIN_TEXT_CONTRAST,
                        true,
                    ),
                    Block::Quote { kind, blocks } => match kind {
                        Some(_) => walk(blocks, base, floor, palette, f),
                        None => walk(
                            blocks,
                            palette.muted,
                            MIN_SECONDARY_TEXT_CONTRAST,
                            palette,
                            f,
                        ),
                    },
                    Block::List(list) => {
                        for item in &list.items {
                            walk(&item.blocks, base, floor, palette, f);
                        }
                    }
                    Block::Table(table) => {
                        for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                            f(cell, palette.body, MIN_TEXT_CONTRAST, false);
                        }
                    }
                    Block::Images(images) => {
                        for image in images {
                            f(
                                &Inline::linked(&image.alt, &image.url),
                                palette.body,
                                MIN_TEXT_CONTRAST,
                                false,
                            );
                        }
                    }
                    Block::Rule => {}
                }
            }
        }
        walk(
            &document.blocks,
            palette.body,
            MIN_TEXT_CONTRAST,
            palette,
            f,
        );
    }

    #[test]
    fn code_blocks_are_highlighted_and_every_byte_coloured_in_every_theme() {
        rgitui_diff::load_syntax_assets();
        let code = "// say hi
fn main() { println!(\"hi\"); }";
        for theme in builtin_themes() {
            let palette = Palette::new(&theme.colors, &theme.status, None);
            let syntax = rgitui_diff::highlight_code_block(code, "rust", theme.appearance);
            assert!(!syntax.is_empty(), "rust is a known language");
            let highlights = code_highlights(code.len(), &syntax, &palette);
            let mut cursor = 0;
            for (range, style) in &highlights {
                assert_eq!(range.start, cursor);
                cursor = range.end;
                let color = style.color.expect("explicit colour");
                let ratio = contrast_ratio(color, palette.code_block_background);
                assert!(
                    ratio >= MIN_TEXT_CONTRAST,
                    "{}: {:?} at {ratio:.2}:1",
                    theme.name,
                    &code[range.clone()]
                );
            }
            assert_eq!(cursor, code.len());
        }
        let palette = Palette::new(
            &rgitui_theme::catppuccin_mocha_colors(),
            &rgitui_theme::catppuccin_mocha_status(),
            None,
        );
        assert_eq!(code_highlights(4, &[], &palette).len(), 1);
    }

    #[test]
    fn a_colour_that_falls_short_is_moved_toward_the_text_colour() {
        let ground = rgitui_theme::rgba_u8_to_hsla(0xff, 0xff, 0xff, 0xff);
        let pale = rgitui_theme::rgba_u8_to_hsla(0x99, 0xaa, 0xff, 0xff);
        let text = rgitui_theme::rgba_u8_to_hsla(0x10, 0x10, 0x10, 0xff);
        assert!(contrast_ratio(pale, ground) < MIN_TEXT_CONTRAST);
        let fixed = legible(pale, text, &[ground], MIN_TEXT_CONTRAST);
        assert!(contrast_ratio(fixed, ground) >= MIN_TEXT_CONTRAST);
        assert_ne!(fixed, text, "only as far as needed");
        assert_eq!(legible(text, pale, &[ground], MIN_TEXT_CONTRAST), text);
    }

    #[test]
    fn the_fixture_exercises_every_construct() {
        let document = parse(EVERY_CONSTRUCT);
        let mut seen = std::collections::HashSet::new();
        fn walk(blocks: &[Block], seen: &mut std::collections::HashSet<&'static str>) {
            for block in blocks {
                let name = match block {
                    Block::Heading { .. } => "heading",
                    Block::Paragraph(inline) => {
                        for Span { style, .. } in &inline.spans {
                            if style.code {
                                seen.insert("inline code");
                            }
                            if style.link {
                                seen.insert("link");
                            }
                        }
                        "paragraph"
                    }
                    Block::Code { .. } => "code block",
                    Block::Quote { kind: Some(_), .. } => "alert",
                    Block::Quote { blocks, .. } => {
                        walk(blocks, seen);
                        "quote"
                    }
                    Block::List(list) => {
                        for item in &list.items {
                            if item.task.is_some() {
                                seen.insert("task");
                            }
                            walk(&item.blocks, seen);
                        }
                        "list"
                    }
                    Block::Table(_) => "table",
                    Block::Images(_) => "images",
                    Block::Rule => "rule",
                };
                seen.insert(name);
            }
        }
        walk(&document.blocks, &mut seen);
        for construct in [
            "heading",
            "paragraph",
            "inline code",
            "link",
            "code block",
            "alert",
            "quote",
            "list",
            "task",
            "table",
            "images",
            "rule",
        ] {
            assert!(seen.contains(construct), "the fixture has no {construct}");
        }
    }
}
