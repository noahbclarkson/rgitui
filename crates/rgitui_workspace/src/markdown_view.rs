use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, FontStyle, FontWeight, HighlightStyle, SharedString, StrikethroughStyle, StyledText,
    UnderlineStyle,
};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use rgitui_theme::{ActiveTheme, StyledExt};
use rgitui_ui::{Label, LabelSize};

#[derive(Debug)]
enum MarkdownBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph {
        spans: Vec<InlineSpan>,
    },
    CodeBlock {
        code: String,
    },
    BlockQuote {
        blocks: Vec<MarkdownBlock>,
    },
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<MarkdownBlock>>,
    },
    /// A table's rows of cells, the first row being the header.
    Table {
        rows: Vec<Vec<Vec<InlineSpan>>>,
    },
    HorizontalRule,
}

#[derive(Debug, Clone)]
enum InlineSpan {
    Text(String),
    Bold(String),
    Italic(String),
    BoldItalic(String),
    Code(String),
    Strikethrough(String),
    Link { text: String },
}

struct ParseState {
    blocks: Vec<MarkdownBlock>,
    inline_spans: Vec<InlineSpan>,
    bold: bool,
    italic: bool,
    in_heading: Option<u8>,
    in_code_block: bool,
    code_block_content: String,
    blockquote_depth: u32,
    blockquote_blocks: Vec<Vec<MarkdownBlock>>,
    list_stack: Vec<ListState>,
    in_link: bool,
    strikethrough: bool,
    /// Rows of the table being parsed, and the cells of its current row.
    table_rows: Vec<Vec<Vec<InlineSpan>>>,
    table_row: Vec<Vec<InlineSpan>>,
    in_table_cell: bool,
}

struct ListState {
    ordered: bool,
    start: u64,
    items: Vec<Vec<MarkdownBlock>>,
    current_item_blocks: Vec<MarkdownBlock>,
    current_item_spans: Vec<InlineSpan>,
}

const MARKDOWN_CACHE_MAX_ENTRIES: usize = 128;
const MARKDOWN_CACHE_MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct MarkdownCache {
    entries: HashMap<String, Arc<Vec<MarkdownBlock>>>,
    recency: VecDeque<String>,
    source_bytes: usize,
}

impl MarkdownCache {
    fn get_or_parse(&mut self, text: &str) -> Arc<Vec<MarkdownBlock>> {
        if let Some(blocks) = self.entries.get(text).cloned() {
            self.touch(text);
            return blocks;
        }

        let blocks = Arc::new(parse_markdown(text));
        if text.len() > MARKDOWN_CACHE_MAX_SOURCE_BYTES {
            return blocks;
        }
        while self.entries.len() >= MARKDOWN_CACHE_MAX_ENTRIES
            || self.source_bytes.saturating_add(text.len()) > MARKDOWN_CACHE_MAX_SOURCE_BYTES
        {
            let Some(oldest) = self.recency.pop_front() else {
                break;
            };
            if self.entries.remove(&oldest).is_some() {
                self.source_bytes = self.source_bytes.saturating_sub(oldest.len());
            }
        }
        self.source_bytes += text.len();
        self.recency.push_back(text.to_owned());
        self.entries.insert(text.to_owned(), Arc::clone(&blocks));
        blocks
    }

    fn touch(&mut self, text: &str) {
        self.recency.retain(|existing| existing != text);
        self.recency.push_back(text.to_owned());
    }
}

thread_local! {
    static MARKDOWN_CACHE: RefCell<MarkdownCache> = RefCell::new(MarkdownCache::default());
}

fn cached_markdown(text: &str) -> Arc<Vec<MarkdownBlock>> {
    MARKDOWN_CACHE.with(|cache| cache.borrow_mut().get_or_parse(text))
}

fn parse_markdown(text: &str) -> Vec<MarkdownBlock> {
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES;
    let parser = Parser::new_ext(text, options);

    let mut state = ParseState {
        blocks: Vec::new(),
        inline_spans: Vec::new(),
        bold: false,
        italic: false,
        in_heading: None,
        in_code_block: false,
        code_block_content: String::new(),
        blockquote_depth: 0,
        blockquote_blocks: Vec::new(),
        list_stack: Vec::new(),
        in_link: false,
        strikethrough: false,
        table_rows: Vec::new(),
        table_row: Vec::new(),
        in_table_cell: false,
    };

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                state.in_heading = Some(level as u8);
                state.inline_spans.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(level) = state.in_heading.take() {
                    let spans = std::mem::take(&mut state.inline_spans);
                    push_block(&mut state, MarkdownBlock::Heading { level, spans });
                }
            }
            Event::Start(Tag::Paragraph) => {
                state.inline_spans.clear();
            }
            Event::End(TagEnd::Paragraph) => {
                let spans = std::mem::take(&mut state.inline_spans);
                if !spans.is_empty() {
                    push_block(&mut state, MarkdownBlock::Paragraph { spans });
                }
            }
            Event::Start(Tag::CodeBlock(_)) => {
                state.in_code_block = true;
                state.code_block_content.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                state.in_code_block = false;
                let code = std::mem::take(&mut state.code_block_content);
                let code = code.trim_end().to_string();
                push_block(&mut state, MarkdownBlock::CodeBlock { code });
            }
            Event::Start(Tag::BlockQuote(_)) => {
                state.blockquote_depth += 1;
                state.blockquote_blocks.push(Vec::new());
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                state.blockquote_depth = state.blockquote_depth.saturating_sub(1);
                if let Some(blocks) = state.blockquote_blocks.pop() {
                    push_block(&mut state, MarkdownBlock::BlockQuote { blocks });
                }
            }
            Event::Start(Tag::List(first_item)) => {
                // A list nested in an item follows the item's own text. Settle
                // that text into a paragraph first, or it would be emitted when
                // the item ends — after the nested list instead of before it.
                if let Some(parent) = state.list_stack.last_mut() {
                    let spans = std::mem::take(&mut parent.current_item_spans);
                    if !spans.is_empty() {
                        parent
                            .current_item_blocks
                            .push(MarkdownBlock::Paragraph { spans });
                    }
                }
                let ordered = first_item.is_some();
                let start = first_item.unwrap_or(0);
                state.list_stack.push(ListState {
                    ordered,
                    start,
                    items: Vec::new(),
                    current_item_blocks: Vec::new(),
                    current_item_spans: Vec::new(),
                });
            }
            Event::End(TagEnd::List(_)) => {
                if let Some(list_state) = state.list_stack.pop() {
                    push_block(
                        &mut state,
                        MarkdownBlock::List {
                            ordered: list_state.ordered,
                            start: list_state.start,
                            items: list_state.items,
                        },
                    );
                }
            }
            Event::Start(Tag::Item) => {
                if let Some(list) = state.list_stack.last_mut() {
                    list.current_item_blocks.clear();
                    list.current_item_spans.clear();
                }
            }
            Event::End(TagEnd::Item) => {
                if let Some(list) = state.list_stack.last_mut() {
                    let spans = std::mem::take(&mut list.current_item_spans);
                    if !spans.is_empty() {
                        list.current_item_blocks
                            .push(MarkdownBlock::Paragraph { spans });
                    }
                    let blocks = std::mem::take(&mut list.current_item_blocks);
                    list.items.push(blocks);
                }
            }
            Event::Start(Tag::Strong) => {
                state.bold = true;
            }
            Event::End(TagEnd::Strong) => {
                state.bold = false;
            }
            Event::Start(Tag::Emphasis) => {
                state.italic = true;
            }
            Event::End(TagEnd::Emphasis) => {
                state.italic = false;
            }
            Event::Start(Tag::Link { .. }) => {
                state.in_link = true;
            }
            Event::End(TagEnd::Link) => {
                state.in_link = false;
            }
            Event::Start(Tag::Strikethrough) => {
                state.strikethrough = true;
            }
            Event::End(TagEnd::Strikethrough) => {
                state.strikethrough = false;
            }
            Event::Start(Tag::Table(_)) => {
                state.table_rows.clear();
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                state.table_row.clear();
            }
            Event::Start(Tag::TableCell) => {
                state.in_table_cell = true;
                state.inline_spans.clear();
            }
            Event::End(TagEnd::TableCell) => {
                state.in_table_cell = false;
                let cell = std::mem::take(&mut state.inline_spans);
                state.table_row.push(cell);
            }
            Event::End(TagEnd::TableHead) | Event::End(TagEnd::TableRow) => {
                let row = std::mem::take(&mut state.table_row);
                state.table_rows.push(row);
            }
            Event::End(TagEnd::Table) => {
                let rows = std::mem::take(&mut state.table_rows);
                push_block(&mut state, MarkdownBlock::Table { rows });
            }
            Event::Text(text) => {
                if state.in_code_block {
                    state.code_block_content.push_str(&text);
                } else if state.in_table_cell {
                    let span = make_span(&text, &state);
                    state.inline_spans.push(span);
                } else if !state.list_stack.is_empty() {
                    let span = make_span(&text, &state);
                    if let Some(list) = state.list_stack.last_mut() {
                        list.current_item_spans.push(span);
                    }
                } else {
                    let span = make_span(&text, &state);
                    state.inline_spans.push(span);
                }
            }
            Event::Code(text) => {
                let span = InlineSpan::Code(text.to_string());
                if state.in_table_cell {
                    state.inline_spans.push(span);
                } else if !state.list_stack.is_empty() {
                    if let Some(list) = state.list_stack.last_mut() {
                        list.current_item_spans.push(span);
                    }
                } else {
                    state.inline_spans.push(span);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                // A soft break is a line wrap in the source and reads as a
                // space; a hard break is an explicit new line.
                let text = if matches!(event, Event::HardBreak) {
                    "\n"
                } else {
                    " "
                };
                let span = InlineSpan::Text(text.to_string());
                if !state.list_stack.is_empty() {
                    if let Some(list) = state.list_stack.last_mut() {
                        list.current_item_spans.push(span);
                    }
                } else {
                    state.inline_spans.push(span);
                }
            }
            Event::Rule => {
                push_block(&mut state, MarkdownBlock::HorizontalRule);
            }
            _ => {}
        }
    }

    if !state.inline_spans.is_empty() {
        let spans = std::mem::take(&mut state.inline_spans);
        state.blocks.push(MarkdownBlock::Paragraph { spans });
    }

    state.blocks
}

fn make_span(text: &str, state: &ParseState) -> InlineSpan {
    let (bold, italic) = (state.bold, state.italic);
    if state.in_link {
        InlineSpan::Link {
            text: text.to_string(),
        }
    } else if state.strikethrough {
        InlineSpan::Strikethrough(text.to_string())
    } else if bold && italic {
        InlineSpan::BoldItalic(text.to_string())
    } else if bold {
        InlineSpan::Bold(text.to_string())
    } else if italic {
        InlineSpan::Italic(text.to_string())
    } else {
        InlineSpan::Text(text.to_string())
    }
}

fn push_block(state: &mut ParseState, block: MarkdownBlock) {
    if state.blockquote_depth > 0 {
        if let Some(bq_blocks) = state.blockquote_blocks.last_mut() {
            bq_blocks.push(block);
            return;
        }
    }
    if let Some(list) = state.list_stack.last_mut() {
        list.current_item_blocks.push(block);
        return;
    }
    state.blocks.push(block);
}

fn render_inline_spans(spans: &[InlineSpan], cx: &gpui::App) -> impl IntoElement {
    let colors = cx.colors();
    let mut full_text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();

    for span in spans {
        let start = full_text.len();
        match span {
            InlineSpan::Text(t) => {
                full_text.push_str(t);
            }
            InlineSpan::Bold(t) => {
                full_text.push_str(t);
                highlights.push((
                    start..full_text.len(),
                    HighlightStyle {
                        font_weight: Some(FontWeight::BOLD),
                        ..Default::default()
                    },
                ));
            }
            InlineSpan::Italic(t) => {
                full_text.push_str(t);
                highlights.push((
                    start..full_text.len(),
                    HighlightStyle {
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    },
                ));
            }
            InlineSpan::BoldItalic(t) => {
                full_text.push_str(t);
                highlights.push((
                    start..full_text.len(),
                    HighlightStyle {
                        font_weight: Some(FontWeight::BOLD),
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    },
                ));
            }
            InlineSpan::Code(t) => {
                full_text.push_str(t);
                highlights.push((
                    start..full_text.len(),
                    HighlightStyle {
                        background_color: Some(gpui::Hsla {
                            a: 0.15,
                            ..colors.text
                        }),
                        ..Default::default()
                    },
                ));
            }
            InlineSpan::Strikethrough(t) => {
                full_text.push_str(t);
                highlights.push((
                    start..full_text.len(),
                    HighlightStyle {
                        strikethrough: Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        }),
                        ..Default::default()
                    },
                ));
            }
            InlineSpan::Link { text } => {
                full_text.push_str(text);
                highlights.push((
                    start..full_text.len(),
                    HighlightStyle {
                        color: Some(colors.text_accent),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: false,
                        }),
                        ..Default::default()
                    },
                ));
            }
        }
    }

    if full_text.is_empty() {
        return div().into_any_element();
    }

    // Highlights are resolved against the style inherited where the text is
    // laid out, so unstyled runs take the surrounding colour and font whether
    // or not the paragraph has any emphasis in it.
    div()
        .child(StyledText::new(SharedString::from(full_text)).with_highlights(highlights))
        .into_any_element()
}

fn render_block(block: &MarkdownBlock, cx: &gpui::App) -> gpui::AnyElement {
    let colors = cx.colors();

    match block {
        MarkdownBlock::Heading { level, spans } => {
            // Body text is 12px, so the top two levels step up to 14px and the
            // rest stay at body size, told apart by weight alone.
            let text = spans_to_plain_text(spans);
            let label = match level {
                1 => Label::new(text)
                    .size(LabelSize::Small)
                    .weight(FontWeight::BOLD),
                2 => Label::new(text)
                    .size(LabelSize::Small)
                    .weight(FontWeight::SEMIBOLD),
                _ => Label::new(text)
                    .size(LabelSize::XSmall)
                    .weight(FontWeight::SEMIBOLD),
            };
            div().pt_1().child(label).into_any_element()
        }
        MarkdownBlock::Paragraph { spans } => div()
            .text_xs()
            .child(render_inline_spans(spans, cx))
            .into_any_element(),
        MarkdownBlock::CodeBlock { code } => {
            let code_text: SharedString = code.clone().into();
            div()
                .w_full()
                .bg(colors.editor_background)
                .rounded_sm()
                .px_2()
                .py_1p5()
                .font_family("Lilex")
                .text_xs()
                .text_color(colors.text)
                .child(code_text)
                .into_any_element()
        }
        MarkdownBlock::Table { rows } => {
            let mut table = div()
                .v_flex()
                .w_full()
                .border_1()
                .border_color(colors.border_variant)
                .rounded_sm()
                .text_xs();
            for (row_ix, row) in rows.iter().enumerate() {
                let mut row_el = div().flex().flex_row().w_full().when(row_ix > 0, |el| {
                    el.border_t_1().border_color(colors.border_variant)
                });
                for cell in row {
                    row_el = row_el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .when(row_ix == 0, |el| el.font_weight(FontWeight::SEMIBOLD))
                            .child(render_inline_spans(cell, cx)),
                    );
                }
                table = table.child(row_el);
            }
            table.into_any_element()
        }
        MarkdownBlock::BlockQuote { blocks } => {
            let mut container = div()
                .v_flex()
                .gap(px(4.))
                .border_l_2()
                .border_color(colors.border_variant)
                .pl(px(12.))
                .text_color(colors.text_muted);
            for b in blocks {
                container = container.child(render_block(b, cx));
            }
            container.into_any_element()
        }
        MarkdownBlock::List {
            ordered,
            start,
            items,
        } => {
            let mut list_container = div().v_flex().gap(px(2.)).pl(px(12.));
            for (i, item_blocks) in items.iter().enumerate() {
                let marker: SharedString = if *ordered {
                    format!("{}.", start + i as u64).into()
                } else {
                    "\u{2022}".into()
                };
                let mut item_content = div().v_flex().gap(px(2.)).flex_1().min_w_0();
                for b in item_blocks {
                    item_content = item_content.child(render_block(b, cx));
                }
                list_container = list_container.child(
                    div()
                        .h_flex()
                        .items_start()
                        .gap(px(4.))
                        .text_xs()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(16.))
                                .text_color(colors.text_muted)
                                .child(marker),
                        )
                        .child(item_content),
                );
            }
            list_container.into_any_element()
        }
        MarkdownBlock::HorizontalRule => div()
            .w_full()
            .h(px(1.))
            .my(px(4.))
            .bg(colors.border_variant)
            .into_any_element(),
    }
}

fn spans_to_plain_text(spans: &[InlineSpan]) -> SharedString {
    let mut text = String::new();
    for span in spans {
        match span {
            InlineSpan::Text(t)
            | InlineSpan::Bold(t)
            | InlineSpan::Italic(t)
            | InlineSpan::BoldItalic(t)
            | InlineSpan::Code(t)
            | InlineSpan::Strikethrough(t) => text.push_str(t),
            InlineSpan::Link { text: t } => text.push_str(t),
        }
    }
    text.into()
}

/// Render `text` as Markdown. Text styling is inherited from where the result
/// is placed, so the caller sets the colour and the block takes it.
pub fn render_markdown(text: &str, cx: &gpui::App) -> gpui::AnyElement {
    if text.is_empty() {
        return div().into_any_element();
    }
    let blocks = cached_markdown(text);
    if blocks.is_empty() {
        return div().into_any_element();
    }
    let mut container = div().v_flex().gap(px(6.));
    for block in blocks.iter() {
        container = container.child(render_block(block, cx));
    }
    container.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_cache_reuses_parsed_blocks() {
        let mut cache = MarkdownCache::default();
        let first = cache.get_or_parse("**cached** body");
        let second = cache.get_or_parse("**cached** body");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn markdown_cache_is_bounded_by_entry_count() {
        let mut cache = MarkdownCache::default();
        for index in 0..=MARKDOWN_CACHE_MAX_ENTRIES {
            cache.get_or_parse(&format!("body {index}"));
        }
        assert_eq!(cache.entries.len(), MARKDOWN_CACHE_MAX_ENTRIES);
        assert!(!cache.entries.contains_key("body 0"));
    }

    // --- parse_markdown tests ---

    #[test]
    fn parse_markdown_empty_string() {
        let blocks = parse_markdown("");
        assert!(blocks.is_empty());
    }

    #[test]
    fn parse_markdown_plain_text() {
        let blocks = parse_markdown("Hello world");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph, got {:?}", blocks[0]);
        };
        assert_eq!(spans.len(), 1);
        assert!(matches!(&spans[0], InlineSpan::Text(t) if t == "Hello world"));
    }

    #[test]
    fn parse_markdown_heading_level_1() {
        let blocks = parse_markdown("# Hello");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::Heading { level, spans } = &blocks[0] else {
            panic!("expected Heading");
        };
        assert_eq!(*level, 1);
        assert!(matches!(&spans[0], InlineSpan::Text(t) if t == "Hello"));
    }

    #[test]
    fn parse_markdown_heading_level_2() {
        let blocks = parse_markdown("## Hello");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::Heading { level, .. } = &blocks[0] else {
            panic!("expected Heading");
        };
        assert_eq!(*level, 2);
    }

    #[test]
    fn parse_markdown_heading_level_6() {
        let blocks = parse_markdown("###### H6");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::Heading { level, .. } = &blocks[0] else {
            panic!("expected Heading");
        };
        assert_eq!(*level, 6);
    }

    #[test]
    fn parse_markdown_code_block() {
        let blocks = parse_markdown("```\nlet x = 1;\n```");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::CodeBlock { code } = &blocks[0] else {
            panic!("expected CodeBlock");
        };
        assert_eq!(code, "let x = 1;");
    }

    #[test]
    fn parse_markdown_code_block_trims_trailing_whitespace() {
        let blocks = parse_markdown("```\nlet x = 1;   \n```");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::CodeBlock { code } = &blocks[0] else {
            panic!("expected CodeBlock");
        };
        assert_eq!(code, "let x = 1;");
    }

    #[test]
    fn parse_markdown_blockquote() {
        let blocks = parse_markdown("> Hello");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::BlockQuote { blocks: inner } = &blocks[0] else {
            panic!("expected BlockQuote");
        };
        assert_eq!(inner.len(), 1);
        assert!(matches!(&inner[0], MarkdownBlock::Paragraph { .. }));
    }

    #[test]
    fn parse_markdown_unordered_list() {
        let blocks = parse_markdown("- item1\n- item2");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::List { ordered, items, .. } = &blocks[0] else {
            panic!("expected List");
        };
        assert!(!*ordered);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn parse_markdown_ordered_list() {
        let blocks = parse_markdown("1. first\n2. second");
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::List { ordered, .. } = &blocks[0] else {
            panic!("expected List");
        };
        assert!(*ordered);
    }

    #[test]
    fn parse_markdown_horizontal_rule() {
        let blocks = parse_markdown("---\ntext");
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], MarkdownBlock::HorizontalRule));
    }

    #[test]
    fn parse_markdown_bold() {
        let blocks = parse_markdown("**bold**");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert!(matches!(&spans[0], InlineSpan::Bold(t) if t == "bold"));
    }

    #[test]
    fn parse_markdown_italic() {
        let blocks = parse_markdown("*italic*");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert!(matches!(&spans[0], InlineSpan::Italic(t) if t == "italic"));
    }

    #[test]
    fn parse_markdown_bold_italic() {
        let blocks = parse_markdown("***bold italic***");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert!(matches!(&spans[0], InlineSpan::BoldItalic(t) if t == "bold italic"));
    }

    #[test]
    fn parse_markdown_inline_code() {
        let blocks = parse_markdown("`code`");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert!(matches!(&spans[0], InlineSpan::Code(t) if t == "code"));
    }

    #[test]
    fn parse_markdown_link() {
        let blocks = parse_markdown("[link text](http://example.com)");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert!(matches!(&spans[0], InlineSpan::Link { text } if text == "link text"));
    }

    #[test]
    fn parse_markdown_strikethrough() {
        let blocks = parse_markdown("~~strike~~ kept");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert!(matches!(&spans[0], InlineSpan::Strikethrough(t) if t == "strike"));
        assert!(matches!(&spans[1], InlineSpan::Text(t) if t == " kept"));
    }

    #[test]
    fn a_nested_list_follows_its_parent_item_text() {
        let blocks = parse_markdown("- parent\n  - child");
        let MarkdownBlock::List { items, .. } = &blocks[0] else {
            panic!("expected List");
        };
        let item = &items[0];
        assert!(
            matches!(&item[0], MarkdownBlock::Paragraph { spans } if spans_to_plain_text(spans) == "parent"),
            "the item's own text comes first: {item:?}"
        );
        assert!(matches!(&item[1], MarkdownBlock::List { .. }));
    }

    #[test]
    fn a_hard_break_is_a_new_line_and_a_soft_break_a_space() {
        let blocks = parse_markdown("one  \ntwo\nthree");
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert_eq!(spans_to_plain_text(spans), "one\ntwo three");
    }

    #[test]
    fn parse_markdown_multiline_paragraph() {
        let blocks = parse_markdown("Line one\nLine two");
        // pulldown_cmark emits SoftBreak between lines in the same paragraph
        let MarkdownBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected Paragraph");
        };
        // SoftBreak becomes a space
        assert!(!spans.is_empty());
    }

    #[test]
    fn parse_markdown_table() {
        let blocks = parse_markdown("| a | b |\n|---|---|\n| 1 | `2` |");
        let [MarkdownBlock::Table { rows }] = blocks.as_slice() else {
            panic!("expected one Table, got {blocks:?}");
        };
        let text: Vec<Vec<String>> = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| spans_to_plain_text(cell).to_string())
                    .collect()
            })
            .collect();
        assert_eq!(text, vec![vec!["a", "b"], vec!["1", "2"]]);
    }

    // --- spans_to_plain_text tests ---

    #[test]
    fn spans_to_plain_text_text_only() {
        let spans = vec![InlineSpan::Text("hello".to_string())];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "hello");
    }

    #[test]
    fn spans_to_plain_text_bold() {
        let spans = vec![InlineSpan::Bold("bold".to_string())];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "bold");
    }

    #[test]
    fn spans_to_plain_text_italic() {
        let spans = vec![InlineSpan::Italic("italic".to_string())];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "italic");
    }

    #[test]
    fn spans_to_plain_text_bold_italic() {
        let spans = vec![InlineSpan::BoldItalic("bi".to_string())];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "bi");
    }

    #[test]
    fn spans_to_plain_text_code() {
        let spans = vec![InlineSpan::Code("code".to_string())];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "code");
    }

    #[test]
    fn spans_to_plain_text_link() {
        let spans = vec![InlineSpan::Link {
            text: "link text".to_string(),
        }];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "link text");
    }

    #[test]
    fn spans_to_plain_text_multiple_spans() {
        let spans = vec![
            InlineSpan::Text("hello".to_string()),
            InlineSpan::Bold(" bold".to_string()),
            InlineSpan::Italic(" italic".to_string()),
        ];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "hello bold italic");
    }

    #[test]
    fn spans_to_plain_text_empty() {
        let spans: Vec<InlineSpan> = vec![];
        let result: SharedString = spans_to_plain_text(&spans);
        assert_eq!(result.to_string(), "");
    }
}
