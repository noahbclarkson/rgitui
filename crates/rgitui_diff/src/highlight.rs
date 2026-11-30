//! Syntax colours for text read in order — a whole file, a fenced code block.
//!
//! The diff highlights each of its lines alone, because they come from two
//! versions of a file interleaved. Anything that is one document is parsed
//! here instead, with the parser's state carried from line to line, so a block
//! comment or a multi-line string is coloured to its end.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use gpui::HighlightStyle;
use rgitui_theme::Appearance;
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

use crate::{DiffViewer, SyntaxLineHighlighter};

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

type BlockHighlights = Vec<(Range<usize>, HighlightStyle)>;

/// One block's colours, with everything they were worked out from.
struct CachedBlock {
    hash: u64,
    code: Box<str>,
    token: Box<str>,
    appearance: Appearance,
    highlights: BlockHighlights,
}

/// The blocks coloured most recently, the latest last.
static BLOCK_CACHE: Mutex<Vec<CachedBlock>> = Mutex::new(Vec::new());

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
pub fn highlight_code_block(
    code: &str,
    language: &str,
    appearance: Appearance,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let token = language
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | ':'))
        .next()
        .unwrap_or_default();
    if token.is_empty() || code.len() > MAX_CODE_BLOCK_BYTES {
        return Vec::new();
    }

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut hasher);
    token.hash(&mut hasher);
    let hash = hasher.finish();
    let is_this_block = |block: &CachedBlock| {
        block.hash == hash
            && block.appearance == appearance
            && &*block.token == token
            && &*block.code == code
    };
    {
        let mut cache = BLOCK_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(position) = cache.iter().position(is_this_block) {
            let block = cache.remove(position);
            let highlights = block.highlights.clone();
            cache.push(block);
            return highlights;
        }
    }

    let highlights = parse_code_block(code, token, appearance);
    let mut cache = BLOCK_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if !cache.iter().any(is_this_block) {
        cache.push(CachedBlock {
            hash,
            code: code.into(),
            token: token.into(),
            appearance,
            highlights: highlights.clone(),
        });
        let mut bytes: usize = cache.iter().map(|block| block.code.len()).sum();
        while cache.len() > BLOCK_CACHE_CAPACITY || (bytes > BLOCK_CACHE_BYTES && cache.len() > 1) {
            bytes -= cache.remove(0).code.len();
        }
    }
    highlights
}

fn parse_code_block(code: &str, token: &str, appearance: Appearance) -> BlockHighlights {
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
        let code = "let remembered = 1; // a block no other test colours";
        let first = highlight_code_block(code, "rust", Appearance::Dark);
        assert_eq!(highlight_code_block(code, "rust", Appearance::Dark), first);
        assert_eq!(
            first,
            parse_code_block(code, "rust", Appearance::Dark),
            "a remembered block is what parsing it gives"
        );

        // The same text under another language or appearance is another block.
        let as_toml = highlight_code_block(code, "toml", Appearance::Dark);
        assert_eq!(as_toml, parse_code_block(code, "toml", Appearance::Dark));
        let light = highlight_code_block(code, "rust", Appearance::Light);
        assert_eq!(light, parse_code_block(code, "rust", Appearance::Light));
    }

    #[test]
    fn a_block_without_a_final_newline_and_with_crlf_stays_in_bounds() {
        for code in ["fn a() {}", "fn a() {\r\n    1\r\n}", "\n\n", ""] {
            let highlights = highlight_code_block(code, "rs", Appearance::Light);
            in_order_and_in_bounds(code, &highlights);
        }
    }

    #[test]
    fn the_language_is_the_first_word_of_the_info_string() {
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
        let code = "let x = 1;\n".repeat(MAX_CODE_BLOCK_BYTES / 8);
        assert!(highlight_code_block(&code, "rust", Appearance::Dark).is_empty());
    }
}
