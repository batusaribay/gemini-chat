use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    Bold,
    Italic,
    Code,
    Heading,
    Dim,
    Link,
    Quote,
}

pub struct Span {
    pub text: String,
    pub style: Style,
}

pub type Line = Vec<Span>;

/// Renders markdown into styled lines. Both frontends consume this so the REPL
/// and the TUI can never disagree about what a document says.
pub fn parse(markdown: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = vec![Vec::new()];
    let mut stack: Vec<Style> = Vec::new();
    let mut link_url: Option<String> = None;
    let active = |stack: &Vec<Style>| -> Style {
        stack
            .iter()
            .rev()
            .copied()
            .find(|style| *style != Style::Plain)
            .unwrap_or(Style::Plain)
    };

    for event in Parser::new_ext(markdown, Options::empty()) {
        match event {
            Event::Start(tag) => {
                let style = match tag {
                    Tag::Strong => Some(Style::Bold),
                    Tag::Emphasis => Some(Style::Italic),
                    Tag::Heading { .. } => Some(Style::Heading),
                    Tag::CodeBlock(_) => Some(Style::Code),
                    Tag::BlockQuote(_) => Some(Style::Quote),
                    Tag::Link { dest_url, .. } => {
                        link_url = Some(dest_url.to_string());
                        Some(Style::Link)
                    }
                    Tag::Item => {
                        push_text(&mut lines, &mut stack, "- ", Style::Plain);
                        None
                    }
                    _ => None,
                };
                if let Some(style) = style {
                    stack.push(style);
                }
            }
            Event::End(tag) => {
                if matches!(
                    tag,
                    TagEnd::Strong
                        | TagEnd::Emphasis
                        | TagEnd::Heading(_)
                        | TagEnd::CodeBlock
                        | TagEnd::BlockQuote(_)
                        | TagEnd::Link
                ) {
                    stack.pop();
                }
                if matches!(tag, TagEnd::Link) {
                    if let Some(url) = link_url.take() {
                        if !url.is_empty() {
                            push_text(&mut lines, &mut stack, &format!(" ({url})"), Style::Dim);
                        }
                    }
                }
                // Blocks end at different events; without this, list items and
                // paragraphs run together on one line.
                if matches!(
                    tag,
                    TagEnd::Item
                        | TagEnd::Paragraph
                        | TagEnd::Heading(_)
                        | TagEnd::CodeBlock
                        | TagEnd::BlockQuote(_)
                ) {
                    lines.push(Vec::new());
                }
            }
            Event::Text(text) => {
                let style = active(&stack);
                push_text(&mut lines, &mut stack, &text, style);
            }
            Event::Code(code) => push_text(&mut lines, &mut stack, &code, Style::Code),
            Event::SoftBreak | Event::HardBreak => lines.push(Vec::new()),
            Event::Rule => push_text(&mut lines, &mut stack, "───", Style::Dim),
            _ => {}
        }
    }

    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn push_text(lines: &mut Vec<Line>, stack: &mut Vec<Style>, text: &str, style: Style) {
    for (index, part) in text.split('\n').enumerate() {
        if index > 0 {
            lines.push(Vec::new());
        }
        if part.is_empty() {
            continue;
        }
        let prefix = match style {
            Style::Quote => "│ ",
            Style::Code => "  ",
            _ => "",
        };
        let line = lines.last_mut().expect("at least one line");
        if line.is_empty() && !prefix.is_empty() {
            line.push(Span {
                text: prefix.to_string(),
                style,
            });
        }
        line.push(Span {
            text: part.to_string(),
            style,
        });
    }
    let _ = stack;
}

pub fn ansi(markdown: &str) -> String {
    let mut out = String::new();
    for line in parse(markdown) {
        for span in line {
            if span.style == Style::Plain {
                out.push_str(&span.text);
                continue;
            }
            out.push_str(code(span.style));
            out.push_str(&span.text);
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

pub fn code(style: Style) -> &'static str {
    match style {
        Style::Plain => "",
        Style::Bold | Style::Heading => "\x1b[1m",
        Style::Italic => "\x1b[3m",
        Style::Code | Style::Dim | Style::Quote => "\x1b[2m",
        Style::Link => "\x1b[34m",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_and_code_are_parsed() {
        let lines = parse("a **b** and `c`");
        let styles: Vec<Style> = lines[0].iter().map(|span| span.style).collect();
        assert!(styles.contains(&Style::Bold));
        assert!(styles.contains(&Style::Code));
    }

    #[test]
    fn code_block_gets_indent() {
        let lines = parse("```\nlet x = 1;\n```");
        assert_eq!(lines[0][0].text, "  ");
        assert_eq!(lines[0][1].text, "let x = 1;");
    }

    #[test]
    fn list_items_get_their_own_lines() {
        let lines = parse("- one\n- two");
        let text: Vec<String> = lines
            .iter()
            .map(|line| line.iter().map(|span| span.text.as_str()).collect())
            .collect();
        assert_eq!(text[0], "- one");
        assert_eq!(text[1], "- two");
    }

    #[test]
    fn paragraphs_get_their_own_lines() {
        let lines = parse("first\n\nsecond");
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn ansi_has_no_trailing_blank_line() {
        assert!(!ansi("# hi").ends_with('\n'));
    }
}
