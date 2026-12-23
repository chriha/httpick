//! Read-only text with a Vim-style cursor: motions, visual selection, yank, and search.

use crate::secret::{self, Secret};
use opentui::native::CursorStyle;
use opentui::prelude::*;
use opentui::syntax::SyntaxTheme;
use std::cell::{Cell, RefCell};
use std::ops::Range;

/// Past this size text shows without syntax colors, which would make every frame wait.
const HIGHLIGHT_BYTES: usize = 400_000;
const MATCHES_SHOWN: usize = 500;

#[derive(Clone, Copy, PartialEq)]
enum Visual {
    Off,
    /// Holds the byte the selection started on.
    Characters(usize),
    Lines(usize),
}

pub enum Outcome {
    Unused,
    Used,
    /// The text, and whether it holds secrets.
    Copy(String, bool),
}

pub struct Viewer {
    pub view: LineNumbers,
    area: Textarea,
    theme: Theme,
    text: RefCell<String>,
    marks: RefCell<Vec<(Range<usize>, Style)>>,
    secrets: RefCell<Vec<Secret>>,
    visual: Cell<Visual>,
    query: RefCell<String>,
    /// Where the cursor was when the search began. Typing on searches from here again.
    origin: Cell<usize>,
    matches: RefCell<Vec<Range<usize>>>,
}

impl Viewer {
    pub fn new(app: &App, syntax: SyntaxTheme) -> Self {
        let theme = app.theme();
        let area = Textarea::new(app)
            // Nothing may change the text: no built-in keys here, and the app takes every other key.
            .set_keymap(Keymap::new())
            .colors(theme.foreground, theme.background)
            .focused_colors(theme.foreground, theme.background)
            .syntax_theme(syntax)
            .wrap(WrapMode::Char)
            .cursor_style(CursorStyle::Block, false)
            .grow(1.0);
        area.on_paste(|cx, _| cx.prevent_default());
        let view = LineNumbers::new(app, &area).fg(theme.thumb).bg(theme.background).grow(1.0);
        Self {
            view,
            area,
            theme,
            text: RefCell::default(),
            marks: RefCell::default(),
            secrets: RefCell::default(),
            visual: Cell::new(Visual::Off),
            query: RefCell::default(),
            origin: Cell::new(0),
            matches: RefCell::default(),
        }
    }

    /// Shows a text. `first_line` numbers its lines, or `None` hides the numbers. Keeps the cursor if the text is the
    /// one already there.
    pub fn show(
        &self,
        text: String,
        filetype: Option<&str>,
        marks: Vec<(Range<usize>, Style)>,
        first_line: Option<usize>,
    ) {
        self.show_masked(text, Vec::new(), filetype, marks, first_line);
    }

    /// Like `show`, for a text with secrets in it. The cursor and copies are about what is behind their dots.
    pub fn show_masked(
        &self,
        text: String,
        secrets: Vec<Secret>,
        filetype: Option<&str>,
        marks: Vec<(Range<usize>, Style)>,
        first_line: Option<usize>,
    ) {
        *self.secrets.borrow_mut() = secrets;
        self.view.show_line_numbers(first_line.is_some()).offset(first_line.unwrap_or(1) as i64 - 1);
        *self.marks.borrow_mut() = marks;
        if *self.text.borrow() != text {
            self.area.filetype(filetype.filter(|_| text.len() < HIGHLIGHT_BYTES)).set_text(&text);
            *self.text.borrow_mut() = text;
            self.visual.set(Visual::Off);
            self.go(0);
            self.find_matches();
        }
        self.paint_marks();
    }

    pub fn focus(&self) {
        self.area.focus();
    }

    pub fn on_focus(&self, mut handler: impl FnMut() + 'static) {
        self.area.on_focus(move |_, focused| {
            if focused {
                handler();
            }
        });
    }

    pub fn focusable(&self, focusable: bool) {
        self.area.focusable(focusable);
    }

    /// The cursor's line, and the byte within that line of the real text. Within dots, that is where their secret starts.
    pub fn cursor(&self) -> (usize, usize) {
        let at = self.at();
        let text = self.text.borrow();
        let start = line_start(&text, at);
        let real = |at| secret::real_place(&self.secrets.borrow(), at);
        (text[..start].matches('\n').count(), real(at) - real(start))
    }

    pub fn go_to_line(&self, line: usize) {
        let start = self.text.borrow().match_indices('\n').nth(line.wrapping_sub(1)).map_or(0, |(at, _)| at + 1);
        self.go(start);
    }

    pub fn is_selecting(&self) -> bool {
        self.visual.get() != Visual::Off
    }

    pub fn has_search(&self) -> bool {
        !self.query.borrow().is_empty()
    }

    /// Ends the selection or the search. Returns whether there was one.
    pub fn clear(&self) -> bool {
        if self.is_selecting() {
            self.visual.set(Visual::Off);
            self.go(self.at());
            return true;
        }
        let had = self.has_search();
        self.search("");
        had
    }

    pub fn start_search(&self) {
        self.search("");
        self.origin.set(self.at());
    }

    /// Highlights matches and moves to the first at or after where the search began. Lowercase letters match either case.
    pub fn search(&self, query: &str) {
        *self.query.borrow_mut() = query.into();
        self.find_matches();
        self.paint_marks();
        let matches = self.matches.borrow();
        if let Some(found) = matches.iter().find(|found| found.start >= self.origin.get()).or(matches.first()) {
            self.go(found.start);
        }
    }

    /// Which match the cursor is on, counted from 1, and how many there are.
    pub fn match_position(&self) -> (usize, usize) {
        let at = self.at();
        let matches = self.matches.borrow();
        (matches.iter().position(|found| found.start == at).map_or(0, |index| index + 1), matches.len())
    }

    fn find_matches(&self) {
        let query = self.query.borrow();
        let text = self.text.borrow();
        *self.matches.borrow_mut() = matches(&text, &query);
    }

    fn paint_marks(&self) {
        self.area.clear_extmarks();
        let found = Style::new().bg(self.theme.warning).fg(self.theme.background);
        let matches = self.matches.borrow();
        let matches = matches.iter().take(MATCHES_SHOWN).map(|range| (range, found, 2));
        for (range, style, priority) in
            self.marks.borrow().iter().map(|(range, style)| (range, *style, 1)).chain(matches)
        {
            let options = ExtmarkOptions::default().style(style).priority(priority);
            self.area.add_extmark(self.cell(range.start)..self.cell(range.end), options);
        }
    }

    fn cell(&self, byte: usize) -> u32 {
        self.area.buffer().byte_index_to_cell_offset(byte).unwrap_or(0)
    }

    fn at(&self) -> usize {
        let at = self.area.buffer().cell_offset_to_byte_index(self.area.cursor_offset()).unwrap_or(0);
        at.min(self.text.borrow().len())
    }

    fn go(&self, byte: usize) {
        self.area.set_cursor_offset(self.cell(byte));
        self.select();
    }

    fn selection(&self) -> Option<Range<usize>> {
        let (text, at) = (self.text.borrow(), self.at());
        match self.visual.get() {
            Visual::Off => None,
            Visual::Characters(from) => Some(from.min(at)..next(&text, from.max(at))),
            Visual::Lines(from) => Some(line_start(&text, from.min(at))..line_end(&text, from.max(at))),
        }
    }

    /// What is selected if a secret is in it: as it shows, and with the secret instead of its dots.
    pub fn selected_secret(&self) -> Option<(String, String)> {
        let range = self.selected_by_mouse()?;
        let text = self.text.borrow();
        let (real, has_secrets) = secret::reveal(&text, &self.secrets.borrow(), range.clone());
        has_secrets.then(|| (text[range].to_owned(), real))
    }

    /// Where the selection is, if there are secrets to look for in it.
    fn selected_by_mouse(&self) -> Option<Range<usize>> {
        if self.secrets.borrow().is_empty() {
            return None;
        }
        let (start, end) = self.area.view().selection().ok().flatten()?;
        let byte = |cell| self.area.buffer().cell_offset_to_byte_index(cell).ok();
        let range = byte(start)?..byte(end)?;
        // The editor counts `\r\n` as one byte, so in a text with some it can be another place.
        let is_there = self.text.borrow().get(range.clone()).is_some_and(|text| text == self.area.selected_text());
        is_there.then_some(range).filter(|range| !range.is_empty())
    }

    fn select(&self) {
        if let Some(range) = self.selection() {
            let colors = SelectionColors { fg: Some(self.theme.selection_fg), bg: Some(self.theme.selection_bg) };
            let _ = self.area.view().select_range(self.cell(range.start), self.cell(range.end), colors);
        }
    }

    pub fn page(&self, down: bool) {
        for _ in 0..(self.area.rect().height as u32 / 2).max(1) {
            self.area.perform(if down { EditorAction::MoveDown } else { EditorAction::MoveUp });
        }
        self.select();
    }

    pub fn key(&self, key: &KeyEvent) -> Outcome {
        let at = self.at();
        let to = {
            let text = self.text.borrow();
            match key.code {
                KeyCode::Char('h') | KeyCode::Left => previous(&text, at).max(line_start(&text, at)),
                KeyCode::Char('l') | KeyCode::Right => next(&text, at).min(last_in_line(&text, at)),
                KeyCode::Char('0') | KeyCode::Home => line_start(&text, at),
                KeyCode::Char('^') => {
                    let start = line_start(&text, at);
                    start + text[start..].find(|c: char| !matches!(c, ' ' | '\t')).unwrap_or(0)
                }
                KeyCode::Char('$') | KeyCode::End => last_in_line(&text, at),
                KeyCode::Char('w') => word_forward(&text, at),
                KeyCode::Char('b') => word_back(&text, at),
                KeyCode::Char('e') => word_end(&text, at),
                KeyCode::Char('g') => 0,
                KeyCode::Char('G') => line_start(&text, text.len()),
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    let matches = self.matches.borrow();
                    let found = if key.code == KeyCode::Char('n') {
                        matches.iter().find(|found| found.start > at).or(matches.first())
                    } else {
                        matches.iter().rev().find(|found| found.start < at).or(matches.last())
                    };
                    found.map_or(at, |found| found.start)
                }
                _ => usize::MAX,
            }
        };
        if to != usize::MAX {
            self.go(to);
            return Outcome::Used;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => drop(self.area.perform(EditorAction::MoveDown)),
            KeyCode::Char('k') | KeyCode::Up => drop(self.area.perform(EditorAction::MoveUp)),
            KeyCode::Char('v') => {
                let on = matches!(self.visual.get(), Visual::Characters(_));
                self.visual.set(if on { Visual::Off } else { Visual::Characters(at) });
                return self.reselect(at);
            }
            KeyCode::Char('V') => {
                let on = matches!(self.visual.get(), Visual::Lines(_));
                self.visual.set(if on { Visual::Off } else { Visual::Lines(at) });
                return self.reselect(at);
            }
            KeyCode::Char('y') => {
                let text = self.text.borrow();
                // What the mouse selected counts too.
                let reveal = |range| secret::reveal(&text, &self.secrets.borrow(), range);
                let (copied, has_secrets) = match self.selection().or_else(|| self.selected_by_mouse()) {
                    Some(range) => reveal(range),
                    None if !self.area.selected_text().is_empty() => (self.area.selected_text(), false),
                    None => reveal(line_start(&text, at)..line_end(&text, at)),
                };
                drop(text);
                self.visual.set(Visual::Off);
                self.go(at);
                return Outcome::Copy(copied, has_secrets);
            }
            KeyCode::Char('Y') => {
                let text = self.text.borrow();
                let (copied, has_secrets) = secret::reveal(&text, &self.secrets.borrow(), 0..text.len());
                return Outcome::Copy(copied, has_secrets);
            }
            _ => return Outcome::Unused,
        }
        self.select();
        Outcome::Used
    }

    fn reselect(&self, at: usize) -> Outcome {
        self.go(at);
        Outcome::Used
    }
}

fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let exact = query.chars().any(char::is_uppercase);
    // ASCII only, so that offsets in the copy are offsets in the text.
    let (text, query) = if exact {
        (text.to_owned(), query.to_owned())
    } else {
        (text.to_ascii_lowercase(), query.to_ascii_lowercase())
    };
    text.match_indices(&query).map(|(at, found)| at..at + found.len()).collect()
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |found| found + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |found| at + found)
}

/// The last character of the line, or its start if it is empty.
fn last_in_line(text: &str, at: usize) -> usize {
    previous(text, line_end(text, at)).max(line_start(text, at))
}

fn next(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
}

fn previous(text: &str, at: usize) -> usize {
    text[..at].chars().next_back().map_or(0, |c| at - c.len_utf8())
}

fn class(c: char) -> u8 {
    match c {
        c if c.is_whitespace() => 0,
        c if c.is_alphanumeric() || c == '_' => 1,
        _ => 2,
    }
}

fn class_at(text: &str, at: usize) -> Option<u8> {
    text[at..].chars().next().map(class)
}

fn word_forward(text: &str, mut at: usize) -> usize {
    let from = class_at(text, at);
    while from != Some(0) && at < text.len() && class_at(text, at) == from {
        at = next(text, at);
    }
    while class_at(text, at) == Some(0) {
        at = next(text, at);
    }
    at
}

fn word_back(text: &str, mut at: usize) -> usize {
    at = previous(text, at);
    while at > 0 && class_at(text, at) == Some(0) {
        at = previous(text, at);
    }
    while at > 0 && class_at(text, previous(text, at)) == class_at(text, at) {
        at = previous(text, at);
    }
    at
}

fn word_end(text: &str, mut at: usize) -> usize {
    at = next(text, at);
    while class_at(text, at) == Some(0) {
        at = next(text, at);
    }
    while next(text, at) < text.len() && class_at(text, next(text, at)) == class_at(text, at) {
        at = next(text, at);
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_by_words() {
        let text = "ab, ü_1\n  x";
        let walk = |step: fn(&str, usize) -> usize, mut at: usize| {
            let mut stops = Vec::new();
            for _ in 0..5 {
                at = step(text, at);
                stops.push(at);
            }
            stops
        };
        assert_eq!(walk(word_forward, 0), [2, 4, 11, 12, 12]);
        assert_eq!(walk(word_back, 11), [4, 2, 0, 0, 0]);
        assert_eq!(walk(word_end, 0), [1, 2, 7, 11, 12]);
    }

    #[test]
    fn finds_matches() {
        assert_eq!(matches("Ab aB ab", "ab"), [0..2, 3..5, 6..8]);
        assert_eq!(matches("Ab aB Ab", "Ab"), [0..2, 6..8]);
        assert!(matches("Ab", "").is_empty());
    }
}
