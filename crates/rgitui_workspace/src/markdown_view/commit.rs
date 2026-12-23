//! Commit messages, read as Markdown without losing what the author typed.
//!
//! Commit bodies use the plain-text side of Markdown — lists, quotes, code
//! spans, indented blocks — but they are written for `git log`, which shows
//! every character. Anything Markdown would swallow is kept as typed here:
//! HTML-like text (`Vec<String>`), underscores (`__init__`), asterisks that
//! are globs, backslashes, entities, and the line breaks of trailers and
//! short lines. Only the breaks of a paragraph wrapped to a column are undone,
//! so it fits the panel it is shown in.

use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, LinkType, Parser, Tag, TagEnd};

use super::parse::{parser_options, Builder, Document};

/// The widest line taken to have been wrapped to a column. A longer one was
/// left unwrapped, so the break after it was meant.
const WIDEST_WRAP: usize = 100;
/// The narrowest column a paragraph is taken to be wrapped to.
const NARROWEST_WRAP: usize = 60;
/// How far short of the column a wrapped line may stop, beyond the word that
/// did not fit: text wrapped by hand is ragged.
const WRAP_SLACK: usize = 12;

pub(super) fn parse(source: &str) -> Document {
    let parser = Parser::new_ext(source, parser_options());
    let mut definitions: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, definition)| definition.span.clone())
        .collect();
    definitions.sort_by_key(|span| std::cmp::Reverse(span.start));

    let mut reader = Reader {
        source,
        builder: Builder::default(),
        definitions,
        literal_marks: Vec::new(),
        literal_brackets: Vec::new(),
        ruled_heading: false,
        read_to: 0,
        skip_to: 0,
        column: 0,
        wrap: None,
    };
    for (event, range) in parser.into_offset_iter() {
        reader.event(event, range);
    }
    reader.definitions_before(source.len() + 1);
    reader.builder.finish()
}

struct Reader<'a> {
    source: &'a str,
    builder: Builder,
    /// `[1]: https://…` lines, which Markdown leaves out of the text, last
    /// one first.
    definitions: Vec<Range<usize>>,
    /// For each open emphasis, the marks to show because they are not markup.
    literal_marks: Vec<Option<&'a str>>,
    /// For each open link, whether it was written between angle brackets.
    literal_brackets: Vec<bool>,
    /// The heading being read is a paragraph with a rule under it.
    ruled_heading: bool,
    /// Where the text read so far ends.
    read_to: usize,
    /// Events before this offset are part of text already shown as typed.
    skip_to: usize,
    /// The column the current run of text starts at.
    column: usize,
    /// The last block of lines looked at, and the column it is wrapped to.
    wrap: Option<(Range<usize>, usize)>,
}

impl<'a> Reader<'a> {
    fn event(&mut self, event: Event<'a>, range: Range<usize>) {
        if range.start < self.skip_to {
            return;
        }
        if let Event::Start(tag) = &event {
            if is_block(tag) {
                self.definitions_before(range.start);
            }
        }
        if !self.builder.has_open_text() {
            self.column = column_at(self.source, range.start);
        }
        let source = self.source;
        let typed = &source[range.clone()];
        match event {
            Event::Start(tag @ (Tag::Emphasis | Tag::Strong | Tag::Strikethrough)) => {
                let marks = marks_of(&tag, typed);
                let literal = !is_markup(source, &range, marks);
                self.literal_marks.push(literal.then_some(marks));
                if literal {
                    self.builder.text(marks);
                } else {
                    self.builder.event(Event::Start(tag));
                }
                self.read_to = range.start + marks.len();
            }
            Event::End(tag @ (TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough)) => {
                match self.literal_marks.pop().flatten() {
                    Some(marks) => self.builder.text(marks),
                    None => self.builder.event(Event::End(tag)),
                }
                self.read_to = range.end;
            }
            Event::Start(Tag::Image { .. }) => {
                self.builder.text(typed);
                self.skip_past(&range);
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let named = !matches!(
                    link_type,
                    LinkType::Inline | LinkType::Autolink | LinkType::Email
                );
                let bracketed = matches!(link_type, LinkType::Autolink | LinkType::Email);
                if bracketed {
                    self.builder.text("<");
                }
                self.builder.event(Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }));
                if named {
                    self.builder.text(typed);
                    self.builder.event(Event::End(TagEnd::Link));
                    self.skip_past(&range);
                } else {
                    self.literal_brackets.push(bracketed);
                }
            }
            Event::End(TagEnd::Link) => {
                self.builder.event(Event::End(TagEnd::Link));
                if self.literal_brackets.pop() == Some(true) {
                    self.builder.text(">");
                }
                self.read_to = range.end;
            }
            // A line of dashes under several lines separates them from what
            // follows; it does not make them a heading.
            Event::Start(Tag::Heading { .. })
                if !typed.starts_with('#') && typed.trim_end().lines().count() > 2 =>
            {
                self.ruled_heading = true;
                self.builder.event(Event::Start(Tag::Paragraph));
            }
            Event::End(TagEnd::Heading(HeadingLevel::H1 | HeadingLevel::H2))
                if std::mem::take(&mut self.ruled_heading) =>
            {
                self.builder.event(Event::End(TagEnd::Paragraph));
                self.builder.event(Event::Rule);
            }
            Event::Html(_) | Event::InlineHtml(_) => {
                self.builder.text(typed);
                self.read_to = range.end;
            }
            Event::Text(text) => {
                // Markdown drops the backslash of an escape.
                if range.start > self.read_to && source[..range.start].ends_with('\\') {
                    self.builder.text("\\");
                }
                if typed.starts_with('&') && typed != &*text {
                    self.builder.text(typed);
                } else {
                    self.builder.text(&text);
                }
                self.read_to = range.end;
            }
            Event::HardBreak => {
                if typed.starts_with('\\') {
                    self.builder.text("\\");
                }
                self.break_line(range.start);
                self.read_to = range.end;
            }
            Event::SoftBreak => {
                if self.is_wrap(range.start) {
                    self.builder.event(Event::SoftBreak);
                } else {
                    self.break_line(range.start);
                }
                self.read_to = range.end;
            }
            event => {
                self.builder.event(event);
                self.read_to = self.read_to.max(range.start);
            }
        }
    }

    fn skip_past(&mut self, range: &Range<usize>) {
        self.skip_to = range.end;
        self.read_to = range.end;
    }

    /// Shows the reference definitions that come before `offset`, as typed.
    fn definitions_before(&mut self, offset: usize) {
        let mut shown = String::new();
        while let Some(span) = self.definitions.pop_if(|span| span.start < offset) {
            if !shown.is_empty() {
                shown.push('\n');
            }
            shown.push_str(self.source[span].trim());
        }
        if !shown.is_empty() {
            self.builder.event(Event::Start(Tag::Paragraph));
            self.builder.text(&shown);
            self.builder.event(Event::End(TagEnd::Paragraph));
        }
    }

    /// Breaks the line, keeping how far the next one is indented.
    fn break_line(&mut self, at: usize) {
        let (_, next) = lines_around(self.source, at);
        let indent = column_at(self.source, next.start + indent_len(&self.source[next]))
            .saturating_sub(self.column);
        self.builder.text("\n");
        self.builder.text(&" ".repeat(indent));
    }

    /// Whether the line break near `at` only wrapped a paragraph, rather than
    /// ending a line the author meant to end.
    fn is_wrap(&mut self, at: usize) -> bool {
        let source = self.source;
        let (previous, next) = lines_around(source, at);
        let text = |line: &Range<usize>| {
            let line = &source[line.clone()];
            line[indent_len(line)..].trim_end()
        };
        let indented = |line: &Range<usize>| {
            column_at(source, line.start + indent_len(&source[line.clone()])) > self.column
        };
        if stands_alone(text(&previous)) || stands_alone(text(&next)) || indented(&next) {
            return false;
        }
        let length = source[previous.clone()].trim_end().chars().count();
        if length > WIDEST_WRAP {
            return false;
        }
        let wrap = match &self.wrap {
            Some((block, wrap)) if block.contains(&previous.start) => *wrap,
            _ => {
                let block = lines_until_blank(source, previous.start);
                let wrap = wrap_column(&source[block.clone()]);
                self.wrap = Some((block, wrap));
                wrap
            }
        };
        let first_word = text(&next).split_whitespace().next().unwrap_or_default();
        length + 1 + first_word.chars().count() + WRAP_SLACK > wrap
    }
}

fn is_block(tag: &Tag) -> bool {
    !matches!(
        tag,
        Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Link { .. }
            | Tag::Image { .. }
            | Tag::Superscript
            | Tag::Subscript
    )
}

/// The marks that open the emphasis `typed`, as written.
fn marks_of<'a>(tag: &Tag, typed: &'a str) -> &'a str {
    let length = match tag {
        Tag::Strong => 2,
        Tag::Strikethrough if typed.starts_with("~~") => 2,
        _ => 1,
    };
    typed.get(..length).unwrap_or(typed)
}

/// Whether the `marks` around `range` were meant as emphasis. Underscores
/// belong to names, single tildes to revisions and approximate numbers, and
/// asterisks next to a slash or a dot to globs.
fn is_markup(source: &str, range: &Range<usize>, marks: &str) -> bool {
    if marks.starts_with('_') || marks == "~" {
        return false;
    }
    if marks == "~~" {
        return true;
    }
    let inside = range.start + marks.len()..range.end.saturating_sub(marks.len());
    let Some(text) = source.get(inside) else {
        return false;
    };
    let before = source[..range.start].chars().next_back();
    let after = source[range.end..].chars().next();
    before.is_none_or(|c| c.is_whitespace() || "([{\"'*".contains(c))
        && after.is_none_or(|c| !c.is_alphanumeric() && c != '/')
        && text.starts_with(|c: char| c.is_alphanumeric() || "`\"'([<*".contains(c))
        && !text.ends_with('/')
        && (marks.len() == 2 || !text.ends_with('.'))
}

/// A trailer, or git's note of where a commit was picked from: a line of its
/// own, however long the line before it is.
fn stands_alone(line: &str) -> bool {
    line.starts_with("(cherry picked from commit ")
        || line.split_once(": ").is_some_and(|(token, value)| {
            !value.trim().is_empty()
                && token.starts_with(|c: char| c.is_ascii_uppercase())
                && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && (token.contains('-') || SHORT_TRAILERS.contains(&token))
        })
}

/// Trailer names without a dash in them, by which they could be a sentence.
const SHORT_TRAILERS: [&str; 8] = [
    "Bug", "Cc", "Closes", "Fixes", "Issue", "Link", "Refs", "Resolves",
];

/// The lines before and after the line break at or just after `at`.
fn lines_around(source: &str, at: usize) -> (Range<usize>, Range<usize>) {
    let end = source[at..].find('\n').map_or(source.len(), |ix| at + ix);
    let start = source[..end].rfind('\n').map_or(0, |ix| ix + 1);
    let next = (end + 1).min(source.len());
    let next_end = source[next..]
        .find('\n')
        .map_or(source.len(), |ix| next + ix);
    (start..end, next..next_end)
}

/// The run of lines around the one starting at `line`, up to a blank line on
/// either side.
fn lines_until_blank(source: &str, line: usize) -> Range<usize> {
    let mut start = line;
    while let Some(previous_end) = start.checked_sub(1) {
        let previous = source[..previous_end].rfind('\n').map_or(0, |ix| ix + 1);
        if source[previous..previous_end].trim().is_empty() {
            break;
        }
        start = previous;
    }
    let mut end = line;
    for text in source[line..].split_inclusive('\n') {
        if text.trim().is_empty() {
            break;
        }
        end += text.len();
    }
    start..end.max(line + 1)
}

/// The column `block` looks to be wrapped to: its longest line, leaving out
/// those that could not have been wrapped.
fn wrap_column(block: &str) -> usize {
    block
        .lines()
        .filter(|line| !line.contains("://"))
        .map(|line| line.trim_end().chars().count())
        .filter(|length| *length <= WIDEST_WRAP)
        .max()
        .unwrap_or_default()
        .max(NARROWEST_WRAP)
}

/// Bytes of indentation and quote markers `line` starts with.
fn indent_len(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t', '>']).len()
}

/// The column `offset` is at on its line, with tabs four columns wide.
fn column_at(source: &str, offset: usize) -> usize {
    let start = source[..offset].rfind('\n').map_or(0, |ix| ix + 1);
    source[start..offset]
        .chars()
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::super::parse::{plain_text, Block};
    use super::*;

    /// What the message reads as, one block per line.
    fn shown(source: &str) -> String {
        plain_text(&parse(source))
    }

    /// Reading `source` changes nothing about it.
    fn assert_verbatim(source: &str) {
        assert_eq!(shown(source), source);
    }

    #[test]
    fn code_like_text_is_shown_as_typed() {
        assert_verbatim("Return Vec<String> instead of Option<Foo>, so __init__.py is read");
        assert_verbatim("<div> and <!-- a comment --> stay, and so does &amp; or a\\_b\\.c");
        assert_verbatim("Match src/*.rs and tests/*.rs, or *.toml and *.lock");
        assert_verbatim("Pass *args and **kwargs through to _private_");
        assert_verbatim("Rebase HEAD~2..HEAD~1, which took ~5ms, not ~6ms");
        assert_verbatim("See ![shot](https://x.test/a.png)");
        assert_verbatim("C:\\temp\\foo and \\d+\\.\\d*");
        assert_verbatim("Signed off by Ann <ann@example.com> at <https://x.test>");
    }

    #[test]
    fn a_line_starting_with_a_tag_keeps_its_lines() {
        assert_verbatim("<Foo>\n  <Bar/>\n</Foo>");
    }

    #[test]
    fn markup_people_use_in_messages_still_works() {
        let document = parse("**Note:** use `git log` and *not* the ~~old~~ way\n\n- one\n- two");
        assert_eq!(
            plain_text(&document),
            "Note: use git log and not the old way\none\ntwo"
        );
        let Block::Paragraph(text) = &document.blocks[0] else {
            panic!("a paragraph first");
        };
        assert!(text.spans[0].style.strong);
        assert!(matches!(document.blocks[1], Block::List(_)));
    }

    #[test]
    fn short_lines_and_indented_lines_keep_their_breaks() {
        assert_verbatim("Results:\n  before 12ms\n  after 3ms");
        assert_verbatim("Faster.\nSmaller too.");
    }

    #[test]
    fn a_wrapped_paragraph_reads_as_one() {
        let wrapped = "The panel measured every row on every frame, which is slow in a long\n\
                       list, so rows are now measured once and the height is kept until the\n\
                       font changes.\nAnd this starts a new line.";
        assert_eq!(
            shown(wrapped),
            "The panel measured every row on every frame, which is slow in a long \
             list, so rows are now measured once and the height is kept until the \
             font changes.\nAnd this starts a new line."
        );
    }

    #[test]
    fn a_wrapped_list_item_reads_as_one() {
        assert_eq!(
            shown(
                "- measure every row once and keep the height until the font has changed\n  \
                 in the settings\n- another"
            ),
            "measure every row once and keep the height until the font has changed \
             in the settings\nanother"
        );
    }

    #[test]
    fn lines_nobody_wrapped_keep_their_breaks() {
        let long = "x".repeat(60) + " " + &"y".repeat(60);
        assert_verbatim(&format!("{long}\nand then"));
    }

    #[test]
    fn trailers_keep_a_line_each() {
        assert_verbatim(
            "Tested-by: Ann Example <ann.example@example.com>\n\
             Reviewed-by: Ben Example <ben.example@example.com>\n\
             Fixes: #12\n\
             Change-Id: I0123456789abcdef0123456789abcdef01234567\n\
             (cherry picked from commit 0123456789abcdef0123456789abcdef01234567)",
        );
    }

    #[test]
    fn link_definitions_are_not_dropped() {
        assert_verbatim("Described in [1].\n[1]: https://example.com/spec");
        let document = parse("Described in [1].\n\n[1]: https://example.com/spec");
        let Block::Paragraph(text) = &document.blocks[0] else {
            panic!("a paragraph first");
        };
        assert_eq!(text.link_at(14), Some("https://example.com/spec"));
        assert_eq!(
            plain_text(&document),
            "Described in [1].\n[1]: https://example.com/spec"
        );
    }

    #[test]
    fn a_rule_under_a_paragraph_does_not_make_it_a_heading() {
        let document = parse("one line\nand another\n---\nafter");
        assert!(matches!(document.blocks[0], Block::Paragraph(_)));
        assert_eq!(document.blocks[1], Block::Rule);
        assert!(matches!(
            parse("Results\n-------\nfast").blocks[0],
            Block::Heading { .. }
        ));
    }

    #[test]
    fn quotes_keep_their_text() {
        assert_eq!(shown("> short\n> lines"), "short\nlines");
    }
}
