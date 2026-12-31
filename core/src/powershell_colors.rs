//! Colors PowerShell text the way PSReadLine does while it is typed.
//!
//! PSReadLine asks PowerShell's parser. Asking the server at every key would be slow and fill
//! its logs with half-typed commands, so this follows the parser's rules closely enough for
//! coloring. Whether a command is finished is never decided here: the server does that.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color { #[default] Plain, Command, Comment, Keyword, Text, Operator, Variable, Parameter, Type, Number, Member }

/// The color of every character, and whether the text has an error as it stands. A command
/// that is not finished yet counts as one.
pub fn colors(text: &[char]) -> (Vec<Color>, bool) {
    let mut painter = Painter { text, at: 0, colors: vec![Color::Plain; text.len()], stack: vec![Frame::new(Kind::Block, '\0', Color::Plain)], error: false, workflow: false, depth: 0 };
    while painter.at < text.len() { painter.token(); }
    let open = painter.stack.len() > 1 || painter.stack[0].wanting();
    (painter.colors, painter.error || open)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind { Block, Switch, Class, Enum, Paren, Loop, Hash, Index, Type, Arguments, Attribute }
// What the parser looks for next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// A statement or a command.
    Start,
    /// The value of an assignment, the command after a pipe, or the name after & and the dot.
    Assigned, Pipe, Name,
    /// The arguments of a command.
    Command,
    /// An expression: an operand, or what can follow one.
    Operand, Value,
    /// A cast or attribute was closed; an operand can follow.
    Cast,
    /// After a keyword: a condition or block, only a block, or a name of its own.
    Condition, Body, Title, Label,
    /// The key of a hashtable.
    Key,
}
struct Frame {
    kind: Kind, close: char, state: State, base: Color, member: bool,
    /// What the next block or name belongs to.
    body: Kind, title: Color,
    /// `try` and `do` need another block or a condition after theirs.
    clause: Option<Clause>,
    /// A comma, redirection or `-Name:` needs something after it.
    wants: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Clause { Try, Do }
impl Frame {
    fn new(kind: Kind, close: char, base: Color) -> Self {
        let state = match kind { Kind::Hash => State::Key, Kind::Index | Kind::Arguments | Kind::Attribute => State::Operand, _ => State::Start };
        Self { kind, close, state, base, member: false, body: Kind::Block, title: Color::Plain, clause: None, wants: false }
    }
    fn wanting(&self) -> bool { self.wants || self.clause.is_some() || matches!(self.state, State::Assigned | State::Pipe | State::Name | State::Operand | State::Condition | State::Body | State::Title) }
}
struct Painter<'a> { text: &'a [char], at: usize, colors: Vec<Color>, stack: Vec<Frame>, error: bool, workflow: bool, depth: usize }

const MAX_DEPTH: usize = 50;
const DASH: [char; 4] = ['-', '\u{2013}', '\u{2014}', '\u{2015}'];
const SINGLE: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];
const DOUBLE: [char; 4] = ['"', '\u{201c}', '\u{201d}', '\u{201e}'];
const UNARY: [&str; 6] = ["not", "bnot", "join", "split", "csplit", "isplit"];
const BINARY: [&str; 22] = ["and", "or", "xor", "band", "bor", "bxor", "shl", "shr", "is", "isnot", "as", "f", "join", "split", "eq", "ne", "ge", "gt", "le", "lt", "in", "notin"];
const MATCHING: [&str; 7] = ["like", "notlike", "match", "notmatch", "replace", "contains", "notcontains"];
const KEYWORDS: [&str; 37] = ["begin", "break", "catch", "class", "configuration", "continue", "data", "define", "do", "dynamicparam", "else", "elseif", "end", "enum", "exit", "filter",
    "finally", "for", "foreach", "from", "function", "hidden", "if", "in", "param", "process", "return", "static", "switch", "throw", "trap", "try", "until", "using", "var", "while", "workflow"];

// Ends a word in any mode.
fn ends_word(c: char) -> bool { c.is_whitespace() || matches!(c, '{' | '}' | '(' | ')' | ';' | ',' | '|' | '&' | '<' | '>') }
fn name_char(c: char) -> bool { c.is_alphanumeric() || c == '_' }
fn is_operator(name: &str) -> bool {
    let name = name.to_ascii_lowercase(); let known = |name: &str| BINARY[14..].contains(&name) || MATCHING.contains(&name) || name == "split";
    BINARY.contains(&name.as_str()) || known(&name) || name.strip_prefix(['c', 'i']).is_some_and(known)
}

impl Painter<'_> {
    fn peek(&self, ahead: usize) -> char { self.text.get(self.at + ahead).copied().unwrap_or('\0') }
    fn frame(&mut self) -> &mut Frame { self.stack.last_mut().expect("the outer frame is never closed") }
    fn paint(&mut self, length: usize, color: Color) {
        let end = (self.at + length).min(self.text.len());
        self.colors[self.at..end].fill(color); self.at = end;
    }
    fn take(&mut self, length: usize, color: Color, next: State) { self.paint(length, color); self.frame().state = next; }
    fn open(&mut self, length: usize, kind: Kind, close: char, after: State) {
        self.frame().state = after; let base = self.frame().base;
        self.paint(length, Color::Plain); self.stack.push(Frame::new(kind, close, base));
    }
    fn word(&self, from: usize, part: impl Fn(char) -> bool) -> usize { self.text[from.min(self.text.len())..].iter().take_while(|c| part(**c)).count() }
    fn string(&self, from: usize, length: usize) -> String { self.text[from..from + length].iter().collect() }

    fn token(&mut self) {
        let (c, next) = (self.peek(0), self.peek(1)); let Frame { kind, state, base, .. } = *self.frame();
        // Space and line ends.
        if c == '\n' {
            self.paint(1, base);
            let ended = match (kind, state) {
                (Kind::Index | Kind::Type | Kind::Arguments | Kind::Attribute, _) | (_, State::Assigned | State::Pipe | State::Operand | State::Condition | State::Body | State::Title | State::Name) => None,
                (Kind::Hash, _) => Some(State::Key), (_, State::Cast) => None, _ => Some(State::Start),
            };
            if let Some(state) = ended && !self.frame().wants { self.frame().state = state; }
            return;
        }
        if c.is_whitespace() { self.paint(1, base); return; }
        if c == '`' && (next == '\n' || next == '\0') { if next == '\0' { self.error = true; } self.paint(2, Color::Plain); return; }
        if c == '#' { let length = self.word(self.at, |c| c != '\n'); self.paint(length, Color::Comment); return; }
        if c == '<' && next == '#' {
            let end = (self.at + 2..self.text.len()).find(|at| self.text[*at..].starts_with(&['#', '>']));
            if end.is_none() { self.error = true; }
            self.paint(end.map_or(self.text.len(), |end| end + 2) - self.at, Color::Comment); return;
        }
        if kind == Kind::Type { return self.type_name(c); }
        let wanted = std::mem::take(&mut self.frame().wants);
        // Brackets.
        match c {
            ')' | '}' | ']' if c != ']' || kind == Kind::Index => { self.close(c); return; }
            '(' => {
                let (kind, after) = match state {
                    State::Condition if self.frame().clause == Some(Clause::Do) => { self.frame().clause = None; (Kind::Loop, State::Start) }
                    State::Condition => (Kind::Loop, State::Body), State::Title => (Kind::Paren, State::Body), State::Body => (Kind::Paren, State::Start),
                    State::Value if self.touching() => (Kind::Arguments, State::Value),
                    State::Command if self.frame().member && self.touching() => (Kind::Arguments, State::Command),
                    State::Command | State::Name => (Kind::Paren, State::Command), _ => (Kind::Paren, State::Value),
                };
                let member = std::mem::take(&mut self.frame().member); if state == State::Value && !member && kind == Kind::Arguments { self.error = true; }
                self.open(1, kind, ')', after); return;
            }
            '{' => {
                let (inner, after) = match state {
                    State::Command | State::Name => (Kind::Block, State::Command),
                    State::Condition | State::Body | State::Title => (self.frame().body, State::Start),
                    _ if kind == Kind::Class => (Kind::Block, State::Start),
                    State::Value if kind == Kind::Switch => (Kind::Block, State::Start),
                    _ => (Kind::Block, State::Value),
                };
                self.open(1, inner, '}', after); return;
            }
            '@' if next == '(' => { let after = self.after_operand(); self.open(2, Kind::Block, ')', after); return; }
            '$' if next == '(' => { let after = self.after_operand(); self.open(2, Kind::Block, ')', after); return; }
            '@' if next == '{' => { let after = self.after_operand(); self.open(2, Kind::Hash, '}', after); return; }
            _ => {}
        }
        // Separators.
        match c {
            ';' => { if self.frame().wanting() { self.error = true; } let next = if kind == Kind::Hash { State::Key } else { State::Start }; return self.take(1, Color::Plain, next); }
            '|' if next == '|' => { self.error = true; return self.take(2, Color::Operator, State::Pipe); }
            '&' if next == '&' => { self.error = true; return self.take(2, Color::Operator, State::Pipe); }
            '|' => { if matches!(state, State::Start | State::Assigned | State::Pipe | State::Operand) { self.error = true; } return self.take(1, Color::Plain, State::Pipe); }
            '&' if matches!(state, State::Start | State::Assigned | State::Pipe | State::Operand) => return self.take(1, Color::Plain, State::Name),
            '&' => { self.error = true; return self.take(1, Color::Plain, State::Name); }
            ',' => { let next = if state == State::Command { State::Command } else { State::Operand }; self.take(1, Color::Operator, next); self.frame().wants = true; return; }
            '<' | '>' => return self.redirection(0),
            _ => {}
        }
        if matches!(c, '1'..='6' | '*') && next == '>' && !matches!(state, State::Operand) { return self.redirection(1); }
        // Quotes and variables. Two values in a row are an error.
        let after = self.at.checked_sub(1).map(|at| self.text[at]);
        if state == State::Value && !wanted && !matches!(after, Some('.' | ':')) && (c == '$' || SINGLE.contains(&c) || DOUBLE.contains(&c)) && matches!(kind, Kind::Block | Kind::Paren | Kind::Arguments | Kind::Index) { self.error = true; }
        if c == '@' && (SINGLE.contains(&next) || DOUBLE.contains(&next)) && self.here_string(next) { return; }
        if SINGLE.contains(&c) || DOUBLE.contains(&c) {
            let after = self.after_operand();
            if SINGLE.contains(&c) { self.single(Color::Text); } else { self.double(Color::Text); }
            self.frame().state = after; return;
        }
        if (c == '$' || c == '@') && let Some(length) = self.variable(self.at, c == '@') {
            let after = self.after_operand(); let last = self.text[self.at + length - 1]; if last == ':' || self.peek(1) == '{' && last != '}' { self.error = true; } return self.take(length, Color::Variable, after);
        }
        match state {
            State::Command => self.argument(c, next),
            // The file after a redirection.
            State::Value if wanted => self.generic(Color::Plain),
            State::Value => self.after_value(c, next),
            State::Key => {
                if c == '=' { return self.take(1, Color::Operator, State::Assigned); }
                let length = self.word(self.at, |c| !ends_word(c) && c != '=').max(1); let color = if self.number(self.at) == Some(length) { Color::Number } else { Color::Member }; self.paint(length, color);
            }
            State::Title => {
                let length = self.word(self.at, |c| !ends_word(c)).max(1); let color = self.frame().title; self.take(length, color, State::Body);
            }
            State::Label => { let length = self.word(self.at, |c| !ends_word(c)).max(1); let mut color = self.frame().title;
                if color == Color::Keyword { self.frame().title = Color::Plain; if !["namespace", "module", "assembly", "command", "type"].contains(&self.string(self.at, length).to_ascii_lowercase().as_str()) { self.error = true; color = Color::Command; } }
                self.take(length, color, State::Label);
            }
            State::Body if self.frame().title != Color::Plain => { let length = self.word(self.at, |c| !ends_word(c)).max(1); let color = if c == ':' { Color::Plain } else { self.frame().title }; self.paint(length, color); }
            State::Condition if DASH.contains(&c) => { let length = 1 + self.word(self.at + 1, |c| !ends_word(c)); self.paint(length, Color::Parameter); }
            _ => self.operand(c, next, state),
        }
    }
    // Whether the previous character belongs to the same expression.
    fn touching(&self) -> bool { self.at > 0 && !self.text[self.at - 1].is_whitespace() }
    fn after_operand(&mut self) -> State {
        let kind = self.frame().kind;
        match self.frame().state { State::Command | State::Name => State::Command, State::Key if kind == Kind::Hash => State::Key, State::Body => State::Body, _ => State::Value }
    }
    fn close(&mut self, c: char) {
        if self.stack.len() == 1 || self.frame().close != c { self.error = true; return self.paint(1, Color::Plain); }
        let empty = matches!(self.frame().kind, Kind::Arguments | Kind::Attribute) && !self.frame().wants;
        if self.frame().wanting() && !empty { self.error = true; }
        let bare = self.frame().kind == Kind::Paren && self.text[..self.at].iter().rfind(|c| !c.is_whitespace()) == Some(&'(');
        self.stack.pop(); if bare && matches!(self.frame().state, State::Value | State::Command) { self.error = true; }
        self.paint(1, Color::Plain);
    }
    fn redirection(&mut self, from: usize) {
        let mut length = from + 1; if self.peek(length) == '>' { length += 1; }
        if self.peek(length) == '&' && matches!(self.peek(length + 1), '1' | '2') { length += 2; } else { self.frame().wants = true; }
        self.paint(length, Color::Plain);
    }
    // The length of a variable at a position, or None if a lone sign stands there.
    fn variable(&self, at: usize, splat: bool) -> Option<usize> {
        let c = |ahead: usize| self.text.get(at + ahead).copied().unwrap_or('\0');
        if !splat && c(1) == '{' { return Some(self.text[at..].iter().position(|c| *c == '}').map_or(self.text.len() - at, |end| end + 1)); }
        if !splat && matches!(c(1), '$' | '^' | '?') { return Some(2); }
        let mut length = 1;
        loop {
            match c(length) { ':' if length > 1 && c(length + 1) != ':' && !self.text[at..at + length].contains(&':') => length += 1, '?' if !splat => length += 1, x if name_char(x) => length += 1, _ => break }
        }
        (length > 1).then_some(length)
    }
    // The length of a number that ends at the end of a word or expression.
    fn number(&self, at: usize) -> Option<usize> {
        let c = |ahead: usize| self.text.get(at + ahead).copied().unwrap_or('\0').to_ascii_lowercase();
        let digits = |from: usize| self.word(at + from, |c| c.is_ascii_digit());
        let mut length;
        if c(0) == '0' && c(1) == 'x' {
            length = 2 + self.word(at + 2, |c| c.is_ascii_hexdigit()); if length == 2 { return None; }
        } else {
            length = digits(0);
            if c(length) == '.' && c(length + 1) != '.' && (length > 0 || digits(1) > 0) { length += 1 + digits(length + 1); }
            if length == 0 { return None; }
            if c(length) == 'e' { let sign = usize::from(matches!(c(length + 1), '+' | '-')); if digits(length + 1 + sign) > 0 { length += 1 + sign + digits(length + 1 + sign); } }
        }
        if matches!(c(length), 'l' | 'd') { length += 1; }
        if matches!(c(length), 'k' | 'm' | 'g' | 't' | 'p') && c(length + 1) == 'b' { length += 2; }
        Some(length)
    }

    fn operand(&mut self, c: char, next: char, state: State) {
        let kind = self.frame().kind; let command = matches!(state, State::Start | State::Assigned | State::Pipe | State::Name) && kind != Kind::Switch;
        if state == State::Name { self.generic(Color::Command); self.frame().state = State::Command; return; }
        if c == '[' && next != '\0' { let after = if state == State::Body { State::Body } else { State::Cast }; return self.open(1, Kind::Type, ']', after); }
        // A minus sign directly before a number belongs to it.
        let sign = usize::from(DASH.contains(&c));
        if let Some(length) = self.number(self.at + sign) {
            let length = length + sign; let end = self.text.get(self.at + length).copied().unwrap_or(' ');
            if ends_word(end) || matches!(end, '+' | '-' | '*' | '/' | '%' | '.' | '=' | ']' | '[') || DASH.contains(&end) { return self.take(length, Color::Number, State::Value); }
        }
        if state == State::Cast && (c == '.' || c == ':' || c == '=' || sign == 1 && is_operator(&self.string(self.at + 1, self.word(self.at + 1, char::is_alphabetic)))) { return self.after_value(c, next); }
        if sign == 1 || c == '+' {
            if next == c { return self.take(2, Color::Operator, State::Operand); }
            let length = self.word(self.at + 1, char::is_alphabetic); let name = self.string(self.at + 1, length).to_ascii_lowercase();
            if length == 0 || c == '+' { return self.take(1, Color::Operator, State::Operand); }
            if UNARY.contains(&name.as_str()) { return self.take(1 + length, Color::Operator, State::Operand); }
            if is_operator(&name) { self.error |= !command; return self.take(1 + length, Color::Operator, if command { State::Command } else { State::Operand }); }
            if !command { self.error = true; return self.paint(1 + length, Color::Parameter); }
        }
        if c == '!' { return self.take(1, Color::Operator, State::Operand); }
        if c == '.' && command && (next.is_whitespace() || next == '$' || next == '(' || next == '\0' || SINGLE.contains(&next) || DOUBLE.contains(&next)) { return self.take(1, Color::Plain, State::Name); }
        if c == ':' && state == State::Start {
            let length = 1 + self.word(self.at + 1, name_char); let rest = self.at + length + self.word(self.at + length, char::is_whitespace);
            let loops = ["for", "foreach", "while", "do", "switch"].contains(&self.string(rest, self.word(rest, name_char)).to_ascii_lowercase().as_str());
            if loops { return self.paint(length, Color::Plain); }
        }
        if matches!(state, State::Start | State::Assigned | State::Cast) && kind != Kind::Hash && self.keyword() { return; }
        match kind {
            Kind::Switch if state == State::Start => { self.generic(Color::Plain); self.frame().state = State::Value; }
            Kind::Attribute | Kind::Class | Kind::Enum if c != '[' => {
                let color = if kind == Kind::Class { Color::Plain } else { Color::Member };
                let length = self.word(self.at, name_char).max(1); self.take(length, color, State::Value); self.frame().member = true;
            }
            _ => { if !command || matches!(c, ']' | '=' | '[' | '@') { self.error = true; } self.generic(Color::Command); self.frame().state = State::Command; }
        }
    }
    fn keyword(&mut self) -> bool {
        let length = self.word(self.at, name_char); let end = self.peek(length); let name = self.string(self.at, length).to_ascii_lowercase();
        let kind = self.frame().kind; let known = KEYWORDS.contains(&name.as_str()) || (self.workflow && ["parallel", "sequence", "inlinescript"].contains(&name.as_str()));
        if length == 0 || !known || !(ends_word(end) || end == '\0' || end == '[' && name != "in") { return false; }
        if matches!(name.as_str(), "in" | "from" | "define" | "var") && kind != Kind::Loop { return name != "in" && { self.take(length, Color::Keyword, State::Value); self.error = true; true }; }
        let next_mark = self.text[self.at + length..].iter().find(|c| !c.is_whitespace());
        if name == "param" && next_mark != Some(&'(') { return false; }
        if matches!(name.as_str(), "static" | "hidden") && kind != Kind::Class { return false; }
        let next = match name.as_str() {
            "if" | "elseif" | "while" | "for" | "foreach" | "switch" | "until" => State::Condition,
            "else" | "try" | "catch" | "finally" | "trap" | "do" | "begin" | "process" | "end" | "dynamicparam" | "param" => State::Body,
            "data" | "function" | "filter" | "workflow" | "class" | "enum" | "configuration" => State::Title,
            "break" | "continue" | "using" => State::Label,
            "parallel" | "sequence" | "inlinescript" => State::Body,
            _ => State::Start,
        };
        self.take(length, Color::Keyword, next); self.workflow |= name == "workflow";
        let frame = self.frame(); let clause = frame.clause;
        frame.body = match name.as_str() { "switch" => Kind::Switch, "class" => Kind::Class, "enum" => Kind::Enum, _ => Kind::Block };
        frame.title = match name.as_str() { "class" => Color::Type, "enum" | "data" | "break" | "continue" => Color::Member, "using" => Color::Keyword, _ => Color::Plain };
        frame.clause = match name.as_str() { "try" => Some(Clause::Try), "do" => Some(Clause::Do), "while" | "until" if clause == Some(Clause::Do) => clause, _ => None };
        frame.wants = name == "using";
        true
    }
    // What can follow an operand.
    fn after_value(&mut self, c: char, next: char) {
        let pair = |a, b| c == a && next == b;
        if pair(':', ':') || c == '.' && next != '.' {
            let length = if c == ':' { 2 } else { 1 };
            self.paint(length, Color::Plain);
            return self.member();
        }
        if c == '[' && self.touching() { return self.open(1, Kind::Index, ']', State::Value); }
        if c == '[' { return self.open(1, Kind::Index, ']', State::Value); }
        if pair('.', '.') { return self.take(2, Color::Operator, State::Operand); }
        if pair('+', '+') || pair('-', '-') { return self.paint(2, Color::Operator); }
        if matches!(c, '=' | '+' | '-' | '*' | '/' | '%') && next == '=' && c != '=' { return self.take(2, Color::Operator, State::Assigned); }
        if c == '=' { return self.take(1, Color::Operator, State::Assigned); }
        if DASH.contains(&c) {
            let length = self.word(self.at + 1, char::is_alphabetic);
            if length > 0 && is_operator(&self.string(self.at + 1, length)) { return self.take(1 + length, Color::Operator, State::Operand); }
            if length > 0 { self.error = true; return self.paint(1 + length, Color::Parameter); }
        }
        if matches!(c, '+' | '*' | '/' | '%') || DASH.contains(&c) { return self.take(1, Color::Operator, State::Operand); }
        if self.frame().kind == Kind::Loop && matches!(c, 'i' | 'I') && matches!(next, 'n' | 'N') && !name_char(self.peek(2)) { return self.take(2, Color::Keyword, State::Start); }
        if matches!(self.frame().kind, Kind::Class | Kind::Enum) { let length = self.word(self.at, name_char).max(1); self.frame().member = true; return self.paint(length, Color::Plain); }
        self.error = true;
        if let Some(length) = self.number(self.at) && (ends_word(self.peek(length)) || self.peek(length) == '\0') { return self.paint(length, Color::Number); }
        // The parser starts over with a new statement.
        self.frame().state = State::Start; if self.keyword() { return; }
        self.generic(Color::Command); self.frame().state = State::Command;
    }
    // The name after a dot or two colons.
    fn member(&mut self) {
        let blank = self.word(self.at, char::is_whitespace); if self.text[self.at..self.at + blank].contains(&'\n') { let base = self.frame().base; self.paint(blank, base); }
        let length = self.word(self.at, name_char);
        if length > 0 { let color = if self.number(self.at) == Some(length) { Color::Number } else { Color::Member }; self.paint(length, color); }
        else if self.peek(0) == '\0' { self.error = true; }
        self.frame().member = true; if self.frame().state == State::Cast { self.frame().state = State::Value; }
    }
    fn argument(&mut self, c: char, next: char) {
        if self.touching() && self.at > 0 {
            // Members and indexes directly after a variable, bracket or string.
            let after = self.colors[self.at - 1]; let previous = self.text[self.at - 1];
            let value = after == Color::Variable || matches!(previous, ')' | '}' | ']') || after == Color::Member;
            if value && c == '.' && next != '.' { self.paint(1, Color::Plain); return self.member(); }
            if value && c == ':' && next == ':' { self.paint(2, Color::Plain); return self.member(); }
            if value && c == '[' { return self.open(1, Kind::Index, ']', State::Command); }
        }
        if DASH.contains(&c) && (next.is_alphabetic() || next == '_' || next == '?') {
            let length = 1 + self.word(self.at + 1, |c| !ends_word(c) && !matches!(c, '.' | '[' | ':'));
            if !self.text[self.at..self.at + length].iter().any(|c| SINGLE.contains(c) || DOUBLE.contains(c)) {
                let colon = usize::from(self.peek(length) == ':'); self.paint(length + colon, Color::Parameter); self.frame().wants = colon == 1; return;
            }
        }
        if let Some(length) = self.number(self.at) {
            let end = self.peek(length);
            if ends_word(end) || end == '\0' { return self.paint(length, Color::Number); }
        }
        if DASH.contains(&c) && next == c && (ends_word(self.peek(2)) || self.peek(2) == '\0') { return self.paint(2, Color::Operator); }
        if c == '@' { self.error = true; }
        let color = if DASH.contains(&c) && DASH.contains(&next) { Color::Parameter } else { Color::Plain };
        self.generic(color);
    }
    // A bare word, which can hold quotes and variables.
    fn generic(&mut self, color: Color) {
        let start = self.at;
        while self.at < self.text.len() {
            let c = self.text[self.at];
            if ends_word(c) { break; }
            if c == '`' { self.paint(2, color); continue; }
            if c == '$' && self.peek(1) == '(' {
                self.nested(color); continue;
            }
            if c == '$' && let Some(length) = self.variable(self.at, false) { self.paint(length, Color::Variable); continue; }
            if (SINGLE.contains(&c) || DOUBLE.contains(&c)) && self.at > start { if SINGLE.contains(&c) { self.single(color); } else { self.double(color); } continue; }
            self.paint(1, color);
        }
        if self.at == start { self.paint(1, color); }
    }

    fn single(&mut self, color: Color) {
        let mut end = self.at + 1;
        loop {
            match self.text.get(end) {
                None => { self.error = true; break; }
                Some(c) if SINGLE.contains(c) => { end += 1; if self.text.get(end).is_some_and(|c| SINGLE.contains(c)) { end += 1; } else { break; } }
                Some(_) => end += 1,
            }
        }
        self.paint(end - self.at, color);
    }
    fn double(&mut self, color: Color) {
        self.paint(1, color);
        while self.at < self.text.len() {
            let (c, next) = (self.peek(0), self.peek(1));
            if DOUBLE.contains(&c) { if DOUBLE.contains(&next) { self.paint(2, color); continue; } self.paint(1, color); return; }
            self.expandable(c, next, color);
        }
        self.error = true;
    }
    fn expandable(&mut self, c: char, next: char, color: Color) {
        if c == '`' { return self.paint(2, color); }
        if c == '$' && next == '(' { return self.nested(color); }
        if c == '$' && let Some(length) = self.variable(self.at, false) { return self.paint(length, Color::Variable); }
        self.paint(1, color);
    }
    // $( ) inside a string. Runs to its closing bracket.
    fn nested(&mut self, base: Color) {
        // Strings in strings are the only recursion here.
        if self.depth == MAX_DEPTH { self.error = true; return self.paint(self.text.len(), base); }
        self.depth += 1;
        let depth = self.stack.len(); let mut frame = Frame::new(Kind::Block, ')', base); frame.base = base;
        self.paint(2, Color::Plain); self.stack.push(frame);
        while self.at < self.text.len() && self.stack.len() > depth { self.token(); }
        self.depth -= 1;
    }
    // Only a line end after the quote starts one.
    fn here_string(&mut self, quote: char) -> bool {
        let blank = self.word(self.at + 2, |c| c == ' ' || c == '\t'); let start = self.at + 2 + blank;
        if self.text.get(start).is_some_and(|c| *c != '\n') { return false; }
        let after = self.after_operand(); let single = SINGLE.contains(&quote); let ends = |c: char| if single { SINGLE.contains(&c) } else { DOUBLE.contains(&c) };
        self.paint(start - self.at, Color::Text);
        while self.at < self.text.len() {
            let c = self.peek(0);
            if c == '\n' && ends(self.peek(1)) && self.peek(2) == '@' { self.take(3, Color::Text, after); return true; }
            if single { self.paint(1, Color::Text); } else { self.expandable(c, self.peek(1), Color::Text); }
        }
        self.error = true; self.frame().state = after; true
    }

    fn type_name(&mut self, c: char) {
        match c {
            ']' => self.close(c),
            '[' => self.open(1, Kind::Type, ']', State::Start),
            '(' => self.open(1, Kind::Attribute, ')', State::Start),
            ',' => self.paint(1, Color::Operator),
            _ => { let length = self.word(self.at, |c| name_char(c) || matches!(c, '.' | '`' | '+' | '\\' | '=')); if length == 0 { self.error = true; } self.paint(length.max(1), Color::Type); }
        }
    }
}
