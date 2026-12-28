//! Rendered diffs and their soft-wrapping.

use ratatui::buffer::CellWidth;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

/// A rendered diff, along with where its lines wrap.
pub struct Diff {
    lines: Vec<Line<'static>>,
    rows: Vec<Row>,
}

/// A position in a line: a span and a byte offset into it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Pos {
    span: usize,
    byte: usize,
}

/// A screen row: the part of a line between `start` and `end`.
#[derive(Debug, Clone, Copy)]
struct Row {
    line: usize,
    start: Pos,
    end: Pos,
    indent: usize,
}

impl Diff {
    pub fn new(lines: Vec<Line<'static>>, width: u16) -> Self {
        let mut rows = Vec::with_capacity(lines.len());
        for (index, line) in lines.iter().enumerate() {
            wrap_line(index, line, usize::from(width), &mut rows);
        }
        Self { lines, rows }
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// How many screen rows the diff takes.
    pub fn row_count(&self, wrap: bool) -> usize {
        if wrap {
            self.rows.len()
        } else {
            self.lines.len()
        }
    }

    /// The line shown in a screen row.
    pub fn line_at(&self, row: usize, wrap: bool) -> usize {
        if wrap {
            self.rows.get(row).map_or(0, |row| row.line)
        } else {
            row
        }
    }

    /// The first screen row of a line.
    pub fn row_of(&self, line: usize, wrap: bool) -> usize {
        if wrap {
            self.rows.partition_point(|row| row.line < line)
        } else {
            line
        }
    }

    /// The contents of up to `height` screen rows, starting at row `start`.
    pub fn visible(&self, start: usize, height: usize, wrap: bool) -> Vec<Line<'_>> {
        if wrap {
            let rows = self.rows.iter().skip(start).take(height);
            rows.map(|row| row.render(&self.lines[row.line])).collect()
        } else {
            let lines = self.lines.iter().skip(start).take(height);
            lines.cloned().collect()
        }
    }
}

impl Row {
    fn render<'a>(&self, line: &'a Line) -> Line<'a> {
        let mut spans = Vec::new();
        if self.indent > 0 {
            spans.push(Span::raw(" ".repeat(self.indent)));
        }
        let covered = line.spans.iter().enumerate().take(self.end.span + 1);
        for (index, span) in covered.skip(self.start.span) {
            let mut text = &span.content[..];
            if index == self.end.span {
                text = &text[..self.end.byte];
            }
            if index == self.start.span {
                text = &text[self.start.byte..];
            }
            if !text.is_empty() {
                spans.push(Span::styled(text, span.style));
            }
        }
        Line::from(spans).style(line.style)
    }
}

/// Splits a line into rows of at most `width` cells, between words if possible.
/// No text is dropped, not even spaces, since they can be what changed.
fn wrap_line(index: usize, line: &Line, width: usize, rows: &mut Vec<Row>) {
    let mut row = Row {
        line: index,
        start: Pos::default(),
        end: Pos {
            span: line.spans.len(),
            byte: 0,
        },
        indent: 0,
    };
    // Text never takes more cells than bytes, so most lines are done here.
    if line.spans.iter().map(|s| s.content.len()).sum::<usize>() <= width {
        rows.push(row);
        return;
    }

    let mut indent = gutter_width(line);
    if indent * 2 > width {
        indent = 0;
    }
    // Cells used in the current row, including the indent.
    let mut used = 0;
    // Where the last word of the current row starts, and in which column.
    let mut word = None;
    let mut after_space = false;
    let mut seen_text = false;
    for (span_index, span) in line.spans.iter().enumerate() {
        for (byte, grapheme) in span.content.grapheme_indices(true) {
            // ratatui doesn't draw control characters.
            if grapheme.contains(char::is_control) {
                continue;
            }
            let pos = Pos {
                span: span_index,
                byte,
            };
            let is_space = grapheme == " ";
            // Breaking before the first word would only leave an empty row.
            if after_space && !is_space && seen_text {
                word = Some((pos, used));
            }
            let cells = usize::from(grapheme.cell_width());
            while used + cells > width && used > row.indent {
                let (end, column) = word.take().unwrap_or((pos, used));
                rows.push(Row { end, ..row });
                row.start = end;
                row.indent = indent;
                used = indent + used - column;
            }
            seen_text |= !is_space && used >= indent;
            used += cells;
            after_space = is_space;
        }
    }
    rows.push(row);
}

/// The width of what precedes the text in a diff line: the line numbers in jj's
/// own format (`   1    2: text`), the `+`, `-` or space in the Git format.
fn gutter_width(line: &Line) -> usize {
    /// Two line numbers of at least four digits, and a space in between.
    const MIN_LINE_NUMBERS: usize = 9;

    let mut chars = line.spans.iter().flat_map(|s| s.content.chars()).peekable();
    let is_git = matches!(chars.peek(), Some('+' | '-' | ' '));
    let mut numbers = 0;
    while chars.next_if(|c| *c == ' ' || c.is_ascii_digit()).is_some() {
        numbers += 1;
    }
    if numbers >= MIN_LINE_NUMBERS && chars.next() == Some(':') && chars.next() == Some(' ') {
        numbers + 2
    } else {
        usize::from(is_git)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Style, Stylize};

    use super::*;

    fn wrap(line: impl Into<Line<'static>>, width: u16) -> Vec<String> {
        let diff = Diff::new(vec![line.into()], width);
        let rows = diff.visible(0, usize::MAX, true);
        rows.iter().map(|row| row.to_string()).collect()
    }

    #[test]
    fn short_lines_are_kept() {
        assert_eq!(wrap("", 5), [""]);
        assert_eq!(wrap("a b c", 5), ["a b c"]);
        assert_eq!(wrap("äöüäö", 5), ["äöüäö"]);
    }

    #[test]
    fn breaks_between_words_and_keeps_spaces() {
        assert_eq!(wrap("one two three", 8), ["one two ", "three"]);
        assert_eq!(wrap("one two three", 7), ["one ", "two ", "three"]);
        assert_eq!(wrap("ab          cd", 6), ["ab    ", "      ", "cd"]);
    }

    #[test]
    fn splits_words_longer_than_a_row() {
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a bcdefghij", 4), ["a ", "bcde", "fghi", "j"]);
        assert_eq!(wrap("a", 0), ["a"]);
    }

    #[test]
    fn indents_past_the_gutter() {
        assert_eq!(
            wrap("   1    2: one two three", 22),
            ["   1    2: one two ", "           three"]
        );
        assert_eq!(
            wrap("        12345: abcdefghijklmnop", 30),
            ["        12345: abcdefghijklmno", "               p"]
        );
        assert_eq!(wrap("+one two", 5), ["+one ", " two"]);
        // Too narrow to spend half of it on the indent.
        assert_eq!(wrap("   1    2: one two", 15), ["   1    2: one ", "two"]);
    }

    #[test]
    fn does_not_break_before_the_first_word() {
        assert_eq!(
            wrap("   1    2:   abcdefghijklmnop", 23),
            ["   1    2:   abcdefghij", "           klmnop"]
        );
    }

    #[test]
    fn wide_graphemes_are_not_split() {
        assert_eq!(wrap("日本語日本", 5), ["日本", "語日", "本"]);
        assert_eq!(wrap("a👨‍👩‍👧‍👦👨‍👩‍👧‍👦b", 4), ["a👨‍👩‍👧‍👦", "👨‍👩‍👧‍👦b"]);
    }

    #[test]
    fn keeps_styles_across_breaks() {
        let line = Line::from(vec!["one ".red(), "two three".green()]);
        let diff = Diff::new(vec![line], 8);
        assert_eq!(
            diff.visible(0, 9, true),
            [
                Line::from(vec!["one ".red(), "two ".green()]),
                Line::from(vec![Span::styled("three", Style::new().green())]),
            ]
        );
    }

    #[test]
    fn maps_between_rows_and_lines() {
        let lines = ["a", "one two three", "b"].map(Line::raw).to_vec();
        let diff = Diff::new(lines, 5);
        assert_eq!(diff.line_count(), 3);
        assert_eq!(diff.row_count(true), 5);
        assert_eq!(diff.row_count(false), 3);
        assert_eq!(
            [0, 1, 3, 4].map(|row| diff.line_at(row, true)),
            [0, 1, 1, 2]
        );
        assert_eq!([0, 1, 2].map(|line| diff.row_of(line, true)), [0, 1, 4]);
        assert_eq!(diff.visible(3, 2, true).len(), 2);
    }
}
