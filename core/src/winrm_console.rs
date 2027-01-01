//! The prompt of a WinRM session.
//!
//! PowerShell Remoting has no terminal: the client sends a whole command and gets output
//! back. This module supplies what an SSH server's shell would, on this side of the
//! connection: the prompt, line editing, history, Tab completion and Ctrl+C. `Shell` is
//! the only thing it knows about the remote computer.
use super::{Failure, powershell_colors::{Color, colors}, stream::{PACKET_BYTES, StreamCommand, StreamCommands, StreamWorker, TerminalSize}};
use async_trait::async_trait;
use std::{collections::VecDeque, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use unicode_width::UnicodeWidthChar;

const HISTORY: usize = 1000;
const LINE_CHARS: usize = 256 * 1024;
// Keys typed while a command runs, kept for the next prompt.
const TYPED_KEYS: usize = 16 * 1024;
const EVENTS: usize = 256;
// A server closes a shell that stays unused for its idle timeout (two hours by default).
const IDLE: Duration = Duration::from_secs(5 * 60);
const CLEAR: &str = "\x1b[H\x1b[2J\x1b[3J";
// Asks the terminal to mark pasted text (bracketed paste).
const MARK_PASTE: &str = "\x1b[?2004h";
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const CONTINUATION: &str = ">> ";
// PSReadLine's word delimiters, besides white space.
const WORD_ENDS: &str = ";:,.[]{}()/\\|^&*-=+'\"\u{2013}\u{2014}\u{2015}";

pub enum Event {
    /// Terminal output; lines end in "\n".
    Text(String),
    /// The remote command waits for a line. Dropping the sender cancels the request.
    Ask { secret: bool, answer: oneshot::Sender<String> },
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The command ended with an error that it did not print itself.
    Failed(String),
    /// The text is an unfinished command, such as an open brace. Nothing ran.
    Incomplete,
    Stopped,
}
pub struct Completion { pub start: usize, pub length: usize, pub matches: Vec<String> }

/// One remote PowerShell. An `Err` ends the session and is shown as its reason.
#[async_trait]
pub trait Shell: Send {
    /// Runs what the user typed and sends its formatted output.
    async fn execute(&mut self, script: &str, size: TerminalSize, stop: &CancellationToken, events: mpsc::Sender<Event>) -> Result<Outcome, String>;
    /// The text of the remote `prompt` function. It also shows that the session is alive.
    async fn prompt(&mut self, size: TerminalSize, stop: &CancellationToken, events: mpsc::Sender<Event>) -> Result<String, String>;
    /// Completes `line` at `cursor`; offsets are UTF-16 code units, as PowerShell counts them.
    async fn complete(&mut self, line: &str, cursor: usize, stop: &CancellationToken) -> Result<Completion, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Text(String),
    /// Pasted text of one or more lines, separated by "\n".
    Paste(String),
    Enter,
    /// Shift+Enter, Ctrl+Enter and Ctrl+Shift+Enter: a new line here, above or below.
    NewLine, LineAbove, LineBelow,
    Tab, BackTab, Left, Right, WordLeft, WordRight, Home, End, Up, Down,
    /// Shift and a key that moves the cursor.
    Select(Box<Key>), SelectAll, Cut,
    Backspace, Delete, EraseWord, EraseNextWord, EraseLineStart, EraseLineEnd, EraseToStart, EraseToEnd, Undo, Redo, Escape,
    /// F8 and Shift+F8, Ctrl+R and Ctrl+S, and Alt+period.
    HistoryBack, HistoryForward, SearchBack, SearchForward, LastArgument,
    ClearScreen, Interrupt, EndOfInput,
}

/// Turns the bytes a terminal sends into keys.
#[derive(Default)]
pub struct Keys { pending: Vec<u8>, carriage: bool, paste: Option<Vec<u8>> }
impl Keys {
    pub fn decode(&mut self, bytes: &[u8]) -> Vec<Key> {
        let mut keys = Vec::new(); let mut bytes = bytes.to_vec();
        loop {
            if let Some(mut paste) = self.paste.take() {
                // The end mark may have begun in the previous packet. The terminal limits the size of a paste and always ends it.
                let from = paste.len().saturating_sub(PASTE_END.len() - 1); paste.append(&mut bytes);
                let Some(end) = find(&paste[from..], PASTE_END) else { self.paste = Some(paste); return keys; };
                bytes = paste.split_off(from + end + PASTE_END.len()); paste.truncate(from + end);
                let text = pasted_text(&String::from_utf8_lossy(&paste)); if !text.is_empty() { keys.push(Key::Paste(text)); }
            }
            let mut typed = std::mem::take(&mut self.pending); typed.append(&mut bytes);
            let Some(start) = find(&typed, PASTE_START) else { self.typing(typed, &mut keys); return keys; };
            bytes = typed.split_off(start + PASTE_START.len()); typed.truncate(start); self.typing(typed, &mut keys);
            // Nothing before the mark can continue after it.
            self.pending.clear(); self.carriage = false; self.paste = Some(Vec::new());
        }
    }
    fn typing(&mut self, data: Vec<u8>, keys: &mut Vec<Key>) {
        // A packet that goes on after a line end was pasted without marks. Its tabs are indentation, not completion requests.
        let pasted = data.iter().position(|b| matches!(b, b'\r' | b'\n')).is_some_and(|at| data[at..].iter().any(|b| !matches!(b, b'\r' | b'\n')));
        let mut at = 0;
        while at < data.len() {
            let byte = data[at];
            let after_return = std::mem::replace(&mut self.carriage, byte == b'\r');
            if byte == 0x1b {
                match escape(&data[at..]) {
                    Sequence::Key(length, key) => { keys.extend(key); at += length; }
                    Sequence::Partial if data.len() - at < 4096 => { self.pending = data[at..].to_vec(); break; }
                    Sequence::Partial => break,
                }
                continue;
            }
            if byte < 0x20 || byte == 0x7f {
                at += 1;
                match byte {
                    b'\n' if after_return => {}
                    b'\r' | b'\n' => keys.push(Key::Enter),
                    b'\t' if pasted => push_text(keys, "    "),
                    b'\t' => keys.push(Key::Tab),
                    0x01 => keys.push(Key::SelectAll), 0x02 => keys.push(Key::Left), 0x03 => keys.push(Key::Interrupt),
                    0x04 => keys.push(Key::EndOfInput), 0x05 => keys.push(Key::End), 0x06 => keys.push(Key::Right),
                    0x7f => keys.push(Key::Backspace), 0x08 | 0x17 => keys.push(Key::EraseWord), 0x0b => keys.push(Key::EraseLineEnd), 0x0c => keys.push(Key::ClearScreen),
                    0x0e => keys.push(Key::Down), 0x10 => keys.push(Key::Up), 0x15 => keys.push(Key::EraseLineStart),
                    0x12 => keys.push(Key::SearchBack), 0x13 => keys.push(Key::SearchForward), 0x18 => keys.push(Key::Cut), 0x19 => keys.push(Key::Redo), 0x1a => keys.push(Key::Undo),
                    _ => {}
                }
                continue;
            }
            let end = data[at..].iter().position(|b| *b < 0x20 || *b == 0x7f).map_or(data.len(), |n| at + n);
            match std::str::from_utf8(&data[at..end]) {
                Ok(text) => { push_text(keys, text); at = end; }
                Err(error) => {
                    let valid = at + error.valid_up_to();
                    push_text(keys, std::str::from_utf8(&data[at..valid]).unwrap_or_default());
                    match error.error_len() {
                        // The rest of this character is in the next packet.
                        None if end == data.len() => { self.pending = data[valid..].to_vec(); break; }
                        length => at = valid + length.unwrap_or(end - valid),
                    }
                }
            }
        }
    }
}
fn find(data: &[u8], mark: &[u8]) -> Option<usize> { data.windows(mark.len()).position(|part| part == mark) }
// Line ends become "\n" and tabs four spaces, as in PSReadLine.
fn pasted_text(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
    text.chars().filter(|c| *c == '\n' || !c.is_control()).collect()
}
fn push_text(keys: &mut Vec<Key>, text: &str) {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.is_empty() { return; }
    if let Some(Key::Text(last)) = keys.last_mut() { last.push_str(&text); } else { keys.push(Key::Text(text)); }
}
enum Sequence { Key(usize, Option<Key>), Partial }
// data starts with ESC. The key itself is a lone ESC at the end of a packet.
fn escape(data: &[u8]) -> Sequence {
    let Some(second) = data.get(1) else { return Sequence::Key(1, Some(Key::Escape)); };
    match second {
        b'[' => {
            let Some(end) = data[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else { return Sequence::Partial; };
            let parameters = std::str::from_utf8(&data[2..2 + end]).unwrap_or_default();
            let mut parts = parameters.split(';'); let first = parts.next().unwrap_or_default();
            // One more than the sum of Shift 1, Alt 2, Ctrl 4 and Command 8.
            let modifiers = parts.next().and_then(|part| part.parse::<u8>().ok()).unwrap_or(1).saturating_sub(1);
            let (shift, word, control) = (modifiers & 1 != 0, modifiers & 14 != 0, modifiers & 4 != 0);
            let moving = |key| Some(if shift { Key::Select(Box::new(key)) } else { key });
            let enter = || match (control, shift) { (true, true) => Key::LineBelow, (true, false) => Key::LineAbove, (false, true) => Key::NewLine, _ => Key::Enter };
            let key = match (data[2 + end], first) {
                (b'~', "27") if parameters.ends_with(";13") => Some(enter()), (b'u', "13") => Some(enter()),
                (b'A', _) => Some(Key::Up), (b'B', _) => Some(Key::Down),
                (b'C', _) => moving(if word { Key::WordRight } else { Key::Right }), (b'D', _) => moving(if word { Key::WordLeft } else { Key::Left }),
                (b'H', _) | (b'~', "1" | "7") => if control { Some(Key::EraseToStart) } else { moving(Key::Home) },
                (b'F', _) | (b'~', "4" | "8") => if control { Some(Key::EraseToEnd) } else { moving(Key::End) },
                (b'~', "3") => Some(if word { Key::EraseNextWord } else { Key::Delete }), (b'Z', _) => Some(Key::BackTab),
                (b'~', "19") => Some(if shift { Key::HistoryForward } else { Key::HistoryBack }),
                _ => None,
            };
            Sequence::Key(end + 3, key)
        }
        b'O' => match data.get(2) {
            None => Sequence::Partial,
            Some(code) => Sequence::Key(3, match code {
                b'A' => Some(Key::Up), b'B' => Some(Key::Down), b'C' => Some(Key::Right), b'D' => Some(Key::Left),
                b'H' => Some(Key::Home), b'F' => Some(Key::End), b'M' => Some(Key::Enter), _ => None,
            }),
        },
        // Replies the terminal sends to queries in command output are not typing.
        b']' | b'P' | b'_' | b'^' => match (2..data.len()).find(|at| data[*at] == 7 || data[*at..].starts_with(b"\x1b\\")) {
            Some(end) => Sequence::Key(end + if data[end] == 7 { 1 } else { 2 }, None),
            None => Sequence::Partial,
        },
        b'b' => Sequence::Key(2, Some(Key::WordLeft)), b'f' => Sequence::Key(2, Some(Key::WordRight)),
        b'd' => Sequence::Key(2, Some(Key::EraseNextWord)), b'.' => Sequence::Key(2, Some(Key::LastArgument)), 0x7f | 0x08 => Sequence::Key(2, Some(Key::EraseWord)),
        0x1b => Sequence::Key(1, Some(Key::Escape)),
        byte if byte.is_ascii() => Sequence::Key(2, None),
        _ => Sequence::Key(1, None),
    }
}

/// The width of the current line, followed through everything written to the terminal. It is
/// not wrapped to the terminal's width, so it stays right when the terminal is resized.
#[derive(Default)]
struct Column { at: usize, sequence: Vec<u8> }
impl Column {
    fn follow(&mut self, text: &str) {
        for c in text.chars() {
            if !self.sequence.is_empty() {
                let mut byte = [0; 4];
                self.sequence.extend_from_slice(c.encode_utf8(&mut byte).as_bytes());
                let done = match self.sequence[1] {
                    b'[' => self.sequence.len() > 2 && ('\x40'..='\x7e').contains(&c),
                    b']' | b'P' | b'_' | b'^' => c == '\x07' || self.sequence.ends_with(b"\x1b\\"),
                    _ => true,
                };
                if done {
                    // Clearing or addressing the screen moves the cursor to the left edge here.
                    if self.sequence.starts_with(b"\x1b[") && c == 'H' { self.at = 0; }
                    self.sequence.clear();
                } else if self.sequence.len() > 4096 { self.sequence.clear(); }
                continue;
            }
            match c {
                '\x1b' => self.sequence.push(0x1b),
                '\r' | '\n' => self.at = 0,
                '\x08' => self.at = self.at.saturating_sub(1),
                '\t' => self.at = (self.at / 8 + 1) * 8,
                c => self.at += c.width().unwrap_or(0),
            }
        }
    }
}
// Whether c wraps onto the next row, and the column after it. A full row keeps the cursor at its end.
fn advance(column: usize, c: char, columns: usize) -> (bool, usize) {
    let width = c.width().unwrap_or(0);
    if width > 0 && column + width > columns { (true, width.min(columns)) } else { (false, column + width) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Line { Entered(String), Interrupted, Ended, Complete { back: bool }, ClearScreen }

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Style { #[default] Plain, Token(Color), Match, Selected }
impl Style {
    // PSReadLine's default colors.
    fn sequence(self) -> &'static str {
        match self {
            Style::Plain | Style::Token(Color::Plain) => "\x1b[0m",
            Style::Token(Color::Command) => "\x1b[93m", Style::Token(Color::Comment) => "\x1b[32m", Style::Token(Color::Keyword | Color::Variable) => "\x1b[92m",
            Style::Token(Color::Text) => "\x1b[36m", Style::Token(Color::Operator | Color::Parameter) => "\x1b[90m", Style::Token(Color::Type) => "\x1b[37m",
            Style::Token(Color::Number | Color::Member) => "\x1b[97m", Style::Match => "\x1b[96m", Style::Selected => "\x1b[30;47m",
        }
    }
}
// Starts the status row of a history search. It has no continuation prompt.
const STATUS_ROW: char = '\u{b}';

#[derive(Clone)]
struct Edit { at: usize, removed: Vec<char>, added: Vec<char> }
// The line as it was before the history was used.
struct Draft { text: Vec<char>, edits: Vec<Edit>, done: usize }
// Up and Down keep to the end of each line, or to a screen column.
#[derive(Clone, Copy)]
enum Goal { LineEnd, Column(usize) }
// Ctrl+R and Ctrl+S.
struct Search { forward: bool, pattern: Vec<char>, from: isize, visited: Vec<usize>, seen: Vec<usize>, failed: bool, last_forward: bool }
struct Tab { completion: Completion, index: usize, start: usize, tail: Vec<char> }

/// The editable text at a prompt. Its keys, colors and rules are those of PSReadLine 2.0.0 in
/// Windows mode, which comes with Windows PowerShell 5.1. The text can have several lines and
/// be taller than the screen. Every change is returned as terminal output.
///
/// Rows are counted from the one the text starts on. `lowest` is the row at the bottom of the
/// screen, or the lowest one used so far while the text has not reached the bottom. The `rows`
/// rows up to it are the ones the cursor can go to. Any other row needs a repaint.
pub struct LineInput {
    text: Vec<char>, cursor: usize, edits: Vec<Edit>, done: usize,
    question: bool, secret: bool,
    // On the screen: the characters, where the cursor is, and whether the prompt is red.
    shown: Vec<(char, Style)>, at: (usize, usize), red: bool,
    prompt: String, before: usize, start: usize, columns: usize, rows: usize, lowest: usize,
    // What only lasts while keys of one kind follow each other.
    mark: Option<usize>, goal: Option<Goal>, recalling: bool, index: Option<usize>, draft: Option<Draft>, seen: Vec<usize>,
    prefix: Option<Vec<char>>, search: Option<Search>, argument: Option<(usize, usize)>, tab: Option<Tab>,
    matched: Option<(usize, usize)>, resume: usize,
}
impl LineInput {
    /// `before` is the width of what already stands on the line, which `prompt` is the end of.
    pub fn new(prompt: &str, before: usize, size: TerminalSize) -> Self {
        let mut line = Self {
            text: Vec::new(), cursor: 0, edits: Vec::new(), done: 0, question: false, secret: false, shown: Vec::new(), at: (0, 0), red: false,
            prompt: prompt.rsplit('\n').next().unwrap_or_default().to_owned(), before, start: 0, columns: 1, rows: 1, lowest: 0,
            mark: None, goal: None, recalling: false, index: None, draft: None, seen: Vec::new(), prefix: None, search: None, argument: None, tab: None, matched: None, resume: 0,
        };
        line.fit(size); line.at = (0, line.start); line
    }
    /// The answer to a question of a command. It has one line, no colors and no history.
    pub fn question(before: usize, size: TerminalSize, secret: bool) -> Self { Self { question: true, secret, ..Self::new("", before, size) } }
    pub fn text(&self) -> String { self.text.iter().collect() }
    pub fn cursor(&self) -> usize { self.cursor }

    // Screen ------------------------------------------------------------------------------------

    fn fit(&mut self, size: TerminalSize) {
        self.columns = usize::from(size.columns).max(1); self.rows = usize::from(size.rows).max(1); self.start = self.before % self.columns;
    }
    /// The terminal rewraps text that fits on the screen itself; only later edits need the new size.
    pub fn resize(&mut self, size: TerminalSize, out: &mut String) {
        if (usize::from(size.columns), usize::from(size.rows)) == (self.columns, self.rows) { return; }
        let hidden = self.place(self.shown.len()).0 > self.lowest; let finished = self.at != self.place(self.cursor);
        self.fit(size); let end = self.place(self.shown.len());
        self.at = if finished { (end.0 + 1, 0) } else { self.place(self.cursor) }; self.lowest = self.at.0.max(end.0);
        if hidden || self.lowest >= self.rows { self.repaint(out); }
    }
    /// Shows the text again after the screen was cleared and the prompt written.
    fn restart(&mut self, before: usize, size: TerminalSize, out: &mut String) {
        self.before = before; self.fit(size); self.lowest = 0; self.at = (0, self.start); self.red = false; self.shown.clear(); self.render(out);
    }
    fn indent(&self) -> usize { CONTINUATION.len().min(self.columns - 1) }
    // The row and column after a character. A full row keeps the cursor at its end.
    fn step(&self, (row, column): (usize, usize), c: char) -> (usize, usize) {
        if c == '\n' || c == STATUS_ROW { return (row + 1, if c == '\n' { self.indent() } else { 0 }); }
        let (wrapped, next) = advance(column, c, self.columns); (row + usize::from(wrapped), next)
    }
    fn settled(&self, (row, column): (usize, usize)) -> (usize, usize) { if column >= self.columns { (row + 1, 0) } else { (row, column) } }
    fn reached(&self, position: usize) -> (usize, usize) { self.shown[..position].iter().fold((0, self.start), |at, (c, _)| self.step(at, *c)) }
    // Row and column of the cursor at a position in what is shown. It goes where the next
    // character is, also if that did not fit on the row.
    fn place(&self, position: usize) -> (usize, usize) {
        let at = self.settled(self.reached(position));
        match self.shown.get(position) { Some((c, _)) if !matches!(*c, '\n' | STATUS_ROW) && advance(at.1, *c, self.columns).0 => (at.0 + 1, 0), _ => at }
    }
    fn go(from: (usize, usize), to: (usize, usize), out: &mut String) {
        if to.0 < from.0 { out.push_str(&format!("\x1b[{}A", from.0 - to.0)); }
        if to.0 > from.0 { out.push_str(&format!("\x1b[{}B", to.0 - from.0)); }
        if to.1 != from.1 { out.push_str(&format!("\x1b[{}G", to.1 + 1)); }
    }
    // What should be on the screen, and whether the text has an error.
    fn view(&self) -> (Vec<(char, Style)>, bool) {
        if self.secret { return (vec![('*', Style::Plain); self.text.len()], false); }
        let (colors, error) = if self.question { (vec![Color::Plain; self.text.len()], false) } else { colors(&self.text) };
        let selected = self.region().unwrap_or((0, 0)); let matched = self.matched.map_or((0, 0), |(at, length)| (at, at + length));
        let inside = |(from, to): (usize, usize), index: usize| from <= index && index < to;
        let mut view: Vec<(char, Style)> = self.text.iter().zip(colors).enumerate().map(|(index, (c, color))| {
            (*c, if *c == '\n' { Style::Plain } else if inside(selected, index) { Style::Selected } else if inside(matched, index) { Style::Match } else if color == Color::Plain { Style::Plain } else { Style::Token(color) })
        }).collect();
        if let Some(search) = &self.search {
            let name = format!("{}{}-i-search: ", if search.failed { "failed-" } else { "" }, if search.last_forward { "fwd" } else { "bck" });
            view.extend([STATUS_ROW].into_iter().chain(name.chars()).chain(search.pattern.iter().copied()).chain(['_']).map(|c| (c, Style::Plain)));
        }
        (view, error)
    }
    // Writes what is shown from `from` on, down to the row `bottom`. The cursor stands at `at`.
    fn paint(&self, from: usize, mut at: (usize, usize), bottom: usize, out: &mut String) {
        // A character in the last column leaves the cursor there; this moves it to the next row.
        const NEXT_ROW: &str = " \r\x1b[K";
        let mut current = Style::Plain;
        for (c, style) in &self.shown[from..] {
            let next = self.step(at, *c);
            if next.0 > bottom { break; }
            if *style != current { if current == Style::Selected || *style == Style::Plain { out.push_str("\x1b[0m"); } if *style != Style::Plain { out.push_str(style.sequence()); } current = *style; }
            if *c == '\n' || *c == STATUS_ROW {
                out.push_str("\r\n"); if *c == '\n' { out.push_str(&CONTINUATION[..self.indent()]); }
            } else { out.push(*c); }
            at = next;
        }
        if current != Style::Plain { out.push_str("\x1b[0m"); }
        if at.1 >= self.columns && at.0 < bottom { out.push_str(NEXT_ROW); }
    }
    fn visible(&self, row: usize) -> bool { row <= self.lowest && row + self.rows > self.lowest }
    // The end of the prompt turns red while the text has an error.
    fn mark_prompt(&self, red: bool, out: &mut String) { out.push_str(if red { "\x1b[91m> \x1b[0m" } else { "> " }); }
    fn marks_prompt(&self) -> bool { !self.question && self.start >= 2 && self.prompt.ends_with("> ") }
    // Brings the screen up to date.
    fn render(&mut self, out: &mut String) {
        let (view, red) = self.view();
        let mut same = self.shown.iter().zip(&view).take_while(|(old, new)| old == new).count(); let changed = same < self.shown.len() || same < view.len();
        self.shown = view;
        // A line end cannot be written on its own after a full row, so the character before it is written again.
        if matches!(self.shown.get(same), Some(('\n' | STATUS_ROW, _))) && self.reached(same).1 >= self.columns { same = self.shown[..same].iter().rposition(|(c, _)| c.width().unwrap_or(0) > 0).unwrap_or(0); }
        let (start, end, cursor) = (self.settled(self.reached(same)), self.place(self.shown.len()), self.place(self.cursor));
        let lowest = self.lowest.max(end.0); let mark = red != self.red && self.marks_prompt() && self.visible(0); self.red = red;
        if !self.visible(self.at.0) || changed && (!self.visible(start.0) || cursor.0 + self.rows <= lowest) || !changed && !self.visible(cursor.0) { return self.repaint(out); }
        if mark { Self::go(self.at, (0, self.start - 2), out); self.mark_prompt(red, out); self.at = (0, self.start); }
        if changed {
            Self::go(self.at, start, out); out.push_str("\x1b[J"); self.paint(same, start, usize::MAX, out);
            self.lowest = lowest; self.at = end;
        }
        Self::go(self.at, cursor, out); self.at = cursor;
    }
    // Shows the part of the text around the cursor. The text fills the whole screen by now, so
    // clearing it loses no earlier output, unless the window has just been made taller.
    fn repaint(&mut self, out: &mut String) {
        let (end, cursor) = (self.place(self.shown.len()), self.place(self.cursor)); let above = self.rows - 1;
        let top = self.lowest.saturating_sub(above).clamp(cursor.0.saturating_sub(above), cursor.0).min(end.0.saturating_sub(above));
        out.push_str("\x1b[H\x1b[J");
        let (mut from, mut column) = (0, self.start);
        if top == 0 {
            if self.before < self.columns { out.push_str(&self.prompt); }
            if self.red && self.marks_prompt() { out.push_str(&format!("\x1b[{}G", self.start - 1)); self.mark_prompt(true, out); }
            out.push_str(&format!("\x1b[{}G", self.start + 1));
        } else {
            let mut at = (0, self.start); (from, column) = (self.shown.len(), 0);
            for (index, (c, _)) in self.shown.iter().enumerate() {
                let next = self.step(at, *c);
                if next.0 >= top {
                    from = index;
                    if matches!(*c, '\n' | STATUS_ROW) && next.0 == top { from += 1; column = next.1; out.push_str(&CONTINUATION[..column]); }
                    break;
                }
                at = next;
            }
        }
        self.lowest = top + above; self.paint(from, (top, column), self.lowest, out);
        out.push_str(&format!("\x1b[{};{}H", cursor.0 - top + 1, cursor.1 + 1)); self.at = cursor;
    }
    // Shows the finished text and moves below it, where output continues.
    fn finish(&mut self, out: &mut String) {
        (self.matched, self.mark, self.search) = (None, None, None);
        self.resume = self.cursor; self.cursor = self.text.len(); self.render(out);
        out.push_str("\r\n"); self.at = (self.at.0 + 1, 0); self.lowest = self.lowest.max(self.at.0);
    }
    /// Goes on with a text that was entered but is not a finished command: Enter was a line end.
    pub fn unfinished(&mut self, out: &mut String) { self.cursor = self.resume; self.replace(self.cursor, self.cursor, vec!['\n']); self.render(out); }

    // Text --------------------------------------------------------------------------------------

    fn replace(&mut self, from: usize, to: usize, added: Vec<char>) {
        if from == to && added.is_empty() { return; }
        self.cursor = from + added.len(); let removed = self.text.splice(from..to, added.iter().copied()).collect();
        self.edits.truncate(self.done); self.edits.push(Edit { at: from, removed, added }); self.done += 1;
    }
    fn undo(&mut self) -> bool {
        let Some(edit) = self.done.checked_sub(1).map(|index| self.edits[index].clone()) else { return false; };
        self.text.splice(edit.at..edit.at + edit.added.len(), edit.removed.iter().copied()); self.cursor = edit.at + edit.removed.len(); self.done -= 1; true
    }
    fn redo(&mut self) -> bool {
        let Some(edit) = self.edits.get(self.done).cloned() else { return false; };
        self.text.splice(edit.at..edit.at + edit.removed.len(), edit.added.iter().copied()); self.cursor = edit.at + edit.added.len(); self.done += 1; true
    }
    fn region(&self) -> Option<(usize, usize)> { self.mark.map(|mark| (mark.min(self.cursor), mark.max(self.cursor))).filter(|(from, to)| from < to) }
    // Replaces the selection, or inserts. Text that does not fit is refused whole, as part of a script is no use.
    fn insert(&mut self, added: Vec<char>, out: &mut String) {
        let (from, to) = self.region().unwrap_or((self.cursor, self.cursor));
        if self.text.len() - (to - from) + added.len() > LINE_CHARS { out.push('\x07'); } else { self.replace(from, to, added); }
    }
    fn line_start(&self, at: usize) -> usize { self.text[..at].iter().rposition(|c| *c == '\n').map_or(0, |n| n + 1) }
    fn line_end(&self, at: usize) -> usize { self.text[at..].iter().position(|c| *c == '\n').map_or(self.text.len(), |n| at + n) }
    fn in_word(&self, at: usize) -> bool { !self.text[at].is_whitespace() && !WORD_ENDS.contains(self.text[at]) }
    // The start of this or the previous word. A delimiter that starts the text belongs to its first word.
    fn word_left(&self) -> usize {
        let mut at = self.cursor;
        while at > 1 && !self.in_word(at - 1) { at -= 1; }
        while at > 1 && self.in_word(at - 1) { at -= 1; }
        if at <= 1 { 0 } else { at }
    }
    // The start of the next word, and the end of this or the next one.
    fn next_word(&self) -> usize { let mut at = self.cursor; while at < self.text.len() && self.in_word(at) { at += 1; } while at < self.text.len() && !self.in_word(at) { at += 1; } at }
    fn word_end(&self) -> usize { let mut at = self.cursor; while at < self.text.len() && !self.in_word(at) { at += 1; } while at < self.text.len() && self.in_word(at) { at += 1; } at }
    // Up and Down in a text of several lines.
    fn move_line(&mut self, down: bool) {
        let place = self.place(self.cursor);
        let goal = *self.goal.get_or_insert(if self.cursor == self.line_end(self.cursor) { Goal::LineEnd } else { Goal::Column(place.1) });
        if down && self.cursor == self.text.len() { return; }
        match goal {
            Goal::LineEnd if down => self.cursor = self.line_end(self.cursor + 1),
            Goal::LineEnd => if let Some(above) = self.line_start(self.cursor).checked_sub(1) { self.cursor = above; },
            Goal::Column(column) => {
                let row = if down { place.0 + 1 } else { place.0.saturating_sub(1) }; let mut at = (0, self.start);
                for position in 0..=self.text.len() {
                    let c = self.text.get(position); let here = if c == Some(&'\n') { at } else { self.settled(at) };
                    if here.0 == row && (here.1 >= column || c.is_none_or(|c| *c == '\n')) { self.cursor = position; return; }
                    if here.0 > row { self.cursor = position - 1; return; }
                    if let Some(c) = c { at = self.step(at, *c); }
                }
            }
        }
    }

    // History -----------------------------------------------------------------------------------

    fn several_lines(&self) -> bool { self.text.contains(&'\n') }
    fn keep_draft(&mut self) { if self.draft.is_none() { self.draft = Some(Draft { text: self.text.clone(), edits: self.edits.clone(), done: self.done }); } }
    // Shows an entry of the history, or the draft after its end.
    fn show_entry(&mut self, index: usize, history: &[String]) {
        self.index = Some(index);
        if let Some(line) = history.get(index) {
            self.text = line.chars().collect();
            // Undo takes a short line back one character at a time, as it was typed.
            let part = if self.several_lines() || self.text.len() > 256 { self.text.len() } else { 1 };
            self.edits = self.text.chunks(part.max(1)).enumerate().map(|(index, added)| Edit { at: index * part, removed: Vec::new(), added: added.to_vec() }).collect(); self.done = self.edits.len();
        } else if let Some(draft) = &self.draft { (self.text, self.edits, self.done) = (draft.text.clone(), draft.edits.clone(), draft.done); }
        self.cursor = self.cursor.min(self.text.len());
    }
    // The next entry in a direction that fits and was not shown yet. Repeated commands are shown once.
    fn next_entry(seen: &mut Vec<usize>, from: isize, down: bool, history: &[String], fits: impl Fn(&str) -> bool) -> isize {
        let mut index = from;
        loop {
            index += if down { 1 } else { -1 };
            let Some(line) = usize::try_from(index).ok().and_then(|index| history.get(index)) else { return index; };
            if !fits(line) { continue; }
            match seen.iter().find(|other| history[**other] == *line) {
                None => { seen.push(index as usize); return index; }
                Some(other) if *other == index as usize => return index,
                Some(_) => {}
            }
        }
    }
    fn recall(&mut self, down: bool, history: &[String]) {
        self.keep_draft();
        if !self.recalling && self.several_lines() { return self.move_line(down); }
        if !self.recalling { self.seen.clear(); }
        self.recalling = true; self.goal = None;
        let index = Self::next_entry(&mut self.seen, self.index.unwrap_or(history.len()) as isize, down, history, |_| true);
        if (0..=history.len() as isize).contains(&index) { self.show_entry(index as usize, history); self.cursor = self.text.len(); }
    }
    // F8: entries that start like the text before the cursor.
    fn recall_prefix(&mut self, down: bool, history: &[String]) {
        self.keep_draft();
        if self.prefix.is_none() {
            if self.several_lines() { return self.move_line(down); }
            self.prefix = Some(self.text[..self.cursor].to_vec()); self.seen.clear();
        }
        let prefix = self.prefix.clone().unwrap_or_default();
        let index = Self::next_entry(&mut self.seen, self.index.unwrap_or(history.len()) as isize, down, history, |line| line.chars().count() >= prefix.len() && line.chars().zip(&prefix).all(|(a, b)| same_letter(a, *b)));
        if (0..=history.len() as isize).contains(&index) { self.show_entry(index as usize, history); self.cursor = prefix.len().min(self.text.len()); }
        if self.mark.is_some() || (0..=history.len() as isize).contains(&index) { self.matched = Some((0, prefix.len())); }
    }
    // Handles a key of a running history search. Returns false if the key ended it and still has to be handled.
    fn search_key(&mut self, key: &Key, history: &[String], out: &mut String) -> bool {
        let Some(mut search) = self.search.take() else { return false; };
        match key {
            Key::SearchBack | Key::SearchForward => self.search_on(&mut search, *key == Key::SearchForward, history),
            Key::Backspace => {
                if search.pattern.pop().is_none() { out.push('\x07'); } else {
                    search.visited.pop(); let index = search.visited.last().copied().unwrap_or(history.len());
                    search.from = index as isize; search.seen.retain(|seen| *seen >= index); self.show_entry(index, history);
                    if let Some(at) = find_text(&self.text, &search.pattern) { search.failed = false; search.last_forward = search.forward; self.cursor = at; self.matched = Some((at, search.pattern.len())); }
                }
            }
            Key::Text(text) => for c in text.chars() {
                search.pattern.push(c);
                match find_text(&self.text, &search.pattern) {
                    Some(at) => { self.cursor = at; self.matched = Some((at, search.pattern.len())); }
                    None => { let forward = search.forward; self.search_on(&mut search, forward, history); }
                }
                search.visited.push(self.index.unwrap_or(history.len()));
            },
            Key::Escape => { self.matched = None; return true; }
            _ => { self.matched = None; return false; }
        }
        self.search = Some(search); true
    }
    fn search_on(&mut self, search: &mut Search, forward: bool, history: &[String]) {
        search.last_forward = forward; let pattern = &search.pattern;
        let index = Self::next_entry(&mut search.seen, search.from, forward, history, |line| find_text(&line.chars().collect::<Vec<_>>(), pattern).is_some());
        search.from = index.clamp(-1, history.len() as isize);
        search.failed = index < 0 || index >= history.len() as isize;
        if search.failed { self.matched = None; return; }
        self.show_entry(index as usize, history);
        if let Some(at) = find_text(&self.text, pattern) { self.cursor = at; self.matched = Some((at, pattern.len())); }
    }
    // Alt+. inserts the last argument of the last command, then of the ones before it.
    fn last_argument(&mut self, history: &[String], out: &mut String) {
        let (start, index) = self.argument.unwrap_or((self.cursor, history.len()));
        let Some(index) = index.checked_sub(1) else { out.push('\x07'); return; };
        self.replace(start, self.cursor, last_word(&history[index])); self.argument = Some((start, index));
    }

    // Keys --------------------------------------------------------------------------------------

    pub fn key(&mut self, key: Key, history: &[String], out: &mut String) -> Option<Line> {
        if self.search.is_some() && self.search_key(&key, history, out) { self.render(out); return None; }
        // Some keys continue what the one before them did. All others end it.
        if !matches!(key, Key::Tab | Key::BackTab) { self.tab = None; }
        if !matches!(key, Key::Up | Key::Down) { self.recalling = false; }
        if !matches!(key, Key::HistoryBack | Key::HistoryForward) && self.prefix.take().is_some() { self.matched = None; }
        if !matches!(key, Key::Up | Key::Down | Key::HistoryBack | Key::HistoryForward) { self.goal = None; }
        if !matches!(key, Key::Up | Key::Down | Key::HistoryBack | Key::HistoryForward | Key::SearchBack | Key::SearchForward) { self.index = None; self.draft = None; }
        if key != Key::LastArgument { self.argument = None; }
        let history = if self.question { &[] } else { history };
        let mut keeps_selection = false;
        match key {
            // Every typed character can be undone on its own.
            Key::Text(text) => for c in text.chars() { self.insert(vec![c], out); self.mark = None; },
            Key::Paste(text) => self.insert(text.chars().collect(), out),
            Key::NewLine if !self.question => self.replace(self.cursor, self.cursor, vec!['\n']),
            Key::LineAbove if !self.question => { let at = self.line_start(self.cursor); self.replace(at, at, vec!['\n']); self.cursor = at; }
            Key::LineBelow if !self.question => { let at = self.line_end(self.cursor); self.replace(at, at, vec!['\n']); }
            Key::Enter | Key::NewLine | Key::LineAbove | Key::LineBelow => { self.finish(out); return Some(Line::Entered(self.text())); }
            Key::Interrupt | Key::Cut if self.region().is_some() => {
                let (from, to) = self.region()?; if !self.secret { copy(&self.text[from..to], out); }
                if key == Key::Cut { self.replace(from, to, Vec::new()); }
            }
            Key::Interrupt => {
                self.matched = None; self.cursor = self.text.len(); self.render(out);
                out.push_str("\x1b[91m^C\x1b[0m\r\n"); return Some(Line::Interrupted);
            }
            Key::EndOfInput if self.text.is_empty() && !self.question => { out.push_str("\r\n"); return Some(Line::Ended); }
            Key::Backspace | Key::Delete if self.mark.is_some() => if let Some((from, to)) = self.region() { self.replace(from, to, Vec::new()); },
            Key::EndOfInput | Key::Delete if self.cursor < self.text.len() => self.replace(self.cursor, self.cursor + 1, Vec::new()),
            Key::Backspace if self.cursor > 0 => self.replace(self.cursor - 1, self.cursor, Vec::new()),
            Key::Left | Key::Right | Key::WordLeft | Key::WordRight | Key::Home | Key::End => self.cursor = self.moved(&key),
            Key::Select(key) => { self.mark.get_or_insert(self.cursor); self.cursor = self.moved(&key); keeps_selection = true; }
            Key::SelectAll => { self.mark = Some(0); self.cursor = self.text.len(); keeps_selection = true; }
            Key::EraseWord => self.replace(self.word_left(), self.cursor, Vec::new()),
            Key::EraseNextWord => self.replace(self.cursor, self.word_end(), Vec::new()),
            Key::EraseLineStart => self.replace(self.line_start(self.cursor), self.cursor, Vec::new()),
            Key::EraseLineEnd => self.replace(self.cursor, self.line_end(self.cursor), Vec::new()),
            Key::EraseToStart => self.replace(0, self.cursor, Vec::new()),
            Key::EraseToEnd => self.replace(self.cursor, self.text.len(), Vec::new()),
            Key::Escape => while self.undo() {},
            Key::Undo => if !self.undo() { out.push('\x07'); },
            Key::Redo => if !self.redo() { out.push('\x07'); },
            Key::Up | Key::Down if !self.question => self.recall(key == Key::Down, history),
            Key::HistoryBack | Key::HistoryForward if !self.question => self.recall_prefix(key == Key::HistoryForward, history),
            Key::SearchBack | Key::SearchForward if !self.question => {
                self.keep_draft(); let index = self.index.unwrap_or(history.len()); let forward = key == Key::SearchForward;
                self.search = Some(Search { forward, last_forward: forward, pattern: Vec::new(), from: index as isize, visited: vec![index], seen: Vec::new(), failed: false });
            }
            Key::LastArgument if !self.question => self.last_argument(history, out),
            Key::Tab | Key::BackTab if !self.question => {
                let back = key == Key::BackTab;
                if self.tab.is_none() { self.mark = None; self.render(out); return Some(Line::Complete { back }); }
                self.cycle(back);
            }
            Key::ClearScreen if !self.question => return Some(Line::ClearScreen),
            _ => {}
        }
        if !keeps_selection { self.mark = None; }
        self.render(out); None
    }
    fn moved(&self, key: &Key) -> usize {
        match key {
            Key::Left => self.cursor.saturating_sub(1), Key::Right => (self.cursor + 1).min(self.text.len()),
            Key::WordLeft => self.word_left(), Key::WordRight => self.next_word(),
            // The second time, to the start or end of the whole text.
            Key::Home => Some(self.line_start(self.cursor)).filter(|at| *at != self.cursor).unwrap_or(0),
            Key::End => Some(self.line_end(self.cursor)).filter(|at| *at != self.cursor).unwrap_or(self.text.len()),
            _ => self.cursor,
        }
    }
    // The line and cursor in UTF-16 code units.
    fn completion_request(&self) -> (String, usize) {
        (self.text(), self.text[..self.cursor].iter().map(|c| c.len_utf16()).sum())
    }
    fn completed(&mut self, completion: Completion, back: bool, out: &mut String) {
        let position = |units: usize| {
            let mut left = units;
            self.text.iter().position(|c| { if left == 0 { return true; } left = left.saturating_sub(c.len_utf16()); false }).unwrap_or(self.text.len())
        };
        let (start, end) = (position(completion.start), position(completion.start.saturating_add(completion.length)));
        if completion.matches.is_empty() || start > end { out.push('\x07'); return; }
        let tail = self.text[end..].to_vec(); let count = completion.matches.len();
        self.tab = Some(Tab { completion, index: if back { 0 } else { count - 1 }, start, tail });
        self.cycle(back); self.render(out);
    }
    fn cycle(&mut self, back: bool) {
        let Some(mut tab) = self.tab.take() else { return; };
        let count = tab.completion.matches.len();
        tab.index = if back { (tab.index + count - 1) % count } else { (tab.index + 1) % count };
        let choice: Vec<char> = tab.completion.matches[tab.index].chars().filter(|c| !c.is_control()).collect();
        self.replace(tab.start, self.text.len() - tab.tail.len(), choice);
        self.tab = Some(tab);
    }
}
fn same_letter(a: char, b: char) -> bool { a == b || a.to_lowercase().eq(b.to_lowercase()) }
fn find_text(text: &[char], pattern: &[char]) -> Option<usize> {
    if pattern.is_empty() { return Some(0); }
    text.windows(pattern.len()).position(|part| part.iter().zip(pattern).all(|(a, b)| same_letter(*a, *b)))
}
// The last argument of a command, with the quotes around it.
fn last_word(line: &str) -> Vec<char> {
    let (mut word, mut quote, mut ended) = (Vec::new(), None, false);
    for c in line.chars() {
        if quote.is_none() && c.is_whitespace() { ended = true; continue; }
        if std::mem::take(&mut ended) { word.clear(); }
        match quote { Some(open) if open == c => quote = None, None if matches!(c, '\'' | '"') => quote = Some(c), _ => {} }
        word.push(c);
    }
    word
}
// Asks the terminal to put text on the clipboard. The application's own setting decides whether it does.
fn copy(text: &[char], out: &mut String) {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let text: String = text.iter().collect(); out.push_str("\x1b]52;c;");
    for part in text.as_bytes().chunks(3) {
        let bits = part.iter().chain([0, 0].iter()).take(3).fold(0_usize, |bits, byte| bits << 8 | usize::from(*byte));
        for index in 0..4 { out.push(if index <= part.len() { char::from(DIGITS[bits >> (18 - 6 * index) & 63]) } else { '=' }); }
    }
    out.push('\x07');
}

pub struct Console { commands: StreamCommands, output: StreamWorker, size: TerminalSize, keys: Keys, typed: VecDeque<Key>, history: Vec<String>, column: Column, pub idle: Duration }
enum Next<T> { Finished(T), Input(StreamCommand), Event(Event) }

impl Console {
    pub fn new(commands: StreamCommands, output: StreamWorker, size: TerminalSize) -> Self {
        Self { commands, output, size, keys: Keys::default(), typed: VecDeque::new(), history: Vec::new(), column: Column::default(), idle: IDLE }
    }
    pub fn into_output(self) -> StreamWorker { self.output }

    pub async fn write(&mut self, text: &str) -> Result<(), Failure> {
        if text.is_empty() { return Ok(()); }
        self.column.follow(text);
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            let mut length = rest.len().min(PACKET_BYTES);
            while length < rest.len() && rest[length] & 0xc0 == 0x80 { length -= 1; }
            let (packet, more) = rest.split_at(length); rest = more;
            self.output.output(packet.to_vec()).await?;
        }
        Ok(())
    }
    // Text that fills its row leaves the cursor in the last column. Editing starts on the next row.
    async fn settle(&mut self) -> Result<usize, Failure> {
        let before = self.column.at;
        if before > 0 && before.is_multiple_of(usize::from(self.size.columns)) { self.write(" \r\x1b[K").await?; self.column.at = before; }
        Ok(before)
    }
    async fn text(&mut self, text: &str) -> Result<(), Failure> { let text = lines(text); self.write(&text).await }

    /// Runs the prompt until the user leaves it. `Failure::Winrm` comes with its reason.
    pub async fn run(&mut self, shell: &mut dyn Shell) -> Result<(), (Failure, Option<String>)> {
        loop {
            if self.column.at != 0 { self.write("\r\n").await.map_err(plain)?; }
            let Some(prompt) = self.prompt(shell).await? else { continue; };
            // Repeated at every prompt, as the output of a command can turn it off.
            self.write(MARK_PASTE).await.map_err(plain)?; self.text(&prompt).await.map_err(plain)?;
            let before = self.settle().await.map_err(plain)?; let mut line = LineInput::new(&prompt, before, self.size);
            loop {
                let text = match self.read_line(shell, &mut line, &prompt).await? { Line::Entered(text) => text, Line::Ended => return Ok(()), _ => break };
                let command = text.trim().trim_end_matches(';').trim_end().to_ascii_lowercase();
                if command.is_empty() { break; }
                if command.split_whitespace().next() == Some("exit") { return Ok(()); }
                // The remote computer has no screen to clear.
                if matches!(command.as_str(), "cls" | "clear" | "clear-host") { self.remember(&text); self.write(CLEAR).await.map_err(plain)?; break; }
                match self.execute(shell, &text).await? {
                    Outcome::Incomplete => {
                        let mut out = String::new(); line.resize(self.size, &mut out); line.unfinished(&mut out); self.write(&out).await.map_err(plain)?; continue;
                    }
                    Outcome::Failed(reason) => self.text(&(error_text(&reason) + "\n")).await.map_err(plain)?,
                    Outcome::Stopped | Outcome::Done => {}
                }
                self.remember(&text); break;
            }
        }
    }
    fn remember(&mut self, line: &str) {
        if line.trim().is_empty() || self.history.last().is_some_and(|last| last == line) { return; }
        if self.history.len() == HISTORY { self.history.remove(0); }
        self.history.push(line.to_owned());
    }
    // None when Ctrl+C stopped the prompt function.
    async fn prompt(&mut self, shell: &mut dyn Shell) -> Result<Option<String>, (Failure, Option<String>)> {
        let stop = CancellationToken::new(); let (events, receive) = mpsc::channel(EVENTS); let size = self.size;
        let text = self.busy(shell.prompt(size, &stop, events), &stop, receive).await?;
        Ok(if stop.is_cancelled() { None } else if text.is_empty() { Some("PS> ".into()) } else { Some(text) })
    }
    async fn execute(&mut self, shell: &mut dyn Shell, script: &str) -> Result<Outcome, (Failure, Option<String>)> {
        let stop = CancellationToken::new(); let (events, receive) = mpsc::channel(EVENTS); let size = self.size;
        self.busy(shell.execute(script, size, &stop, events), &stop, receive).await
    }
    // Waits for remote work while showing its output, answering its questions and watching for Ctrl+C.
    async fn busy<T>(&mut self, work: impl Future<Output = Result<T, String>>, stop: &CancellationToken, mut events: mpsc::Receiver<Event>) -> Result<T, (Failure, Option<String>)> {
        tokio::pin!(work);
        let mut asking: Option<(LineInput, oneshot::Sender<String>)> = None;
        loop {
            // Answer with keys typed ahead before waiting for more.
            while let Some((mut line, answer)) = asking.take() {
                let Some(key) = self.typed.pop_front() else { asking = Some((line, answer)); break; };
                // Pasted lines answer one question each.
                if let Key::Paste(text) = key {
                    for (index, part) in text.split('\n').enumerate().collect::<Vec<_>>().into_iter().rev() {
                        self.typed.push_front(Key::Text(part.into())); if index > 0 { self.typed.push_front(Key::Enter); }
                    }
                    asking = Some((line, answer)); continue;
                }
                let mut out = String::new(); let done = line.key(key, &[], &mut out); self.write(&out).await.map_err(plain)?;
                match done {
                    Some(Line::Entered(text)) => { let _ = answer.send(text); }
                    Some(Line::Interrupted) => { self.typed.clear(); stop.cancel(); }
                    _ => asking = Some((line, answer)),
                }
            }
            let next = tokio::select! { biased;
                command = async {
                    if self.typed.len() < TYPED_KEYS { self.commands.next_command().await } else { self.commands.cancelled().await; Err(Failure::Cancelled) }
                } => Next::Input(command.map_err(plain)?),
                Some(event) = events.recv() => Next::Event(event),
                result = &mut work => Next::Finished(result),
            };
            match next {
                Next::Input(StreamCommand::Resize(size)) => {
                    self.size = size;
                    if let Some((line, _)) = &mut asking { let mut out = String::new(); line.resize(size, &mut out); self.write(&out).await.map_err(plain)?; }
                }
                Next::Input(StreamCommand::Break) => {},
                Next::Input(StreamCommand::Input(bytes)) => for key in self.keys.decode(&bytes) {
                    // Ctrl+C at a question is handled by its line above.
                    if key == Key::Interrupt && asking.is_none() {
                        self.typed.clear();
                        if stop.is_cancelled() { self.text("\nWaiting for the command to stop. Close the tab to disconnect.\n").await.map_err(plain)?; }
                        else { stop.cancel(); self.text("^C\n").await.map_err(plain)?; }
                    } else { self.typed.push_back(key); }
                },
                Next::Event(event) => if let Some((line, answer)) = self.show(event, stop, &mut events).await.map_err(plain)? { asking = Some((line, answer)); },
                Next::Finished(result) => {
                    events.close();
                    while let Ok(event) = events.try_recv() { self.show(event, stop, &mut events).await.map_err(plain)?; }
                    return result.map_err(|reason| (Failure::Winrm, Some(reason)));
                }
            }
        }
    }
    // Shows text events, joined into large packets. Output after Ctrl+C is dropped.
    async fn show(&mut self, first: Event, stop: &CancellationToken, events: &mut mpsc::Receiver<Event>) -> Result<Option<(LineInput, oneshot::Sender<String>)>, Failure> {
        let mut text = String::new(); let mut question = None; let mut next = Some(first);
        while let Some(event) = next.take() {
            match event {
                Event::Text(more) => { text.push_str(&more); if text.len() < PACKET_BYTES { next = events.try_recv().ok(); } }
                Event::Ask { secret, answer } => question = Some((secret, answer)),
            }
        }
        if stop.is_cancelled() { return Ok(None); }
        self.text(&text).await?;
        let Some((secret, answer)) = question else { return Ok(None); };
        let before = self.settle().await?; Ok(Some((LineInput::question(before, self.size, secret), answer)))
    }
    async fn read_line(&mut self, shell: &mut dyn Shell, line: &mut LineInput, prompt: &str) -> Result<Line, (Failure, Option<String>)> {
        loop {
            let Some(key) = self.typed.pop_front() else {
                match tokio::time::timeout(self.idle, self.commands.next_command()).await {
                    Ok(command) => match command.map_err(plain)? {
                        StreamCommand::Resize(size) => { self.size = size; let mut out = String::new(); line.resize(size, &mut out); self.write(&out).await.map_err(plain)?; }
                        StreamCommand::Input(bytes) => self.typed.extend(self.keys.decode(&bytes)),
                        StreamCommand::Break => {},
                    },
                    Err(_) => self.keep_alive(shell).await?,
                }
                continue;
            };
            let mut out = String::new(); let done = line.key(key, &self.history, &mut out);
            // The line editor places its own output; column only matters at the next prompt.
            self.write(&out).await.map_err(plain)?;
            match done {
                None => {}
                Some(Line::Complete { back }) => {
                    let (text, cursor) = line.completion_request(); let stop = CancellationToken::new(); let (_keep, receive) = mpsc::channel(1);
                    let completion = self.busy(shell.complete(&text, cursor, &stop), &stop, receive).await?;
                    if stop.is_cancelled() { self.column.at = 0; return Ok(Line::Interrupted); }
                    let mut out = String::new(); line.resize(self.size, &mut out); line.completed(completion, back, &mut out); self.write(&out).await.map_err(plain)?;
                }
                Some(Line::ClearScreen) => {
                    self.write(CLEAR).await.map_err(plain)?; self.text(prompt).await.map_err(plain)?;
                    let before = self.settle().await.map_err(plain)?;
                    let mut out = String::new(); line.restart(before, self.size, &mut out); self.write(&out).await.map_err(plain)?;
                }
                Some(done) => { self.column.at = 0; return Ok(done); }
            }
        }
    }
    async fn keep_alive(&mut self, shell: &mut dyn Shell) -> Result<(), (Failure, Option<String>)> {
        let stop = CancellationToken::new(); let (events, mut unseen) = mpsc::channel(EVENTS); let size = self.size;
        let work = shell.prompt(size, &stop, events); tokio::pin!(work);
        loop {
            tokio::select! { biased;
                _ = self.commands.cancelled() => return Err(plain(Failure::Cancelled)),
                Some(_) = unseen.recv() => {},
                result = &mut work => return result.map(|_| ()).map_err(|reason| (Failure::Winrm, Some(reason))),
            }
        }
    }
}
fn plain(failure: Failure) -> (Failure, Option<String>) { (failure, None) }
pub fn error_text(text: &str) -> String { format!("\x1b[91m{}\x1b[0m\n", text.trim_end()) }
// Terminals need a carriage return with every line feed.
fn lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32); let mut previous = '\0';
    for c in text.chars() { if c == '\n' && previous != '\r' { out.push('\r'); } out.push(c); previous = c; }
    out
}
