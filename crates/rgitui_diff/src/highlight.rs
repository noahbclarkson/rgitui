//! Syntax colours for text read in order — a whole file, a fenced code block.
//!
//! The diff highlights each of its lines alone, because they come from two
//! versions of a file interleaved. Anything that is one document is parsed
//! here instead, with the parser's state carried from line to line, so a block
//! comment or a multi-line string is coloured to its end.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock};

use gpui::{App, HighlightStyle, Hsla, Rgba};
use rgitui_theme::{Appearance, SyntaxColors};
use syntect::highlighting::{
    Color as SyntectColor, FontStyle as SyntectFontStyle, HighlightIterator, HighlightState,
    Highlighter, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};
use two_face::theme::{EmbeddedLazyThemeSet, EmbeddedThemeName};

use crate::{DiffViewer, SyntaxLineHighlighter, SYNTAX_ASSETS};

/// The bundled syntax themes, each parsed the first time it is asked for.
static THEMES: LazyLock<EmbeddedLazyThemeSet> = LazyLock::new(two_face::theme::extra);

/// The colours code is drawn in now, for code drawn outside a diff viewer:
/// the code blocks of rendered Markdown.
static ACTIVE_STYLE: RwLock<Option<Arc<SyntaxStyle>>> = RwLock::new(None);

/// Bundled themes that colour by terminal palette index rather than by
/// colour, which nothing here can draw.
const TERMINAL_THEMES: [EmbeddedThemeName; 3] = [
    EmbeddedThemeName::Ansi,
    EmbeddedThemeName::Base16,
    EmbeddedThemeName::Base16_256,
];

/// The names of the bundled syntax themes a reader can choose instead of the
/// colours derived from the UI theme, as the `syntax_theme` setting stores
/// them.
pub fn syntax_theme_names() -> Vec<&'static str> {
    EmbeddedLazyThemeSet::theme_names()
        .iter()
        .filter(|name| !TERMINAL_THEMES.contains(name))
        .map(|name| name.as_name())
        .collect()
}

/// The bundled theme stored as `name`, if there is one a reader can choose.
fn bundled_theme(name: &str) -> Option<EmbeddedThemeName> {
    EmbeddedLazyThemeSet::theme_names()
        .iter()
        .copied()
        .filter(|theme| !TERMINAL_THEMES.contains(theme))
        .find(|theme| theme.as_name() == name)
}

/// Where a [`SyntaxStyle`]'s colours come from.
#[derive(Debug, Clone, PartialEq)]
enum StyleSource {
    Derived(Box<SyntaxColors>),
    Bundled(EmbeddedThemeName),
}

/// The colours code is drawn in, as the syntax highlighter takes them. The
/// theme is built the first time it is used, which is on a background thread.
#[derive(Debug)]
pub(crate) struct SyntaxStyle {
    key: u64,
    source: StyleSource,
    theme: OnceLock<Theme>,
}

impl SyntaxStyle {
    /// The style the `syntax_theme` setting asks for under the UI theme
    /// `theme`: a bundled theme by name, or else colours derived from the UI
    /// theme.
    pub fn for_setting(setting: &str, theme: &rgitui_theme::Theme) -> Self {
        match bundled_theme(setting) {
            Some(name) => Self::bundled(name),
            None => Self::derived(SyntaxColors::for_theme(theme)),
        }
    }

    fn derived(colors: SyntaxColors) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        "derived".hash(&mut hasher);
        for (name, color, _) in colors.tokens() {
            name.hash(&mut hasher);
            [color.h, color.s, color.l, color.a]
                .map(f32::to_bits)
                .hash(&mut hasher);
        }
        Self {
            key: hasher.finish(),
            source: StyleSource::Derived(Box::new(colors)),
            theme: OnceLock::new(),
        }
    }

    fn bundled(name: EmbeddedThemeName) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        "bundled".hash(&mut hasher);
        name.as_name().hash(&mut hasher);
        Self {
            key: hasher.finish(),
            source: StyleSource::Bundled(name),
            theme: OnceLock::new(),
        }
    }

    /// The style code blocks fall back on before any diff viewer has said
    /// which colours the interface uses.
    fn fallback(appearance: Appearance) -> Arc<Self> {
        static DARK: LazyLock<Arc<SyntaxStyle>> =
            LazyLock::new(|| Arc::new(SyntaxStyle::bundled(EmbeddedThemeName::Base16OceanDark)));
        static LIGHT: LazyLock<Arc<SyntaxStyle>> =
            LazyLock::new(|| Arc::new(SyntaxStyle::bundled(EmbeddedThemeName::Base16OceanLight)));
        match appearance {
            Appearance::Dark => Arc::clone(&DARK),
            Appearance::Light => Arc::clone(&LIGHT),
        }
    }

    /// Identifies the colours: two styles with the same key colour code the
    /// same.
    pub fn key(&self) -> u64 {
        self.key
    }

    /// The syntect theme, built or parsed on first use. Not for the UI thread
    /// the first time: a bundled theme is decompressed and parsed.
    pub fn theme(&self) -> &Theme {
        self.theme.get_or_init(|| match &self.source {
            StyleSource::Derived(colors) => derived_theme(colors),
            StyleSource::Bundled(name) => THEMES.get(*name).clone(),
        })
    }

    /// A highlighter for this style. Building one walks and sorts the
    /// theme's selectors, so it is made once per file or batch of lines, not
    /// per line.
    pub fn highlighter(&self) -> Highlighter<'_> {
        Highlighter::new(self.theme())
    }
}

/// Make `style` the one code outside a diff viewer is drawn in.
pub(crate) fn set_active_style(style: Arc<SyntaxStyle>) {
    let mut active = ACTIVE_STYLE.write().unwrap_or_else(PoisonError::into_inner);
    if active
        .as_ref()
        .is_none_or(|current| current.key != style.key)
    {
        *active = Some(style);
    }
}

/// A syntect colour for `color`, opaque.
fn syntect_color(color: Hsla) -> SyntectColor {
    let rgba = Rgba::from(color);
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    SyntectColor {
        r: channel(rgba.r),
        g: channel(rgba.g),
        b: channel(rgba.b),
        a: 255,
    }
}

/// A syntect theme that colours each kind of token as `colors` says, by the
/// scope names the bundled grammars give them.
fn derived_theme(colors: &SyntaxColors) -> Theme {
    let rules: [(&str, Hsla, SyntectFontStyle); 14] = [
        (
            "comment, punctuation.definition.comment",
            colors.comment,
            SyntectFontStyle::ITALIC,
        ),
        (
            "keyword, storage.type, storage.modifier, keyword.control",
            colors.keyword,
            SyntectFontStyle::empty(),
        ),
        (
            "keyword.operator, punctuation.separator.key-value",
            colors.operator,
            SyntectFontStyle::empty(),
        ),
        ("punctuation", colors.punctuation, SyntectFontStyle::empty()),
        (
            "string, punctuation.definition.string, markup.inserted",
            colors.string,
            SyntectFontStyle::empty(),
        ),
        (
            "constant.character.escape, string.regexp",
            colors.escape,
            SyntectFontStyle::empty(),
        ),
        ("constant.numeric", colors.number, SyntectFontStyle::empty()),
        (
            "constant.language, constant.other, support.constant, variable.other.constant",
            colors.constant,
            SyntectFontStyle::empty(),
        ),
        (
            "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, \
             entity.name.trait, entity.name.namespace, support.type, support.class, \
             storage.type.primitive",
            colors.type_name,
            SyntectFontStyle::empty(),
        ),
        (
            "entity.name.function, support.function, variable.function, markup.heading",
            colors.function,
            SyntectFontStyle::empty(),
        ),
        (
            "entity.name.tag, markup.deleted",
            colors.tag,
            SyntectFontStyle::empty(),
        ),
        (
            "entity.other.attribute-name, meta.attribute, meta.annotation, \
             punctuation.definition.annotation",
            colors.attribute,
            SyntectFontStyle::empty(),
        ),
        ("invalid", colors.invalid, SyntectFontStyle::empty()),
        ("markup.bold", colors.text, SyntectFontStyle::BOLD),
    ];
    let scopes = rules
        .into_iter()
        .filter_map(|(selectors, color, font_style)| {
            Some(ThemeItem {
                scope: ScopeSelectors::from_str(selectors).ok()?,
                style: StyleModifier {
                    foreground: Some(syntect_color(color)),
                    background: None,
                    font_style: (!font_style.is_empty()).then_some(font_style),
                },
            })
        })
        .collect();
    Theme {
        name: Some("rgitui".into()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(syntect_color(colors.text)),
            ..ThemeSettings::default()
        },
        scopes,
    }
}

/// One line's colours, as byte ranges into it.
pub type LineHighlights = Box<[(Range<usize>, HighlightStyle)]>;

/// The colours code is drawn in now, to colour a whole file in with
/// [`Self::highlight_lines`] on a background thread.
#[derive(Debug, Clone)]
pub struct CodeColors(Arc<SyntaxStyle>);

impl PartialEq for CodeColors {
    fn eq(&self, other: &Self) -> bool {
        self.0.key == other.0.key
    }
}

impl CodeColors {
    pub fn active(appearance: Appearance) -> Self {
        Self(active_style(appearance))
    }

    /// The colours of `lines`, the lines of the file at `path` in order, each
    /// without its line ending. Empty when there is no grammar for the file or
    /// it is too large to colour. For a background thread.
    pub fn highlight_lines<'a>(
        &self,
        lines: impl Iterator<Item = &'a str> + Clone,
        path: &str,
    ) -> Vec<LineHighlights> {
        if lines.clone().map(str::len).sum::<usize>() > crate::file_view::MAX_HIGHLIGHT_BYTES {
            return Vec::new();
        }
        let highlighter = self.0.highlighter();
        let Some(mut document) = DocumentHighlighter::for_path(path, &highlighter) else {
            return Vec::new();
        };
        lines
            .map(|line| {
                if line.len() > crate::styled::MAX_LINE_BYTES {
                    document.skip_line(&highlighter);
                    LineHighlights::default()
                } else {
                    document.line(line, &highlighter).into()
                }
            })
            .collect()
    }
}

fn active_style(appearance: Appearance) -> Arc<SyntaxStyle> {
    ACTIVE_STYLE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| SyntaxStyle::fallback(appearance))
}

/// The most source [`highlight_code_block`] will colour. Past it the cost has
/// no bound but the block's length, and the caller draws on the UI thread.
const MAX_CODE_BLOCK_BYTES: usize = 64 * 1024;

/// How many coloured blocks are kept. Rendered Markdown asks for every block
/// it draws again on each frame, and a long conversation is drawn whole, so
/// the cache has to hold all of one view's blocks or it misses on every one.
const BLOCK_CACHE_CAPACITY: usize = 256;

/// The most source the kept blocks may add up to; their colours are of the
/// same order.
const BLOCK_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// A block's colours, as byte ranges into its source. Shared, so handing
/// them out on every frame copies nothing.
pub type BlockHighlights = Arc<[(Range<usize>, HighlightStyle)]>;

/// One block's colours, with everything they were worked out from.
struct CachedBlock {
    code: Box<str>,
    token: Box<str>,
    /// The [`SyntaxStyle::key`] of the colours.
    style: u64,
    highlights: BlockHighlights,
    /// When the block was last asked for, on the cache's own clock.
    last_used: u64,
}

/// Coloured blocks by the hash of what they were worked out from. A hit is
/// a lookup and a reference count; only a miss scans for the entry to evict.
#[derive(Default)]
struct BlockCache {
    blocks: HashMap<u64, CachedBlock>,
    clock: u64,
    source_bytes: usize,
}

static BLOCK_CACHE: LazyLock<Mutex<BlockCache>> = LazyLock::new(Mutex::default);

/// Set once a background load of the syntax assets has been started.
static PRELOAD_STARTED: AtomicBool = AtomicBool::new(false);

/// Load the bundled grammars and themes, blocking until they are loaded. For
/// a background thread: the first load takes tens of milliseconds.
pub fn load_syntax_assets() {
    DiffViewer::syntax_assets();
    // Parsing the themes code blocks fall back on here keeps that off the
    // first frame that colours one.
    for appearance in [Appearance::Dark, Appearance::Light] {
        SyntaxStyle::fallback(appearance).theme();
    }
}

/// Start loading the syntax assets on a background thread, once, and redraw
/// every window when they are ready, so code blocks drawn plain until then
/// pick up their colours.
pub(crate) fn preload_syntax_assets(cx: &mut App) {
    if SYNTAX_ASSETS.get().is_some() || PRELOAD_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        cx.background_executor()
            .spawn(async { load_syntax_assets() })
            .await;
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// A highlighter that remembers where the previous line left the parser.
///
/// It is handed the [`Highlighter`] with each line rather than keeping one,
/// so it can be kept across the background steps that colour a long file
/// while the highlighter is built once per step.
pub(crate) struct DocumentHighlighter {
    syntax_set: &'static SyntaxSet,
    parse_state: ParseState,
    highlight_state: HighlightState,
    /// The line with its newline put back, reused between lines.
    buffer: String,
}

impl DocumentHighlighter {
    /// A highlighter for the grammar of the file at `path`, or `None` when
    /// there is no grammar for it.
    pub fn for_path(path: &str, highlighter: &Highlighter) -> Option<Self> {
        match DiffViewer::syntax_line_highlighter(path, highlighter) {
            SyntaxLineHighlighter::Syntect {
                syntax_set, syntax, ..
            } => Some(Self::new(syntax_set, syntax, highlighter)),
            SyntaxLineHighlighter::Plain => None,
        }
    }

    fn new(
        syntax_set: &'static SyntaxSet,
        syntax: &'static SyntaxReference,
        highlighter: &Highlighter,
    ) -> Self {
        Self {
            syntax_set,
            parse_state: ParseState::new(syntax),
            highlight_state: HighlightState::new(highlighter, ScopeStack::new()),
            buffer: String::new(),
        }
    }

    /// The colours of the next line, as byte ranges into `line`, which is
    /// given without its line terminator. `highlighter` is of the style the
    /// document was started with.
    pub fn line(
        &mut self,
        line: &str,
        highlighter: &Highlighter,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        // The bundled grammars expect each line to end in its newline.
        self.buffer.clear();
        self.buffer.push_str(line);
        self.buffer.push('\n');
        let Ok(operations) = self.parse_state.parse_line(&self.buffer, self.syntax_set) else {
            return Vec::new();
        };
        let mut highlights = Vec::new();
        let mut cursor = 0usize;
        for (style, segment) in HighlightIterator::new(
            &mut self.highlight_state,
            &operations,
            &self.buffer,
            highlighter,
        ) {
            // Clipped to the line: a span may reach into the newline, and gpui
            // rejects a run that runs past its text.
            let start = cursor.min(line.len());
            let end = (cursor + segment.len()).min(line.len());
            if start < end {
                highlights.push((start..end, DiffViewer::syntect_style_to_highlight(style)));
            }
            cursor += segment.len();
        }
        highlights
    }

    /// Step past a line without colouring it, for one too long to parse.
    pub fn skip_line(&mut self, highlighter: &Highlighter) {
        // Feeding an empty line keeps the state moving without the cost.
        let _ = self.line("", highlighter);
    }
}

/// Syntax colours for a block of source, as byte ranges into `code`.
///
/// `language` is what a fenced code block names after its opening fence —
/// `rust`, `ts`, `json`, `sh` — matched against the grammars the diff uses
/// and, failing that, treated as a file extension. An unknown language, an
/// empty one, or a block over 64 KiB comes back with no colours: the text is
/// still the caller's to draw.
///
/// The colours are the ones the diff draws code in; `appearance` picks the
/// bundled theme used before a diff viewer has said what those are.
///
/// The last few blocks are remembered, so a view that draws the same block on
/// every frame parses it once.
///
/// Until the syntax assets have loaded — off the UI thread, started when the
/// first diff viewer is made — blocks come back plain; the windows are
/// redrawn when the load finishes, and asked again then.
pub fn highlight_code_block(code: &str, language: &str, appearance: Appearance) -> BlockHighlights {
    highlight_block_in(code, language, &active_style(appearance))
}

/// [`highlight_code_block`] in the colours of `style`.
fn highlight_block_in(code: &str, language: &str, style: &SyntaxStyle) -> BlockHighlights {
    let token = language
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | ':'))
        .next()
        .unwrap_or_default();
    if token.is_empty() || code.len() > MAX_CODE_BLOCK_BYTES || SYNTAX_ASSETS.get().is_none() {
        return BlockHighlights::default();
    }

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut hasher);
    token.hash(&mut hasher);
    style.key().hash(&mut hasher);
    let hash = hasher.finish();
    let is_this_block = |block: &CachedBlock| {
        block.style == style.key() && &*block.token == token && &*block.code == code
    };
    {
        let mut cache = BLOCK_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.clock += 1;
        let now = cache.clock;
        if let Some(block) = cache
            .blocks
            .get_mut(&hash)
            .filter(|block| is_this_block(block))
        {
            block.last_used = now;
            return Arc::clone(&block.highlights);
        }
    }

    let highlights: BlockHighlights = parse_code_block(code, token, style).into();
    let mut cache = BLOCK_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.insert(
        hash,
        CachedBlock {
            code: code.into(),
            token: token.into(),
            style: style.key(),
            highlights: Arc::clone(&highlights),
            last_used: 0,
        },
    );
    highlights
}

impl BlockCache {
    /// Keep `block` under `hash`, making room by dropping the blocks used
    /// longest ago. A different block under the same hash is replaced.
    fn insert(&mut self, hash: u64, mut block: CachedBlock) {
        self.clock += 1;
        block.last_used = self.clock;
        if let Some(replaced) = self.blocks.remove(&hash) {
            self.source_bytes -= replaced.code.len();
        }
        while !self.blocks.is_empty()
            && (self.blocks.len() >= BLOCK_CACHE_CAPACITY
                || self.source_bytes + block.code.len() > BLOCK_CACHE_BYTES)
        {
            let Some(oldest) = self
                .blocks
                .iter()
                .min_by_key(|(_, block)| block.last_used)
                .map(|(hash, _)| *hash)
            else {
                break;
            };
            if let Some(evicted) = self.blocks.remove(&oldest) {
                self.source_bytes -= evicted.code.len();
            }
        }
        self.source_bytes += block.code.len();
        self.blocks.insert(hash, block);
    }
}

fn parse_code_block(
    code: &str,
    token: &str,
    style: &SyntaxStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let assets = DiffViewer::syntax_assets();
    let Some(syntax) = assets
        .syntax_set
        .find_syntax_by_token(token)
        .or_else(|| DiffViewer::syntax_for_path(&format!("block.{token}")))
    else {
        return Vec::new();
    };
    let highlighter = style.highlighter();
    let mut document = DocumentHighlighter::new(&assets.syntax_set, syntax, &highlighter);
    let mut highlights = Vec::new();
    let mut offset = 0usize;
    for with_terminator in code.split_inclusive('\n') {
        let line = with_terminator
            .strip_suffix('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .unwrap_or(with_terminator);
        highlights.extend(
            document
                .line(line, &highlighter)
                .into_iter()
                .map(|(range, style)| (offset + range.start..offset + range.end, style)),
        );
        offset += with_terminator.len();
    }
    highlights
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_order_and_in_bounds(code: &str, highlights: &[(Range<usize>, HighlightStyle)]) {
        let mut previous_end = 0;
        for (range, _) in highlights {
            assert!(
                range.start >= previous_end,
                "ranges overlap or go backwards"
            );
            assert!(range.start < range.end);
            assert!(range.end <= code.len());
            assert!(code.is_char_boundary(range.start) && code.is_char_boundary(range.end));
            previous_end = range.end;
        }
    }

    #[test]
    fn a_known_language_is_coloured_across_lines() {
        load_syntax_assets();
        let code = "/* open\nstill comment */\nlet x = \"é\";\n";
        let highlights = highlight_code_block(code, "rust", Appearance::Dark);
        assert!(!highlights.is_empty());
        in_order_and_in_bounds(code, &highlights);
        let colour_at = |offset: usize| {
            highlights
                .iter()
                .find(|(range, _)| range.contains(&offset))
                .and_then(|(_, style)| style.color)
        };
        // The second line is a comment only because the first opened one.
        assert_eq!(colour_at(0), colour_at(code.find("still").expect("text")));
        assert_ne!(colour_at(0), colour_at(code.find("let").expect("text")));
    }

    #[test]
    fn a_block_asked_for_again_gets_the_same_colours_for_its_own_text() {
        load_syntax_assets();
        let dark = SyntaxStyle::fallback(Appearance::Dark);
        let light = SyntaxStyle::fallback(Appearance::Light);
        let code = "let remembered = 1; // a block no other test colours";
        let first = highlight_block_in(code, "rust", &dark);
        let again = highlight_block_in(code, "rust", &dark);
        assert!(Arc::ptr_eq(&first, &again), "a hit shares the colours");
        assert_eq!(
            first.to_vec(),
            parse_code_block(code, "rust", &dark),
            "a remembered block is what parsing it gives"
        );

        // The same text under another language or style is another block.
        let as_toml = highlight_block_in(code, "toml", &dark);
        assert_eq!(as_toml.to_vec(), parse_code_block(code, "toml", &dark));
        let in_light = highlight_block_in(code, "rust", &light);
        assert_eq!(in_light.to_vec(), parse_code_block(code, "rust", &light));
        assert_ne!(in_light.to_vec(), first.to_vec());
    }

    #[test]
    fn code_derived_from_a_ui_theme_is_coloured_in_that_theme() {
        load_syntax_assets();
        let themes = rgitui_theme::builtin_themes();
        let theme = themes
            .iter()
            .find(|theme| theme.name == "Catppuccin Latte")
            .expect("Latte is built in");
        let style = SyntaxStyle::for_setting(rgitui_settings::AUTO_SYNTAX_THEME, theme);
        let colors = SyntaxColors::for_theme(theme);
        let code = "let s = \"text\";";
        let highlights = parse_code_block(code, "rust", &style);
        let string = code.find('"').expect("string");
        let colour = highlights
            .iter()
            .find(|(range, _)| range.contains(&string))
            .and_then(|(_, style)| style.color)
            .expect("the string is coloured");
        let expected = syntect_color(colors.string);
        let drawn = syntect_color(colour);
        assert_eq!(
            (drawn.r, drawn.g, drawn.b),
            (expected.r, expected.g, expected.b)
        );
        // Another UI theme is another style.
        let other = SyntaxStyle::for_setting("auto", &themes[0]);
        assert_ne!(other.key(), style.key());
    }

    #[test]
    fn a_bundled_theme_is_chosen_by_name_and_an_unknown_name_derives() {
        let names = syntax_theme_names();
        assert!(names.contains(&"Nord") && names.contains(&"base16-ocean.dark"));
        assert!(!names.contains(&"ansi"), "terminal themes are left out");
        let theme = &rgitui_theme::builtin_themes()[0];
        let nord = SyntaxStyle::for_setting("Nord", theme);
        assert_eq!(nord.source, StyleSource::Bundled(EmbeddedThemeName::Nord));
        assert!(matches!(
            SyntaxStyle::for_setting("no such theme", theme).source,
            StyleSource::Derived(_)
        ));
    }

    #[test]
    fn the_block_cache_drops_the_block_used_longest_ago() {
        let block = |code: &str| CachedBlock {
            code: code.into(),
            token: "rust".into(),
            style: 0,
            highlights: BlockHighlights::default(),
            last_used: 0,
        };
        let mut cache = BlockCache::default();
        for hash in 0..BLOCK_CACHE_CAPACITY as u64 {
            cache.insert(hash, block("x"));
        }
        // Block 0 is used again, so block 1 is now the oldest.
        cache.clock += 1;
        cache.blocks.get_mut(&0).expect("kept").last_used = cache.clock;
        cache.insert(u64::MAX, block("y"));
        assert_eq!(cache.blocks.len(), BLOCK_CACHE_CAPACITY);
        assert!(cache.blocks.contains_key(&0));
        assert!(!cache.blocks.contains_key(&1));
        assert_eq!(cache.source_bytes, BLOCK_CACHE_CAPACITY);

        let big = "z".repeat(BLOCK_CACHE_BYTES);
        cache.insert(7, block(&big));
        assert_eq!(
            cache.blocks.len(),
            1,
            "a block of the whole budget stands alone"
        );
        assert_eq!(cache.source_bytes, BLOCK_CACHE_BYTES);
    }

    #[test]
    fn a_block_without_a_final_newline_and_with_crlf_stays_in_bounds() {
        load_syntax_assets();
        for code in ["fn a() {}", "fn a() {\r\n    1\r\n}", "\n\n", ""] {
            let highlights = highlight_code_block(code, "rs", Appearance::Light);
            in_order_and_in_bounds(code, &highlights);
        }
    }

    #[test]
    fn the_language_is_the_first_word_of_the_info_string() {
        load_syntax_assets();
        let code = "let x = 1;";
        assert!(!highlight_code_block(code, "rust,no_run", Appearance::Dark).is_empty());
        assert!(!highlight_code_block(code, "rust title=\"x\"", Appearance::Dark).is_empty());
        // An extension the bundled grammars reach only through the diff's own table.
        assert!(!highlight_code_block("const x = 1;", "ts", Appearance::Dark).is_empty());
    }

    #[test]
    fn an_unknown_or_missing_language_has_no_colours() {
        assert!(highlight_code_block("text", "", Appearance::Dark).is_empty());
        assert!(highlight_code_block("text", "no-such-language", Appearance::Dark).is_empty());
    }

    #[test]
    fn a_very_long_block_is_left_plain() {
        load_syntax_assets();
        let code = "let x = 1;\n".repeat(MAX_CODE_BLOCK_BYTES / 8);
        assert!(highlight_code_block(&code, "rust", Appearance::Dark).is_empty());
    }
}
