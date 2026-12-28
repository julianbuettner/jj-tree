use std::collections::HashMap;
use std::sync::mpsc::Sender;

use ansi_to_tui::IntoText;
use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, List, ListItem, ListState, Paragraph, Wrap};

use crate::jj::{self, DiffSpec, Scope, Status};
use crate::tree::{NodeKind, ROOT, Tree};
use crate::wrap::Diff;

pub type DiffResult = Result<Diff, String>;

/// A request for the diff worker. `generation` changes on refresh so that
/// results computed before it are discarded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffKey {
    pub generation: u64,
    pub scope: Scope,
    pub width: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Tree,
    Preview,
}

pub struct App {
    spec: DiffSpec,
    header: Vec<Line<'static>>,
    tree: Tree,
    rows: Vec<usize>,
    /// Selected node index into `tree.nodes`.
    selected: usize,
    list_state: ListState,
    focus: Focus,
    pending: Option<char>,
    count: Option<usize>,
    generation: u64,
    cache: HashMap<DiffKey, DiffResult>,
    requested: Option<DiffKey>,
    requests: Sender<DiffKey>,
    /// Whether long lines wrap in the preview.
    wrap: bool,
    /// The first visible screen row, so it depends on `wrap`.
    preview_scroll: usize,
    preview_hscroll: u16,
    preview_max_scroll: usize,
    tree_area: Rect,
    preview_area: Rect,
    error: Option<String>,
    pub quit: bool,
}

/// Converts colored jj output into ratatui lines.
pub fn to_lines(mut bytes: Vec<u8>) -> Vec<Line<'static>> {
    if bytes.contains(&b'\t') {
        bytes = bytes
            .into_iter()
            .flat_map(|b| if b == b'\t' { vec![b' '; 4] } else { vec![b] })
            .collect();
    }
    match bytes.into_text() {
        Ok(text) => text.lines,
        Err(_) => String::from_utf8_lossy(&bytes)
            .lines()
            .map(|l| Line::raw(l.to_string()))
            .collect(),
    }
}

fn header_lines(spec: &DiffSpec) -> Vec<Line<'static>> {
    const MAX: usize = 3;
    let mut lines = Vec::new();
    for (prefix, bytes) in jj::header(spec) {
        let mut commits = to_lines(bytes);
        let more = commits.len().saturating_sub(MAX);
        commits.truncate(MAX);
        for mut line in commits {
            line.spans.insert(0, Span::raw(prefix.clone()).dark_gray());
            lines.push(line);
        }
        if more > 0 {
            lines.push(Line::raw(format!("… and {more} more")).dark_gray());
        }
    }
    lines
}

impl App {
    pub fn new(spec: DiffSpec, requests: Sender<DiffKey>) -> Result<Self> {
        let tree = Tree::new(jj::changed_files(&spec)?);
        let mut app = Self {
            header: header_lines(&spec),
            spec,
            rows: tree.visible(),
            tree,
            selected: ROOT,
            list_state: ListState::default(),
            focus: Focus::Tree,
            pending: None,
            count: None,
            generation: 0,
            cache: HashMap::new(),
            requested: None,
            requests,
            wrap: true,
            preview_scroll: 0,
            preview_hscroll: 0,
            preview_max_scroll: 0,
            tree_area: Rect::default(),
            preview_area: Rect::default(),
            error: None,
            quit: false,
        };
        // Start on the first file rather than the root.
        if let Some(&first) = app.rows.iter().find(|&&n| !app.tree.nodes[n].is_dir()) {
            app.select_node(first);
        }
        app.sync_list_state();
        Ok(app)
    }

    /// Re-snapshots the working copy and reloads everything, keeping the
    /// selection and collapsed directories where possible.
    fn refresh(&mut self) {
        let changes = match jj::changed_files(&self.spec) {
            Ok(changes) => changes,
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                return;
            }
        };
        let collapsed = self.tree.collapsed_paths();
        let selected_path = self.tree.nodes[self.selected].path.clone();
        self.tree = Tree::new(changes);
        self.tree.collapse_paths(&collapsed);
        self.header = header_lines(&self.spec);
        self.generation += 1;
        self.cache.clear();
        self.requested = None;
        self.error = None;
        self.selected = self.tree.find(&selected_path).unwrap_or(ROOT);
        self.rebuild_rows();
    }

    pub fn on_diff(&mut self, key: DiffKey, result: DiffResult) {
        if key.generation == self.generation {
            self.cache.insert(key, result);
        }
    }

    fn current_key(&self) -> DiffKey {
        DiffKey {
            generation: self.generation,
            scope: self.tree.nodes[self.selected].scope(),
            width: self.preview_area.width.saturating_sub(2),
        }
    }

    /// Asks the worker for the selected diff unless it is cached or pending.
    pub fn request_preview(&mut self) {
        let key = self.current_key();
        if self.cache.contains_key(&key) || self.requested.as_ref() == Some(&key) {
            return;
        }
        self.requested = Some(key.clone());
        let _ = self.requests.send(key);
    }

    // --- Selection ------------------------------------------------------

    fn rebuild_rows(&mut self) {
        self.rows = self.tree.visible();
        // The selected node may have been hidden by collapsing an ancestor.
        while !self.rows.contains(&self.selected) {
            self.selected = self.tree.nodes[self.selected].parent.unwrap_or(ROOT);
        }
        self.sync_list_state();
    }

    fn sync_list_state(&mut self) {
        let row = self.rows.iter().position(|&n| n == self.selected);
        self.list_state.select(row);
    }

    fn select_node(&mut self, node: usize) {
        if node != self.selected {
            self.selected = node;
            self.preview_scroll = 0;
            self.preview_hscroll = 0;
        }
        self.sync_list_state();
    }

    fn select_row(&mut self, row: usize) {
        let row = row.min(self.rows.len() - 1);
        self.select_node(self.rows[row]);
    }

    fn selected_row(&self) -> usize {
        self.list_state.selected().unwrap_or(0)
    }

    fn move_by(&mut self, delta: isize) {
        let row = self.selected_row().saturating_add_signed(delta);
        self.select_row(row);
    }

    fn tree_height(&self) -> usize {
        usize::from(self.tree_area.height.saturating_sub(2)).max(1)
    }

    fn preview_height(&self) -> usize {
        usize::from(self.preview_area.height.saturating_sub(2)).max(1)
    }

    fn set_expanded(&mut self, node: usize, expanded: bool) {
        self.tree.set_expanded(node, expanded);
        self.rebuild_rows();
    }

    /// The directory a fold command acts on: the selection itself if it is an
    /// expanded dir, otherwise its parent (like vim's enclosing fold).
    fn enclosing_dir(&self) -> usize {
        let node = &self.tree.nodes[self.selected];
        if node.is_dir() && self.tree.is_expanded(self.selected) {
            self.selected
        } else {
            node.parent.unwrap_or(ROOT)
        }
    }

    fn close_fold(&mut self) {
        let dir = self.enclosing_dir();
        self.select_node(dir);
        self.set_expanded(dir, false);
    }

    // --- Preview scrolling ------------------------------------------------

    fn scroll_preview(&mut self, delta: isize) {
        self.preview_scroll = self
            .preview_scroll
            .min(self.preview_max_scroll)
            .saturating_add_signed(delta)
            .min(self.preview_max_scroll);
    }

    fn scroll_preview_horizontal(&mut self, delta: i16) {
        // Wrapped lines have nothing to scroll to.
        if !self.wrap {
            self.preview_hscroll = self.preview_hscroll.saturating_add_signed(delta);
        }
    }

    /// Turns wrapping on or off, keeping the topmost line in place.
    fn toggle_wrap(&mut self) {
        let height = self.preview_height();
        if let Some(Ok(diff)) = self.cache.get(&self.current_key()) {
            let line = diff.line_at(self.preview_scroll, self.wrap);
            self.preview_scroll = diff.row_of(line, !self.wrap);
            self.preview_max_scroll = diff.row_count(!self.wrap).saturating_sub(height);
        }
        self.wrap = !self.wrap;
        self.preview_hscroll = 0;
    }

    // --- Input ------------------------------------------------------------

    pub fn on_event(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.on_key(key),
            Event::Mouse(mouse) => self.on_mouse(mouse),
            _ => {}
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }

        if let Some(pending) = self.pending.take() {
            let count = self.count.take();
            self.on_sequence(pending, key.code, count);
            return;
        }

        if let KeyCode::Char(digit @ '0'..='9') = key.code
            && !ctrl
            && (digit != '0' || self.count.is_some())
        {
            let digit = digit.to_digit(10).unwrap() as usize;
            self.count = Some(
                self.count
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
            return;
        }

        let count = self.count.take();
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char(c @ ('g' | 'z')) if !ctrl => {
                self.pending = Some(c);
                self.count = count;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Tree => Focus::Preview,
                    Focus::Preview => Focus::Tree,
                };
            }
            KeyCode::Char('r') if !ctrl => self.refresh(),
            KeyCode::Char('w') if !ctrl => self.toggle_wrap(),
            _ => match self.focus {
                Focus::Tree => self.on_tree_key(key.code, ctrl, count),
                Focus::Preview => self.on_preview_key(key.code, ctrl, count),
            },
        }
    }

    /// Two-key sequences: `gg` and the vim fold commands `za`, `zo`, `zc`,
    /// `zR` and `zM`.
    fn on_sequence(&mut self, first: char, code: KeyCode, count: Option<usize>) {
        let KeyCode::Char(second) = code else { return };
        match (first, second, self.focus) {
            ('g', 'g', Focus::Tree) => self.select_row(count.map_or(0, |c| c.saturating_sub(1))),
            ('g', 'g', Focus::Preview) => self.preview_scroll = 0,
            ('z', 'a', Focus::Tree) => {
                if self.tree.nodes[self.selected].is_dir() {
                    let expanded = self.tree.is_expanded(self.selected);
                    self.set_expanded(self.selected, !expanded);
                } else {
                    self.close_fold();
                }
            }
            ('z', 'o', Focus::Tree) => self.set_expanded(self.selected, true),
            ('z', 'c', Focus::Tree) => self.close_fold(),
            ('z', 'R', Focus::Tree) => {
                self.tree.set_all_expanded(true);
                self.rebuild_rows();
            }
            ('z', 'M', Focus::Tree) => {
                self.tree.set_all_expanded(false);
                self.rebuild_rows();
            }
            _ => {}
        }
    }

    fn on_tree_key(&mut self, code: KeyCode, ctrl: bool, count: Option<usize>) {
        let n = count.unwrap_or(1) as isize;
        let half = (self.tree_height() / 2).max(1) as isize;
        let page = self.tree_height() as isize;
        let node = &self.tree.nodes[self.selected];
        let is_dir = node.is_dir();
        let parent = node.parent;
        match code {
            KeyCode::Char('j') | KeyCode::Down if !ctrl => self.move_by(n),
            KeyCode::Char('k') | KeyCode::Up if !ctrl => self.move_by(-n),
            KeyCode::Char('d') if ctrl => self.move_by(half),
            KeyCode::Char('u') if ctrl => self.move_by(-half),
            KeyCode::Char('f') if ctrl => self.move_by(page),
            KeyCode::Char('b') if ctrl => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::Char('e') if ctrl => self.scroll_preview(n),
            KeyCode::Char('y') if ctrl => self.scroll_preview(-n),
            KeyCode::Char('G') => {
                self.select_row(count.map_or(usize::MAX, |c| c.saturating_sub(1)))
            }
            KeyCode::Home => self.select_row(0),
            KeyCode::End => self.select_row(usize::MAX),
            KeyCode::Char('H') => self.select_row(self.list_state.offset()),
            KeyCode::Char('M') => {
                let visible = self
                    .tree_height()
                    .min(self.rows.len() - self.list_state.offset());
                self.select_row(self.list_state.offset() + visible.saturating_sub(1) / 2);
            }
            KeyCode::Char('L') => {
                self.select_row(self.list_state.offset() + self.tree_height() - 1);
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if is_dir && self.tree.is_expanded(self.selected) {
                    self.set_expanded(self.selected, false);
                } else if let Some(parent) = parent {
                    self.select_node(parent);
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if !is_dir {
                    self.focus = Focus::Preview;
                } else if !self.tree.is_expanded(self.selected) {
                    self.set_expanded(self.selected, true);
                } else if let Some(child) = self.tree.first_child(self.selected) {
                    self.select_node(child);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if is_dir {
                    let expanded = self.tree.is_expanded(self.selected);
                    self.set_expanded(self.selected, !expanded);
                } else {
                    self.focus = Focus::Preview;
                }
            }
            _ => {}
        }
    }

    fn on_preview_key(&mut self, code: KeyCode, ctrl: bool, count: Option<usize>) {
        let n = count.unwrap_or(1) as isize;
        let half = (self.preview_height() / 2).max(1) as isize;
        let page = self.preview_height() as isize;
        match code {
            KeyCode::Char('j') | KeyCode::Down if !ctrl => self.scroll_preview(n),
            KeyCode::Char('k') | KeyCode::Up if !ctrl => self.scroll_preview(-n),
            KeyCode::Char('e') if ctrl => self.scroll_preview(n),
            KeyCode::Char('y') if ctrl => self.scroll_preview(-n),
            KeyCode::Char('d') if ctrl => self.scroll_preview(half),
            KeyCode::Char('u') if ctrl => self.scroll_preview(-half),
            KeyCode::Char('f') if ctrl => self.scroll_preview(page),
            KeyCode::Char('b') if ctrl => self.scroll_preview(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_preview(page),
            KeyCode::PageUp => self.scroll_preview(-page),
            KeyCode::Char('G') | KeyCode::End => self.preview_scroll = self.preview_max_scroll,
            KeyCode::Home => self.preview_scroll = 0,
            KeyCode::Char('h') | KeyCode::Left => self.scroll_preview_horizontal(-4 * n as i16),
            KeyCode::Char('l') | KeyCode::Right => self.scroll_preview_horizontal(4 * n as i16),
            KeyCode::Char('0') => self.preview_hscroll = 0,
            KeyCode::Esc => self.focus = Focus::Tree,
            _ => {}
        }
    }

    fn on_mouse(&mut self, mouse: MouseEvent) {
        let pos = Position::new(mouse.column, mouse.row);
        let in_tree = self.tree_area.contains(pos);
        let in_preview = self.preview_area.contains(pos);
        match mouse.kind {
            MouseEventKind::ScrollDown if in_preview => self.scroll_preview(3),
            MouseEventKind::ScrollUp if in_preview => self.scroll_preview(-3),
            MouseEventKind::ScrollRight if in_preview => self.scroll_preview_horizontal(4),
            MouseEventKind::ScrollLeft if in_preview => self.scroll_preview_horizontal(-4),
            MouseEventKind::ScrollDown if in_tree => self.move_by(1),
            MouseEventKind::ScrollUp if in_tree => self.move_by(-1),
            MouseEventKind::Down(MouseButton::Left) if in_tree => {
                self.focus = Focus::Tree;
                let Some(offset_in_list) = mouse.row.checked_sub(self.tree_area.y + 1) else {
                    return;
                };
                let row = self.list_state.offset() + usize::from(offset_in_list);
                let Some(&node) = self.rows.get(row) else {
                    return;
                };
                // Clicking the selected directory again toggles it.
                if node == self.selected && self.tree.nodes[node].is_dir() {
                    let expanded = self.tree.is_expanded(node);
                    self.set_expanded(node, !expanded);
                } else {
                    self.select_node(node);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if in_preview => self.focus = Focus::Preview,
            _ => {}
        }
    }

    // --- Rendering --------------------------------------------------------

    pub fn render(&mut self, frame: &mut Frame) {
        let [header_area, main_area, footer_area] = Layout::vertical([
            Constraint::Length(self.header.len() as u16),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let [tree_area, preview_area] =
            Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
                .areas(main_area);
        self.tree_area = tree_area;
        self.preview_area = preview_area;

        frame.render_widget(Paragraph::new(self.header.clone()), header_area);
        self.render_tree(frame, tree_area);
        self.render_preview(frame, preview_area);
        self.render_footer(frame, footer_area);
    }

    fn pane_block(&self, focus: Focus) -> Block<'static> {
        let block = Block::bordered().border_type(BorderType::Rounded);
        if self.focus == focus {
            block.border_style(Style::new().green())
        } else {
            block
        }
    }

    fn render_tree(&mut self, frame: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .rows
            .iter()
            .map(|&idx| {
                let node = &self.tree.nodes[idx];
                let indent = Span::raw("  ".repeat(node.depth));
                let line = match &node.kind {
                    NodeKind::Dir { expanded, .. } => Line::from(vec![
                        indent,
                        Span::raw(if *expanded { "▾ " } else { "▸ " }).dark_gray(),
                        Span::raw(node.name.clone()).blue().bold(),
                    ]),
                    NodeKind::File(change) => {
                        let color = match change.status {
                            Status::Added => Color::Green,
                            Status::Removed => Color::Red,
                            Status::Modified | Status::Renamed | Status::Copied => Color::Cyan,
                        };
                        Line::from(vec![
                            indent,
                            Span::raw(format!("{} ", change.status.char())).fg(color),
                            Span::raw(node.name.clone()),
                        ])
                    }
                };
                ListItem::new(line)
            })
            .collect();

        let highlight = if self.focus == Focus::Tree {
            Style::new().bg(Color::Blue).fg(Color::White)
        } else {
            Style::new().bg(Color::DarkGray)
        };
        let title = format!(" Changed files ({}) ", self.tree.file_count());
        let list = List::new(items)
            .block(self.pane_block(Focus::Tree).title(title))
            .highlight_style(highlight.add_modifier(Modifier::BOLD));
        frame.render_stateful_widget(list, area, &mut self.list_state);
    }

    fn render_preview(&mut self, frame: &mut Frame, area: Rect) {
        let node = &self.tree.nodes[self.selected];
        let title = match &node.kind {
            NodeKind::Dir { .. } if node.path.is_empty() => " / ".to_string(),
            NodeKind::Dir { .. } => format!(" {}/ ", node.path),
            NodeKind::File(change) if change.source != change.target => {
                format!(" {} → {} ", change.source, change.target)
            }
            NodeKind::File(change) => format!(" {} ", change.target),
        };
        let height = self.preview_height();
        let block = self.pane_block(Focus::Preview).title(title);

        let key = self.current_key();
        let (lines, position) = match self.cache.get(&key) {
            Some(Ok(diff)) if diff.line_count() == 0 => {
                self.preview_max_scroll = 0;
                (vec![Line::raw("(no diff output)").dark_gray()], None)
            }
            Some(Ok(diff)) => {
                self.preview_max_scroll = diff.row_count(self.wrap).saturating_sub(height);
                self.preview_scroll = self.preview_scroll.min(self.preview_max_scroll);
                let line = diff.line_at(self.preview_scroll, self.wrap);
                let position = format!(" {}/{} ", line + 1, diff.line_count());
                let lines = diff.visible(self.preview_scroll, height, self.wrap);
                (lines, Some(position))
            }
            Some(Err(err)) => {
                self.preview_max_scroll = 0;
                (
                    err.lines()
                        .map(|l| Line::raw(l.to_string()).red())
                        .collect(),
                    None,
                )
            }
            None => (vec![Line::raw("Loading…").dark_gray()], None),
        };
        let is_message = position.is_none();
        let block = match position {
            Some(position) => block.title(Line::raw(position).right_aligned()),
            None => block,
        };
        let mut paragraph = Paragraph::new(lines)
            .block(block)
            .scroll((0, self.preview_hscroll));
        // Diff lines are already wrapped.
        if is_message && self.wrap {
            paragraph = paragraph.wrap(Wrap { trim: false });
        }
        frame.render_widget(paragraph, area);
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect) {
        let line = if let Some(err) = &self.error {
            Line::raw(err.clone()).red()
        } else {
            let wrap = if self.wrap { "unwrap" } else { "wrap" };
            let hints: &[(&str, &str)] = match self.focus {
                Focus::Tree => &[
                    ("j/k", "move"),
                    ("h/l", "fold/unfold"),
                    ("za/zR/zM", "folds"),
                    ("gg/G", "top/bottom"),
                    ("^d/^u", "half page"),
                    ("^e/^y", "scroll diff"),
                    ("w", wrap),
                    ("tab", "focus diff"),
                    ("r", "refresh"),
                    ("q", "quit"),
                ],
                Focus::Preview if self.wrap => &[
                    ("j/k", "scroll"),
                    ("w", wrap),
                    ("gg/G", "top/bottom"),
                    ("^d/^u", "half page"),
                    ("tab/esc", "focus tree"),
                    ("r", "refresh"),
                    ("q", "quit"),
                ],
                Focus::Preview => &[
                    ("j/k", "scroll"),
                    ("h/l", "scroll sideways"),
                    ("w", wrap),
                    ("gg/G", "top/bottom"),
                    ("^d/^u", "half page"),
                    ("tab/esc", "focus tree"),
                    ("r", "refresh"),
                    ("q", "quit"),
                ],
            };
            let mut spans = Vec::new();
            for (key, action) in hints {
                spans.push(Span::raw(*key).cyan());
                spans.push(Span::raw(format!(" {action}  ")).dark_gray());
            }
            Line::from(spans)
        };
        frame.render_widget(Paragraph::new(line), area);
    }
}
