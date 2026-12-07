use super::{Theme, highlight_code};
use crate::text::measure::{clip_text_to_budget, text_width};
use crate::text::wrap;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::ops::Range;

#[derive(Default)]
struct StyledLine {
    spans: Vec<Span<'static>>,
    preserve_whitespace: bool,
    details: Option<usize>,
}

/// A rendered comment is mostly text, but images are handed to the caller whole
/// so a terminal that can draw them is not stuck with their alt text.
pub enum Block {
    Text(Line<'static>),
    /// A `<details>` summary, numbered in document order.
    Summary {
        line: Line<'static>,
        details: usize,
    },
    Image {
        url: String,
        alt: String,
    },
}

enum Piece {
    Line(StyledLine),
    Image {
        url: String,
        alt: String,
    },
    Code {
        language: String,
        lines: Vec<Vec<Span<'static>>>,
    },
}

impl Piece {
    const fn is_content(&self) -> bool {
        !matches!(self, Self::Line(line) if line.spans.is_empty())
    }
}

struct PendingImage {
    url: String,
    alt: String,
}

struct ListState {
    next: Option<u64>,
}

struct CodeBlock {
    language: String,
    text: String,
}

struct Builder {
    theme: Theme,
    toggled: Vec<usize>,
    lines: Vec<Piece>,
    current: StyledLine,
    style: Style,
    style_stack: Vec<Style>,
    lists: Vec<ListState>,
    quote_depth: usize,
    item_depth: usize,
    code: Option<CodeBlock>,
    table_cell: usize,
    table_header: bool,
    markup: Markup,
    image: Option<PendingImage>,
}

/// Raw HTML arrives a line or a tag per event, so what it has opened outlives
/// the event that opened it.
#[derive(Default)]
struct Markup {
    in_summary: bool,
    in_comment: bool,
    /// Each enclosing `<details>` and whether it is shown open.
    details: Vec<(usize, bool)>,
    details_count: usize,
    /// How deep inside a closed `<details>` body the parser is. GitHub shows
    /// only the summary of one, so nothing in it is drawn.
    hidden_depth: usize,
    /// Set when a `<details>` closes. Summaries stack, but what follows them
    /// is set apart by a blank line.
    is_after_details: bool,
}

impl Builder {
    fn new(theme: Theme, toggled: &[usize]) -> Self {
        Self {
            theme,
            toggled: toggled.to_vec(),
            lines: Vec::new(),
            current: StyledLine::default(),
            style: Style::default().fg(theme.code),
            style_stack: Vec::new(),
            lists: Vec::new(),
            quote_depth: 0,
            item_depth: 0,
            code: None,
            table_cell: 0,
            table_header: false,
            markup: Markup::default(),
            image: None,
        }
    }

    fn append(&mut self, text: impl Into<String>, style: Style) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        if std::mem::take(&mut self.markup.is_after_details) {
            self.blank_line();
        }
        self.ensure_quote_prefix();
        push_span(&mut self.current.spans, text, style);
    }

    fn append_current(&mut self, text: impl Into<String>) {
        if let Some(image) = &mut self.image {
            image.alt.push_str(&text.into());
            return;
        }

        let style = if self.markup.in_summary {
            self.style
                .fg(self.theme.heading)
                .add_modifier(Modifier::BOLD)
        } else if self.table_header {
            self.style.add_modifier(Modifier::BOLD)
        } else {
            self.style
        };
        self.append(text, style);
    }

    fn ensure_quote_prefix(&mut self) {
        if !self.current.spans.is_empty() || self.quote_depth == 0 {
            return;
        }
        push_span(
            &mut self.current.spans,
            "│ ".repeat(self.quote_depth),
            Style::default().fg(self.theme.purple),
        );
    }

    fn finish_line(&mut self) {
        if self.current.spans.is_empty() {
            return;
        }
        self.lines
            .push(Piece::Line(std::mem::take(&mut self.current)));
    }

    fn blank_line(&mut self) {
        self.finish_line();
        if self.lines.last().is_some_and(Piece::is_content) {
            self.lines.push(Piece::Line(StyledLine::default()));
        }
    }

    fn push_image(&mut self, url: String, alt: String) {
        self.finish_line();
        self.lines.push(Piece::Image { url, alt });
    }

    fn push_style(&mut self, style: Style) {
        self.style_stack.push(self.style);
        self.style = style;
    }

    fn pop_style(&mut self) {
        if let Some(style) = self.style_stack.pop() {
            self.style = style;
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if self.item_depth == 0 {
                    self.finish_line();
                }
            }
            Tag::Heading { .. } => {
                self.finish_line();
                self.append(
                    "▸ ",
                    Style::default()
                        .fg(self.theme.accent)
                        .add_modifier(Modifier::BOLD),
                );
                self.push_style(
                    self.style
                        .fg(self.theme.heading)
                        .add_modifier(Modifier::BOLD),
                );
            }
            Tag::BlockQuote(_) => {
                self.finish_line();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.finish_line();
                let language = match kind {
                    CodeBlockKind::Indented => String::new(),
                    CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                };
                self.code = Some(CodeBlock {
                    language,
                    text: String::new(),
                });
            }
            Tag::List(start) => {
                self.finish_line();
                self.lists.push(ListState { next: start });
            }
            Tag::Item => {
                self.finish_line();
                self.item_depth += 1;
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                let marker = match self
                    .lists
                    .last_mut()
                    .and_then(|list| list.next.as_mut())
                {
                    Some(next) => {
                        let marker = format!("{next}. ");
                        *next += 1;
                        marker
                    }
                    None => "• ".into(),
                };
                self.append(
                    format!("{indent}{marker}"),
                    Style::default().fg(self.theme.purple),
                );
            }
            Tag::FootnoteDefinition(label) => {
                self.finish_line();
                self.append(
                    format!("[{}] ", label.into_string()),
                    Style::default().fg(self.theme.muted),
                );
            }
            Tag::Table(_) | Tag::TableRow => {
                self.finish_line();
                self.table_cell = 0;
            }
            Tag::TableHead => {
                self.finish_line();
                self.table_cell = 0;
                self.table_header = true;
            }
            Tag::TableCell => {
                if self.table_cell > 0 {
                    self.append(" │ ", Style::default().fg(self.theme.dim));
                }
                self.table_cell += 1;
            }
            Tag::Emphasis => {
                self.push_style(self.style.add_modifier(Modifier::ITALIC));
            }
            Tag::Strong => {
                self.push_style(self.style.add_modifier(Modifier::BOLD));
            }
            Tag::Strikethrough => {
                self.push_style(self.style.add_modifier(Modifier::CROSSED_OUT));
            }
            Tag::Link { .. } => {
                self.push_style(
                    self.style
                        .fg(self.theme.accent)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Image { dest_url, .. } => {
                self.finish_line();
                self.image = Some(PendingImage {
                    url: dest_url.into_string(),
                    alt: String::new(),
                });
            }
            Tag::DefinitionList => self.finish_line(),
            Tag::DefinitionListTitle => {
                self.finish_line();
                self.push_style(self.style.add_modifier(Modifier::BOLD));
            }
            Tag::DefinitionListDefinition => {
                self.finish_line();
                self.append("  ", self.style);
            }
            Tag::Superscript | Tag::Subscript => {
                self.push_style(self.style.fg(self.theme.muted));
            }
            Tag::HtmlBlock | Tag::MetadataBlock(_) => {}
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.finish_line();
                if self.item_depth == 0 {
                    self.blank_line();
                }
            }
            TagEnd::Heading(_) => {
                self.pop_style();
                self.finish_line();
                self.blank_line();
            }
            TagEnd::BlockQuote(_) => {
                self.finish_line();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                self.blank_line();
            }
            TagEnd::CodeBlock => {
                if let Some(block) = self.code.take() {
                    self.code_block(&block);
                }
                self.blank_line();
            }
            TagEnd::List(_) => {
                self.finish_line();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Item => {
                self.finish_line();
                self.item_depth = self.item_depth.saturating_sub(1);
            }
            TagEnd::FootnoteDefinition => {
                self.finish_line();
                self.blank_line();
            }
            TagEnd::TableHead => {
                self.finish_line();
                self.table_header = false;
            }
            TagEnd::Table => self.blank_line(),
            TagEnd::Image => {
                if let Some(image) = self.image.take() {
                    self.push_image(image.url, image.alt);
                }
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::DefinitionListTitle => self.pop_style(),
            TagEnd::DefinitionListDefinition | TagEnd::TableRow => {
                self.finish_line();
            }
            TagEnd::DefinitionList
            | TagEnd::TableCell
            | TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn code_block(&mut self, block: &CodeBlock) {
        // GitHub stores bodies with CRLF, which the parser splits mid-line.
        let text = block.text.replace('\r', "");
        let text = text.strip_suffix('\n').unwrap_or(&text);

        // A terminal draws a tab as nothing, so it would lose the indent.
        let expanded: Vec<String> = text
            .split('\n')
            .map(|line| clip_text_to_budget(line, usize::MAX, 0).0.into_owned())
            .collect();

        let is_diff = block.language == "diff";
        let colors = if is_diff {
            None
        } else {
            highlight_code(
                &expanded.join("\n"),
                &block.language,
                &self.theme.syntax,
            )
        };

        let lines = expanded
            .iter()
            .enumerate()
            .map(|(index, line)| {
                if is_diff {
                    return vec![Span::styled(
                        line.clone(),
                        Style::default().fg(self.diff_color(line)),
                    )];
                }

                let ranges =
                    colors.as_ref().and_then(|colors| colors.get(index));
                self.code_spans(line, ranges.map_or(&[][..], Vec::as_slice))
            })
            .collect();

        self.lines.push(Piece::Code {
            language: block.language.clone(),
            lines,
        });
    }

    fn diff_color(&self, line: &str) -> Color {
        match line.chars().next() {
            Some('+') => self.theme.success,
            Some('-') => self.theme.danger,
            Some('@') => self.theme.muted,
            _ => self.theme.code,
        }
    }

    fn code_spans(
        &self,
        line: &str,
        ranges: &[(Range<usize>, Color)],
    ) -> Vec<Span<'static>> {
        let plain = Style::default().fg(self.theme.code);
        let mut spans = Vec::new();
        let mut cursor = 0;

        for (range, color) in ranges {
            let Some(text) = line.get(range.clone()) else {
                continue;
            };
            if let Some(gap) = line.get(cursor..range.start) {
                push_span(&mut spans, gap, plain);
            }
            push_span(&mut spans, text, Style::default().fg(*color));
            cursor = range.end;
        }
        if let Some(rest) = line.get(cursor..) {
            push_span(&mut spans, rest, plain);
        }

        spans
    }

    /// Walks a chunk of raw HTML a tag at a time.
    fn html(&mut self, raw: &str) {
        let mut rest = raw;

        while !rest.is_empty() {
            if self.markup.in_comment {
                let Some(end) = rest.find("-->") else {
                    return;
                };
                rest = &rest[end + 3..];
                self.markup.in_comment = false;
                continue;
            }

            if let Some(after) = rest.strip_prefix("<!--") {
                rest = after;
                self.markup.in_comment = true;
                continue;
            }

            if rest.starts_with('<') {
                let end = rest.find('>').map_or(rest.len(), |end| end + 1);
                self.html_tag(&rest[..end]);
                rest = &rest[end..];
                continue;
            }

            let end = rest.find('<').unwrap_or(rest.len());
            self.html_text(&rest[..end]);
            rest = &rest[end..];
        }
    }

    fn html_tag(&mut self, tag: &str) {
        let lower = tag.to_ascii_lowercase();
        let is_closing = lower.starts_with("</");
        let name: String = lower
            .trim_start_matches(['<', '/'])
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();

        if self.markup.hidden_depth > 0 {
            match (name.as_str(), is_closing) {
                ("details", false) => {
                    self.markup.hidden_depth += 1;
                    self.markup.details_count += 1;
                }
                ("details", true) => {
                    self.markup.hidden_depth -= 1;
                    if self.markup.hidden_depth == 0 {
                        self.markup.details.pop();
                        self.markup.is_after_details = true;
                    }
                }
                _ => {}
            }
            return;
        }

        match (name.as_str(), is_closing) {
            ("details", false) => {
                self.finish_line();
                self.markup.is_after_details = false;

                let index = self.markup.details_count;
                self.markup.details_count += 1;
                let is_open =
                    has_flag(&lower, "open") != self.toggled.contains(&index);
                self.markup.details.push((index, is_open));
            }
            ("details", true) => {
                self.finish_line();
                self.markup.details.pop();
                self.markup.is_after_details = true;
            }
            ("summary", false) => {
                self.finish_line();
                self.markup.in_summary = true;
                let details = self.markup.details.last().copied();
                let marker = if details.is_some_and(|(_, is_open)| !is_open) {
                    "▸ "
                } else {
                    "▾ "
                };
                self.append(
                    marker,
                    Style::default()
                        .fg(self.theme.accent)
                        .add_modifier(Modifier::BOLD),
                );
                self.current.details = details.map(|(index, _)| index);
            }
            ("summary", true) => {
                self.markup.in_summary = false;
                self.finish_line();
                if self
                    .markup
                    .details
                    .last()
                    .is_some_and(|(_, is_open)| !is_open)
                {
                    self.markup.hidden_depth = 1;
                }
            }
            ("br", _) => self.finish_line(),
            ("img", false) => self.html_image(tag),
            _ => {}
        }
    }

    /// Attachments dropped into a comment often arrive as raw `<img>` tags,
    /// which become images. One without alt text is decoration, and one in a
    /// summary is part of a one-line label, so it reads as its alt text.
    fn html_image(&mut self, tag: &str) {
        let alt = attribute(tag, "alt").unwrap_or_default();
        if alt.trim().is_empty() {
            return;
        }

        if self.markup.in_summary {
            self.append_current(alt);
            return;
        }

        if let Some(url) = attribute(tag, "src") {
            self.push_image(url, alt);
        }
    }

    fn html_text(&mut self, text: &str) {
        if self.markup.hidden_depth > 0 {
            return;
        }

        let text = decode_entities(text);
        for (index, piece) in text.split('\n').enumerate() {
            if index > 0 {
                self.finish_line();
            }

            // A tag's own indentation is not text, and neither is the space
            // left after a dropped icon at the start of a line.
            let is_line_start = self
                .current
                .spans
                .last()
                .is_none_or(|span| span.content.ends_with(' '));
            let piece = if is_line_start {
                piece.trim_start()
            } else {
                piece
            };
            if !piece.trim().is_empty() {
                self.append_current(piece.to_string());
            }
        }
    }

    fn event(&mut self, event: Event<'_>) {
        let is_html = matches!(event, Event::Html(_) | Event::InlineHtml(_));
        if self.markup.hidden_depth > 0 && !is_html {
            return;
        }

        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) if self.code.is_some() => {
                if let Some(block) = &mut self.code {
                    block.text.push_str(&text);
                }
            }
            Event::Text(text) => {
                match image_link(&text).filter(|_| self.image.is_none()) {
                    Some(url) => self.push_image(url, String::new()),
                    None => self.append_current(text.into_string()),
                }
            }
            Event::Code(code) => self.append(
                code.into_string(),
                self.style.fg(self.theme.cyan).bg(self.theme.cursor),
            ),
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.append(math.into_string(), self.style.fg(self.theme.cyan));
            }
            Event::Html(html) | Event::InlineHtml(html) => self.html(&html),
            Event::FootnoteReference(label) => self.append(
                format!("[{}]", label.into_string()),
                self.style.fg(self.theme.accent),
            ),
            Event::SoftBreak => self.append_current(" "),
            Event::HardBreak => self.finish_line(),
            Event::Rule => {
                self.finish_line();
                self.append(
                    "─".repeat(12),
                    Style::default().fg(self.theme.dim),
                );
                self.finish_line();
            }
            Event::TaskListMarker(checked) => self.append(
                if checked { "☑ " } else { "☐ " },
                Style::default().fg(if checked {
                    self.theme.success
                } else {
                    self.theme.muted
                }),
            ),
        }
    }

    fn finish(mut self) -> Vec<Piece> {
        self.finish_line();
        while self.lines.last().is_some_and(|piece| !piece.is_content()) {
            self.lines.pop();
        }
        self.lines
    }
}

/// Text lines plus the images the comment referenced, in document order.
/// `toggled` names the `<details>` the reader has flipped from how they were
/// written.
pub fn render_blocks(
    body: &str,
    width: usize,
    theme: Theme,
    toggled: &[usize],
) -> Vec<Block> {
    if width == 0 {
        return Vec::new();
    }

    build(body, theme, toggled)
        .into_iter()
        .flat_map(|piece| match piece {
            Piece::Line(line) => {
                let details = line.details;
                wrap_line(line, width)
                    .into_iter()
                    .map(|line| match details {
                        Some(details) => Block::Summary { line, details },
                        None => Block::Text(line),
                    })
                    .collect()
            }
            Piece::Image { url, alt } => vec![Block::Image { url, alt }],
            Piece::Code { language, lines } => {
                code_rows(&language, lines, width, theme)
                    .into_iter()
                    .map(Block::Text)
                    .collect()
            }
        })
        .collect()
}

fn code_rows(
    language: &str,
    lines: Vec<Vec<Span<'static>>>,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    let background = Style::default().bg(theme.background);
    let budget = width.saturating_sub(2).max(1);
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();

    for spans in lines {
        let flat = Flattened::new(spans, false);
        for fragment in wrap::fragments(&flat.text, budget) {
            let range = fragment.start..fragment.end;
            let pad = " ".repeat(1 + fragment.indent);
            let mut row = vec![Span::styled(pad, background)];
            row.extend(
                flat.row(&range)
                    .into_iter()
                    .map(|span| span.patch_style(background)),
            );
            rows.push(row);
        }
    }

    let label_width = text_width(language);
    rows.into_iter()
        .enumerate()
        .map(|(index, mut row)| {
            let used: usize = row.iter().map(Span::width).sum();
            let has_label = index == 0
                && label_width > 0
                && used + label_width + 2 <= width;
            let label = if has_label { label_width + 1 } else { 0 };

            row.push(Span::styled(
                " ".repeat(width.saturating_sub(used + label)),
                background,
            ));
            if has_label {
                row.push(Span::styled(
                    format!("{language} "),
                    background.fg(theme.dim),
                ));
            }

            Line::from(row)
        })
        .collect()
}

/// Rendered text only; images degrade to a single labelled line.
pub fn render(body: &str, width: usize, theme: Theme) -> Vec<Line<'static>> {
    render_blocks(body, width, theme, &[])
        .into_iter()
        .flat_map(|block| match block {
            Block::Text(line) | Block::Summary { line, .. } => vec![line],
            Block::Image { url, alt } => {
                image_lines(&url, &alt, None, width, theme)
            }
        })
        .collect()
}

fn build(body: &str, theme: Theme, toggled: &[usize]) -> Vec<Piece> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut builder = Builder::new(theme, toggled);
    for event in Parser::new_ext(body, options) {
        builder.event(event);
    }
    builder.finish()
}

/// An image the caller will not draw, shown as its link. `reason` leads because
/// an attachment URL is a UUID that wraps away, and why it is missing should not.
pub fn image_lines(
    url: &str,
    alt: &str,
    reason: Option<&str>,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    let label = if alt.trim().is_empty() { url } else { alt };
    let mut spans = vec![Span::styled("▭ ", Style::default().fg(theme.muted))];

    if let Some(reason) = reason {
        spans.push(Span::styled(
            format!("{reason} · "),
            Style::default().fg(theme.muted),
        ));
    }
    spans.push(Span::styled(
        label.to_string(),
        Style::default().fg(theme.accent),
    ));

    wrap_line(
        StyledLine {
            spans,
            ..StyledLine::default()
        },
        width,
    )
}

/// GitHub renders an attachment URL pasted on its own as the image itself, and
/// that is how the web UI writes uploads into a comment body.
fn image_link(text: &str) -> Option<String> {
    const ATTACHMENTS: [&str; 3] = [
        "https://github.com/user-attachments/assets/",
        "https://user-images.githubusercontent.com/",
        "https://private-user-images.githubusercontent.com/",
    ];
    const EXTENSIONS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

    let url = text.trim();
    if url.is_empty()
        || url.contains(char::is_whitespace)
        || !url.starts_with("https://")
    {
        return None;
    }

    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let is_image = ATTACHMENTS.iter().any(|prefix| url.starts_with(prefix))
        || EXTENSIONS.iter().any(|extension| path.ends_with(extension));

    is_image.then(|| url.to_string())
}

/// Lowercasing is byte-length preserving for ASCII, so offsets found in the
/// lowered copy index the original safely.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let start =
        tag.to_ascii_lowercase().find(&format!("{name}="))? + name.len() + 1;
    let value = tag.get(start..)?;

    let quote = value.chars().next()?;
    if quote != '"' && quote != '\'' {
        return value.split_whitespace().next().map(str::to_string);
    }

    let value = &value[quote.len_utf8()..];
    Some(value[..value.find(quote)?].to_string())
}

/// One styled line as a single string, plus the style covering each byte range.
///
/// Wrapping needs to know where the text breaks, and the styles only have to
/// follow. Flattening first is what lets the break points come from
/// [`crate::text::wrap`] rather than a second folding algorithm living here.
struct Flattened {
    text: String,
    runs: Vec<(Range<usize>, Style)>,
    is_collapsing: bool,
}

impl Flattened {
    fn new(spans: Vec<Span<'static>>, is_collapsing: bool) -> Self {
        let mut flat = Self {
            text: String::new(),
            runs: Vec::new(),
            is_collapsing,
        };

        for span in spans {
            for character in span.content.chars() {
                // Prose keeps one space where it was written with several,
                // since that is the break the fold is allowed to take. A code
                // block keeps every column it came with.
                if is_collapsing && character.is_whitespace() {
                    if !flat.text.is_empty() && !flat.text.ends_with(' ') {
                        flat.push(' ', span.style);
                    }
                    continue;
                }

                flat.push(character, span.style);
            }
        }

        flat
    }

    fn push(&mut self, character: char, style: Style) {
        let start = self.text.len();
        self.text.push(character);

        match self.runs.last_mut() {
            Some((range, last)) if *last == style => {
                range.end = self.text.len();
            }
            _ => self.runs.push((start..self.text.len(), style)),
        }
    }

    /// The spans of one folded row. Prose drops the space the break consumed;
    /// a code block keeps its trailing columns.
    fn row(&self, range: &Range<usize>) -> Vec<Span<'static>> {
        let end = if self.is_collapsing {
            range.start + self.text[range.clone()].trim_end().len()
        } else {
            range.end
        };

        let mut spans = Vec::new();
        for (run, style) in &self.runs {
            let start = run.start.max(range.start);
            let stop = run.end.min(end);
            if start < stop {
                push_span(&mut spans, &self.text[start..stop], *style);
            }
        }

        spans
    }
}

fn wrap_line(line: StyledLine, width: usize) -> Vec<Line<'static>> {
    if line.spans.is_empty() {
        return vec![Line::default()];
    }

    let flat = Flattened::new(line.spans, !line.preserve_whitespace);
    if flat.text.is_empty() {
        return Vec::new();
    }

    if !line.preserve_whitespace {
        return wrap::folds(&flat.text, width)
            .iter()
            .map(|range| Line::from(flat.row(range)))
            .collect();
    }

    wrap::fragments(&flat.text, width)
        .into_iter()
        .map(|fragment| {
            let mut row = Vec::new();
            if fragment.indent > 0 {
                row.push(Span::raw(" ".repeat(fragment.indent)));
            }
            row.extend(flat.row(&(fragment.start..fragment.end)));
            Line::from(row)
        })
        .collect()
}

fn push_span(
    spans: &mut Vec<Span<'static>>,
    text: impl Into<String>,
    style: Style,
) {
    let text = text.into();
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut().filter(|span| span.style == style) {
        last.content.to_mut().push_str(&text);
    } else {
        spans.push(Span::styled(text, style));
    }
}

fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// Whether a lowercased tag carries a bare attribute such as `open`.
fn has_flag(tag: &str, name: &str) -> bool {
    tag.trim_start_matches('<')
        .trim_end_matches(['>', '/'])
        .split_whitespace()
        .skip(1)
        .any(|word| word == name || word.starts_with(&format!("{name}=")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered_text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn rows(body: &str, width: usize) -> Vec<String> {
        render(body, width, Theme::dark())
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn prose_folds_on_spaces_and_carries_its_styles_over() {
        assert_eq!(
            rows("the **quick brown** fox jumps", 12),
            ["the quick", "brown fox", "jumps"],
            "the space the break consumed does not trail the row"
        );

        // The emphasis has to survive the break it straddles.
        let line = &render("the **quick brown** fox", 12, Theme::dark())[0];
        let bold: String = line
            .spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::BOLD))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(bold, "quick");
    }

    /// A fenced block is laid out by column, so its indentation is structure
    /// rather than whitespace to collapse.
    #[test]
    fn a_code_block_keeps_the_columns_it_was_written_with() {
        let body = "```rust
fn main() {
    let x = 1;
}
```";

        assert_eq!(
            rows(body, 20),
            [
                " fn main() {   rust ",
                "     let x = 1;     ",
                " }                  ",
            ]
        );
    }

    #[test]
    fn a_wrapped_code_row_keeps_the_block_background() {
        let lines = render("```\nabcdefghij\n```", 8, Theme::dark());

        assert_eq!(rendered_text(&lines), " abcdef \n ghij   ");
        assert!(
            lines.iter().flat_map(|line| &line.spans).all(|span| {
                span.style.bg == Some(Theme::dark().background)
            })
        );
    }

    #[test]
    fn code_blocks_are_highlighted_by_their_language() {
        let lines = render("```rust\nfn main() {}\n```", 40, Theme::dark());
        let colors: std::collections::HashSet<_> = lines[0]
            .spans
            .iter()
            .filter(|span| !span.content.trim().is_empty())
            .map(|span| span.style.fg)
            .collect();

        assert!(colors.len() > 1, "{:?}", lines[0]);
    }

    #[test]
    fn crlf_code_blocks_keep_one_row_per_line() {
        assert_eq!(
            rows("```\r\na\r\n\r\nb\r\n```", 6),
            [" a    ", "      ", " b    "]
        );
    }

    #[test]
    fn hides_markdown_delimiters_and_preserves_semantics() {
        let lines = render(
            "_Minor_ and **important** with `code` and ~~obsolete~~",
            80,
            Theme::dark(),
        );
        assert_eq!(
            rendered_text(&lines),
            "Minor and important with code and obsolete"
        );

        let spans: Vec<&Span<'_>> =
            lines.iter().flat_map(|line| &line.spans).collect();
        assert!(spans.iter().any(|span| {
            span.content.contains("Minor")
                && span.style.add_modifier.contains(Modifier::ITALIC)
        }));
        assert!(spans.iter().any(|span| {
            span.content.contains("important")
                && span.style.add_modifier.contains(Modifier::BOLD)
        }));
        assert!(spans.iter().any(|span| {
            span.content.contains("obsolete")
                && span.style.add_modifier.contains(Modifier::CROSSED_OUT)
        }));
    }

    #[test]
    fn renders_gfm_details_tasks_and_diff_blocks() {
        let markdown = r"<details open>
<summary>Proposed fix</summary>

- [x] handled

```diff
-old
+new
```
</details>";
        let lines = render(markdown, 80, Theme::dark());
        let text = rendered_text(&lines);

        assert!(text.contains("▾ Proposed fix"));
        assert!(text.contains("• ☑ handled"));
        assert!(text.contains(" -old"));
        assert!(text.contains(" +new"));
    }

    #[test]
    fn toggled_details_flip_and_keep_their_numbers() {
        let markdown = "<details>\n<summary>Prompt</summary>\n\nbody\n\n\
            <details>\n<summary>Nested</summary>\n\nnested\n\n</details>\n\
            </details>\n<details open>\n<summary>Last</summary>\n\nshown\n\n\
            </details>";

        let summaries = |toggled: &[usize]| -> Vec<(String, usize)> {
            render_blocks(markdown, 80, Theme::dark(), toggled)
                .into_iter()
                .filter_map(|block| match block {
                    Block::Summary { line, details } => {
                        Some((rendered_text(&[line]), details))
                    }
                    _ => None,
                })
                .collect()
        };

        assert_eq!(
            summaries(&[]),
            [("▸ Prompt".into(), 0), ("▾ Last".into(), 2)]
        );
        assert_eq!(
            summaries(&[0, 2]),
            [
                ("▾ Prompt".into(), 0),
                ("▸ Nested".into(), 1),
                ("▸ Last".into(), 2)
            ]
        );
    }

    #[test]
    fn code_blocks_expand_tabs() {
        let lines =
            render("```go\nfunc f() {\n\treturn\n}\n```", 80, Theme::dark());

        assert!(rendered_text(&lines).contains("     return"));
    }

    /// Review bots lean on markup GitHub hides: comments, closed details, and
    /// icons beside text. What is left is what the web page shows.
    #[test]
    fn keeps_closed_details_icons_and_comments_out_of_the_text() {
        let markdown = r#"<!-- generated -->

**<picture><img src="https://x.dev/amber.svg" height="16" alt=""></picture> Minor** · Quick win

The finding.

<details>
<summary><img src="https://x.dev/bot.svg" height="16" alt=""> Prompt to fix</summary>
<dl><dd>

```
hidden prompt
```

<details>
<summary>Nested</summary>
nested body
</details>
</dd></dl>
</details>
<details>
<summary><img src="https://x.dev/minor.svg" height="16" alt="Minor"> 1</summary>
hidden list
</details>

✅ Addressed
<!-- multi
line -->"#;

        assert_eq!(
            rows(markdown, 80),
            [
                "Minor · Quick win",
                "",
                "The finding.",
                "",
                "▸ Prompt to fix",
                "▸ Minor 1",
                "",
                "✅ Addressed",
            ]
        );
    }

    #[test]
    fn lifts_markdown_and_html_images_out_of_the_text() {
        let markdown = "Before\n\n![the fix](https://example.com/a.png)\n\nAfter\n\n\
             <img width=\"600\" alt=\"raw tag\" src='https://example.com/b.png' />";
        let blocks = render_blocks(markdown, 40, Theme::dark(), &[]);

        let images: Vec<(&str, &str)> = blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image { url, alt } => Some((url.as_str(), alt.as_str())),
                Block::Text(_) | Block::Summary { .. } => None,
            })
            .collect();
        assert_eq!(
            images,
            vec![
                ("https://example.com/a.png", "the fix"),
                ("https://example.com/b.png", "raw tag"),
            ]
        );
        // Callers that cannot draw images still see the surrounding prose.
        let text = rendered_text(&render(markdown, 40, Theme::dark()));
        assert!(text.contains("Before"));
        assert!(text.contains("▭ the fix"));
        assert!(text.contains("After"));
    }

    #[test]
    fn treats_a_bare_attachment_url_as_the_image_it_renders_to() {
        let urls = |body: &str| -> Vec<String> {
            render_blocks(body, 40, Theme::dark(), &[])
                .into_iter()
                .filter_map(|block| match block {
                    Block::Image { url, .. } => Some(url),
                    Block::Text(_) | Block::Summary { .. } => None,
                })
                .collect()
        };

        let body = "this pattern is really weird to me.\n\n\
             https://github.com/user-attachments/assets/a9f8c825-a13f-4760-ae7b-6402471435aa";
        assert_eq!(
            urls(body),
            vec![
                "https://github.com/user-attachments/assets/a9f8c825-a13f-4760-ae7b-6402471435aa"
                    .to_string()
            ]
        );

        assert_eq!(
            urls("look at https://example.com/shot.png inline"),
            Vec::<String>::new(),
            "a URL mixed into a sentence stays prose"
        );
        assert_eq!(
            urls("https://example.com/pull/9000"),
            Vec::<String>::new(),
            "an ordinary link is not an image"
        );
        assert_eq!(
            urls("https://example.com/a.PNG?raw=1"),
            vec!["https://example.com/a.PNG?raw=1".to_string()]
        );
    }
}
