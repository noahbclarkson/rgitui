//! Syntax colours for text read in order — a whole file, a fenced code block.
//!
//! The diff highlights each of its lines alone, because they come from two
//! versions of a file interleaved. Anything that is one document is parsed
//! here instead, with the parser's state carried from line to line, so a block
//! comment or a multi-line string is coloured to its end.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use gpui::{App, HighlightStyle};
use rgitui_theme::Appearance;
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

use crate::{DiffViewer, SyntaxLineHighlighter, SYNTAX_ASSETS};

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
    appearance: Appearance,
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
    // The highlighters are derived from the themes once each; deriving them
    // here keeps that off the first frame that colours a code block too.
    DiffViewer::syntax_highlighter(Appearance::Dark);
    DiffViewer::syntax_highlighter(Appearance::Light);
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
pub(crate) struct DocumentHighlighter {
    syntax_set: &'static SyntaxSet,
    highlighter: &'static Highlighter<'static>,
    parse_state: ParseState,
    highlight_state: HighlightState,
    /// The line with its newline put back, reused between lines.
    buffer: String,
}

impl DocumentHighlighter {
    /// A highlighter for the grammar of the file at `path`, or `None` when
    /// there is no grammar for it.
    pub fn for_path(path: &str, appearance: Appearance) -> Option<Self> {
        match DiffViewer::syntax_line_highlighter(path, appearance) {
            SyntaxLineHighlighter::Syntect {
                syntax_set,
                syntax,
                highlighter,
            } => Some(Self::new(syntax_set, syntax, highlighter)),
            SyntaxLineHighlighter::Plain => None,
        }
    }

    fn new(
        syntax_set: &'static SyntaxSet,
        syntax: &'static SyntaxReference,
        highlighter: &'static Highlighter<'static>,
    ) -> Self {
        Self {
            syntax_set,
            highlighter,
            parse_state: ParseState::new(syntax),
            highlight_state: HighlightState::new(highlighter, ScopeStack::new()),
            buffer: String::new(),
        }
    }

    /// The colours of the next line, as byte ranges into `line`, which is
    /// given without its line terminator.
    pub fn line(&mut self, line: &str) -> Vec<(Range<usize>, HighlightStyle)> {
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
            self.highlighter,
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
    pub fn skip_line(&mut self) {
        // Feeding an empty line keeps the state moving without the cost.
        let _ = self.line("");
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
/// The last few blocks are remembered, so a view that draws the same block on
/// every frame parses it once.
///
/// Until the syntax assets have loaded — off the UI thread, started when the
/// first diff viewer is made — blocks come back plain; the windows are
/// redrawn when the load finishes, and asked again then.
pub fn highlight_code_block(code: &str, language: &str, appearance: Appearance) -> BlockHighlights {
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
    (appearance == Appearance::Dark).hash(&mut hasher);
    let hash = hasher.finish();
    let is_this_block = |block: &CachedBlock| {
        block.appearance == appearance && &*block.token == token && &*block.code == code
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

    let highlights: BlockHighlights = parse_code_block(code, token, appearance).into();
    let mut cache = BLOCK_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.insert(
        hash,
        CachedBlock {
            code: code.into(),
            token: token.into(),
            appearance,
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
    appearance: Appearance,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let assets = DiffViewer::syntax_assets();
    let Some(syntax) = assets
        .syntax_set
        .find_syntax_by_token(token)
        .or_else(|| DiffViewer::syntax_for_path(&format!("block.{token}")))
    else {
        return Vec::new();
    };
    let mut document = DocumentHighlighter::new(
        &assets.syntax_set,
        syntax,
        DiffViewer::syntax_highlighter(appearance),
    );
    let mut highlights = Vec::new();
    let mut offset = 0usize;
    for with_terminator in code.split_inclusive('\n') {
        let line = with_terminator
            .strip_suffix('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .unwrap_or(with_terminator);
        highlights.extend(
            document
                .line(line)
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
        let code = "let remembered = 1; // a block no other test colours";
        let first = highlight_code_block(code, "rust", Appearance::Dark);
        let again = highlight_code_block(code, "rust", Appearance::Dark);
        assert!(Arc::ptr_eq(&first, &again), "a hit shares the colours");
        assert_eq!(
            first.to_vec(),
            parse_code_block(code, "rust", Appearance::Dark),
            "a remembered block is what parsing it gives"
        );

        // The same text under another language or appearance is another block.
        let as_toml = highlight_code_block(code, "toml", Appearance::Dark);
        assert_eq!(
            as_toml.to_vec(),
            parse_code_block(code, "toml", Appearance::Dark)
        );
        let light = highlight_code_block(code, "rust", Appearance::Light);
        assert_eq!(
            light.to_vec(),
            parse_code_block(code, "rust", Appearance::Light)
        );
    }

    #[test]
    fn the_block_cache_drops_the_block_used_longest_ago() {
        let block = |code: &str| CachedBlock {
            code: code.into(),
            token: "rust".into(),
            appearance: Appearance::Dark,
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
