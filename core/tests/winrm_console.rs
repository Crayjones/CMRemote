//! The WinRM console without a server: `Fake` stands in for the remote PowerShell and
//! `Screen` for the terminal that shows the bytes.
use async_trait::async_trait;
use remotemanager_core::ssh::{Failure, console::{Completion, Console, Event, Key, Keys, Line, LineInput, Outcome, Shell}, powershell_colors::{Color, colors}, stream::{self, StreamControl, TerminalSize}};
use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, thread, time::{Duration, Instant}};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use unicode_width::UnicodeWidthChar;

// Terminal --------------------------------------------------------------------------------------

/// Enough of a terminal for the editor's output: delayed wrapping, scrolling, wide characters and colors.
#[derive(Clone, Debug, PartialEq)]
struct Cell { c: char, color: String }
struct Screen { rows: Vec<Vec<Cell>>, top: usize, row: usize, column: usize, wrap: bool, height: usize, width: usize, color: String }
const WIDE: char = '\0'; // the second cell of a wide character
fn empty(width: usize) -> Vec<Cell> { vec![Cell { c: ' ', color: String::new() }; width] }
impl Screen {
    fn new(height: usize, width: usize) -> Self { Self { rows: vec![empty(width); height], top: 0, row: 0, column: 0, wrap: false, height, width, color: String::new() } }
    fn text(&self, row: usize) -> String { self.rows[row].iter().map(|cell| cell.c).collect() }
    fn down(&mut self) {
        self.row += 1;
        if self.row >= self.rows.len() { self.rows.push(empty(self.width)); }
        if self.row >= self.top + self.height { self.top += 1; }
    }
    fn write(&mut self, text: &str) {
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match c {
                '\r' => { self.column = 0; self.wrap = false; }
                '\n' => { self.down(); self.wrap = false; }
                '\x07' => {}
                '\x1b' => {
                    assert_eq!(chars.next(), Some('[')); let mut number = String::new();
                    let end = loop { let c = chars.next().unwrap(); if c.is_ascii_digit() || c == ';' { number.push(c); } else { break c; } };
                    let count: usize = number.parse().unwrap_or(1);
                    match (end, number.as_str()) {
                        ('H', at) => {
                            let (row, column) = at.split_once(';').map_or((1, 1), |(row, column)| (row.parse().unwrap(), column.parse().unwrap()));
                            assert!(row <= self.height && column <= self.width); self.row = self.top + row - 1; self.column = column - 1; self.wrap = false;
                        }
                        ('A', _) => { assert!(self.row >= self.top + count, "moved above the screen"); self.row -= count; self.wrap = false; }
                        ('B', _) => { assert!(self.row + count < self.top + self.height, "moved below the screen"); self.row += count; self.wrap = false; }
                        ('G', _) => { assert!(count <= self.width); self.column = count - 1; self.wrap = false; }
                        ('K', "") => { let blank = empty(self.width - self.column); self.rows[self.row].splice(self.column.., blank); }
                        ('J', "") => { let blank = empty(self.width - self.column); self.rows[self.row].splice(self.column.., blank); let next = self.row + 1; for row in &mut self.rows[next..] { *row = empty(self.width); } self.wrap = false; }
                        ('m', "0") => self.color.clear(), ('m', color) => self.color = color.to_owned(),
                        other => panic!("unexpected sequence {other:?}"),
                    }
                }
                c => {
                    let width = c.width().unwrap();
                    if self.wrap || self.column + width > self.width { self.down(); self.column = 0; self.wrap = false; }
                    self.rows[self.row][self.column] = Cell { c, color: self.color.clone() };
                    if width == 2 { self.rows[self.row][self.column + 1] = Cell { c: WIDE, color: self.color.clone() }; }
                    self.column += width;
                    if self.column == self.width { self.column -= 1; self.wrap = true; }
                }
            }
        }
    }
}

struct Random(u64);
impl Random {
    fn next(&mut self, limit: usize) -> usize { self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((self.0 >> 33) as usize) % limit }
}

#[test]
fn the_screen_always_shows_the_text_and_cursor() {
    let mut random = Random(7); let history = ["'one'", "{\n  $a\n}", "Get-Item 'x'"].map(String::from);
    for round in 0..500 {
        // Every other round uses a screen that the text outgrows.
        let tall = round % 2 == 1; let height = if tall { 1 + random.next(6) } else { 90 }; let width = if tall { 2 + random.next(20) } else { 8 + random.next(20) };
        let prompt = "p".repeat(random.next(12)) + "> "; let mut screen = Screen::new(height, width);
        // Start anywhere, also at the bottom, so that growing text scrolls the screen. '#' marks earlier output.
        for _ in 0..random.next(height * 2) { screen.write("#\r\n"); }
        screen.write(&prompt); if prompt.len().is_multiple_of(width) { screen.write(" \r\x1b[K"); }
        let mut line = LineInput::new(&prompt, prompt.len(), size(height, width)); let mut view = View { prompt, first: screen.row, tallest: 0, round };
        for _ in 0..60 {
            let words = ["a", " ", "'", "$a", "漢", "é", "{", "}", "if", "\n", "\n", "# "]; let count = 1 + random.next(8);
            let mut typed = |kinds| (0..count).map(|_| words[random.next(kinds)]).collect::<String>();
            let (text, paste) = (typed(9), typed(12)); let long = line.text().chars().count() > 90;
            let keys = [Key::Backspace, Key::Delete, Key::Left, Key::Right, Key::Up, Key::Down, Key::Home, Key::End, Key::WordLeft, Key::WordRight, Key::Undo, Key::Redo, Key::NewLine, Key::LineAbove, Key::LineBelow,
                Key::EraseWord, Key::EraseNextWord, Key::EraseLineEnd, Key::HistoryBack, Key::LastArgument, Key::Select(Box::new(Key::WordLeft)), Key::Select(Box::new(Key::Right)), Key::Select(Box::new(Key::Home)), Key::SelectAll, Key::Escape, Key::EraseToStart, Key::EraseToEnd];
            let key = match random.next(20) { 0..=5 if !long => Key::Text(text), 6..=8 if !long => Key::Paste(paste), 9..=18 => keys[random.next(20)].clone(), _ => keys[random.next(keys.len())].clone() };
            let selects = matches!(key, Key::Select(_) | Key::SelectAll | Key::HistoryBack);
            let mut out = String::new(); assert!(line.key(key, &history, &mut out).is_none()); screen.write(&out); view.check(&screen, &line, !selects);
            // The terminal leaves the text anywhere after a resize; what is taller than the screen is shown again.
            if tall && random.next(8) == 0 {
                let (height, width) = (1 + random.next(6), 2 + random.next(20)); let mut out = String::new();
                if (height, width) != (screen.height, screen.width) && view.layout(&line, width).0.rows.len() > height {
                    line.resize(size(height, width), &mut out); screen = Screen::new(height, width); screen.write(&out); view.tallest = usize::MAX; view.check(&screen, &line, !selects);
                }
            }
        }
        // Output continues below the text. An unfinished command goes on where Enter was pressed.
        let (text, cursor) = (line.text(), line.cursor()); let mut out = String::new(); assert_eq!(line.key(Key::Enter, &[], &mut out), Some(Line::Entered(text.clone()))); screen.write(&out);
        assert!(screen.column == 0 && screen.rows[screen.row..].iter().flatten().all(|cell| cell.c == ' '), "round {round}");
        let mut out = String::new(); line.unfinished(&mut out); screen.write(&out); view.tallest = view.tallest.max(screen.row - view.first.min(screen.row) + 1); view.check(&screen, &line, true);
        let mut expected: Vec<char> = text.chars().collect(); expected.insert(cursor, '\n'); assert_eq!((line.text(), line.cursor()), (expected.iter().collect(), cursor + 1));
    }
}
fn size(rows: usize, columns: usize) -> TerminalSize { TerminalSize { rows: rows as u16, columns: columns as u16 } }
/// What the screen has to show. `first` is the row the text starts on while everything fits.
struct View { prompt: String, first: usize, tallest: usize, round: usize }
impl View {
    // The text on an endless screen, without the full rows of a long prompt, and the cursor in it.
    fn layout(&self, line: &LineInput, width: usize) -> (Screen, usize, usize) {
        let text: Vec<char> = line.text().chars().collect(); let prompt = self.prompt.len();
        let mut expected = Screen::new(1, width); expected.height = usize::MAX; expected.write(&if prompt < width { self.prompt.clone() } else { " ".repeat(prompt % width) });
        let mut at = (0, 0);
        for index in 0..=text.len() {
            // The cursor goes where the next character will be.
            let next = text.get(index); let wide = next.is_some_and(|c| *c != '\n' && expected.column + c.width().unwrap() > width);
            if index == line.cursor() { at = if expected.wrap || wide { (expected.row + 1, 0) } else { (expected.row, expected.column) }; }
            match next {
                Some('\n') => { expected.write("\r\n"); expected.write(&">> "[..3.min(width - 1)]); }
                Some(c) => expected.write(&c.to_string()),
                None => if expected.wrap { expected.write("\r\n"); },
            }
        }
        (expected, at.0, at.1)
    }
    fn check(&mut self, screen: &Screen, line: &LineInput, colors: bool) {
        let (expected, row, column) = self.layout(line, screen.width); let prompt = self.prompt.len(); let start = prompt % screen.width;
        let context = format!("round {}, {}x{}, prompt {prompt}, cursor {} in {:?}", self.round, screen.height, screen.width, line.cursor(), line.text());
        self.tallest = self.tallest.max(expected.rows.len());
        if self.tallest <= screen.height { assert_eq!(screen.row - self.first, row, "{context}"); }
        assert_eq!((screen.column, screen.wrap), (column, false), "{context}");
        // Every small change has to leave the same colors as writing the whole text at once.
        let mut whole = Screen::new(90, screen.width); whole.write(&self.prompt); if start == 0 { whole.write(" \r\x1b[K"); }
        let first = whole.row; let mut fresh = LineInput::new(&self.prompt, prompt, size(90, screen.width)); let mut out = String::new(); fresh.key(Key::Paste(line.text()), &[], &mut out); whole.write(&out);
        for y in screen.top..(screen.top + screen.height).min(screen.rows.len()) {
            let mut actual = screen.text(y);
            let Some(index) = (y + row).checked_sub(screen.row) else { assert!(actual.starts_with('#') || prompt >= screen.width, "earlier output is gone: {context}"); continue; };
            // A prompt wider than the screen is not shown again after a repaint, except its end.
            let skip = if index == 0 && prompt >= screen.width { actual.replace_range(..start, &" ".repeat(start)); start } else { 0 };
            assert_eq!(actual, if index < expected.rows.len() { expected.text(index) } else { " ".repeat(screen.width) }, "row {index}, {context}");
            if colors { assert_eq!(screen.rows[y][skip..], whole.rows[first + index][skip..], "colors of row {index}, {context}"); }
        }
    }
}

// Keys ------------------------------------------------------------------------------------------

#[test]
fn keys_survive_any_packet_split() {
    let mut bytes = "é漢\x1b[A\x1b[1;5C\x1bOH\x1b[3~\x1b[27;5;13~\x1b[1;2D\x1a\x7f".as_bytes().to_vec(); bytes.push(b'\r');
    let all = Keys::default().decode(&bytes);
    assert_eq!(all, [Key::Text("é漢".into()), Key::Up, Key::WordRight, Key::Home, Key::Delete, Key::LineAbove, Key::Select(Box::new(Key::Left)), Key::Undo, Key::Backspace, Key::Enter]);
    for split in 1..bytes.len() {
        // A lone ESC at the end of a packet is the Escape key, as terminals send whole sequences.
        if bytes[split - 1] == 0x1b { continue; }
        let mut keys = Keys::default(); let mut seen = keys.decode(&bytes[..split]);
        for key in keys.decode(&bytes[split..]) {
            match (seen.last_mut(), key) { (Some(Key::Text(last)), Key::Text(more)) => last.push_str(&more), (_, key) => seen.push(key) }
        }
        assert_eq!(seen, all, "split at {split}");
    }
}
#[test]
fn pasted_lines_and_terminal_replies_are_not_shortcuts() {
    let mut keys = Keys::default();
    assert_eq!(keys.decode(b"a\tb\r\nc\n"), [Key::Text("a    b".into()), Key::Enter, Key::Text("c".into()), Key::Enter]);
    assert_eq!(keys.decode(b"Get-\t"), [Key::Text("Get-".into()), Key::Tab]); assert_eq!(keys.decode(b"Get-\t\r\n"), [Key::Text("Get-".into()), Key::Tab, Key::Enter]);
    assert_eq!(keys.decode(b"\x1b[24;80R\x1b]11;rgb:00/00/00\x07\x1bP1$r0m\x1b\\x"), [Key::Text("x".into())]);
    assert_eq!(keys.decode(b"\x1b"), [Key::Escape]); assert_eq!(keys.decode(b"\xff\xfeok"), [Key::Text("ok".into())]);
    // An unfinished sequence cannot collect input without end.
    keys.decode(b"\x1b]"); keys.decode(&[b'x'; 5000]); assert_eq!(keys.decode(b"y"), [Key::Text("y".into())]);
}

#[test]
fn a_marked_paste_is_one_key_in_any_packet_split() {
    let bytes = "ab\x1b[200~if (1) {\r\n\té\x03\r}\n\n\x1b[201~\t".as_bytes(); let all = [Key::Text("ab".into()), Key::Paste("if (1) {\n    é\n}\n\n".into()), Key::Tab];
    assert_eq!(Keys::default().decode(bytes), all);
    for split in 1..bytes.len() {
        // Terminals send the start mark whole; only its ESC on its own is taken for a key.
        if split == 3 || split == 1 { continue; }
        let mut keys = Keys::default(); let mut seen = keys.decode(&bytes[..split]); seen.extend(keys.decode(&bytes[split..])); assert_eq!(seen, all, "split at {split}");
    }
    // Packets much larger than a key sequence, two pastes in a row, and one with nothing in it.
    let mut keys = Keys::default(); assert!(keys.decode(b"\x1b[200~").is_empty()); for _ in 0..40 { assert!(keys.decode(&[b'x'; 30_000]).is_empty()); }
    assert_eq!(keys.decode(b"\x1b[201~\x1b[200~\r\n\x1b[201~\x1b[200~y\x1b[201~\r"), [Key::Paste("x".repeat(1_200_000)), Key::Paste("\n".into()), Key::Paste("y".into()), Key::Enter]);
}

// Console ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Fake { prompts: Arc<AtomicUsize>, lose_after: usize, ran: Arc<Mutex<Vec<String>>>, width: Arc<Mutex<u16>> }
#[async_trait]
impl Shell for Fake {
    async fn execute(&mut self, script: &str, size: TerminalSize, stop: &CancellationToken, events: mpsc::Sender<Event>) -> Result<Outcome, String> {
        self.ran.lock().unwrap().push(script.into()); *self.width.lock().unwrap() = size.columns;
        let show = async |text: &str| { let _ = events.send(Event::Text(text.into())).await; };
        let ask = async |secret| { let (answer, receive) = oneshot::channel(); let _ = events.send(Event::Ask { secret, answer }).await; receive.await };
        match script {
            "wait" => { show("waiting\n").await; stop.cancelled().await; show("after the stop\n").await; Ok(Outcome::Stopped) }
            "ask" => { show("Name: ").await; let Ok(name) = ask(false).await else { return Ok(Outcome::Stopped); };
                show("Key: ").await; let Ok(key) = ask(true).await else { return Ok(Outcome::Stopped); }; show(&format!("[{name}|{key}]\n")).await; Ok(Outcome::Done) }
            "bad" => Ok(Outcome::Failed("it broke".into())),
            "lost" => Err("The connection was lost.".into()),
            "partial" => { show("no newline").await; Ok(Outcome::Done) }
            "lots" => { for index in 0..20_000 { show(&format!("line {index}\n")).await; } Ok(Outcome::Done) }
            text if text.matches('{').count() > text.matches('}').count() => Ok(Outcome::Incomplete),
            text => { show(&format!("ran {}\n", text.replace('\n', "|"))).await; Ok(Outcome::Done) }
        }
    }
    async fn prompt(&mut self, _: TerminalSize, _: &CancellationToken, _: mpsc::Sender<Event>) -> Result<String, String> {
        let count = self.prompts.fetch_add(1, Ordering::SeqCst) + 1;
        if self.lose_after > 0 && count > self.lose_after { return Err("The connection was lost.".into()); }
        Ok("PS C:\\> ".into())
    }
    async fn complete(&mut self, line: &str, cursor: usize, stop: &CancellationToken) -> Result<Completion, String> {
        if line == "slow" { stop.cancelled().await; }
        assert_eq!(cursor, line.encode_utf16().count() - if line.ends_with(" end") { 4 } else { 0 });
        let matches = if line.contains("none") { vec![] } else { vec!["Get-Item".into(), "Get-Location".into()] };
        // The word after a two-unit character starts at UTF-16 offset 3.
        Ok(if line.starts_with('😀') { Completion { start: 3, length: cursor - 3, matches } } else { Completion { start: 0, length: cursor, matches } })
    }
}
struct Session { control: StreamControl, seen: String, ran: Arc<Mutex<Vec<String>>>, width: Arc<Mutex<u16>>, worker: Option<thread::JoinHandle<Result<(), (Failure, Option<String>)>>> }
impl Session {
    fn open() -> Self {
        let (control, mut output) = stream::byte_stream(|| {}); let mut shell = Fake::default(); let (ran, width) = (shell.ran.clone(), shell.width.clone());
        let worker = thread::spawn(move || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
            let mut console = Console::new(output.take_commands().unwrap(), output, TerminalSize { rows: 24, columns: 80 });
            console.run(&mut shell).await
        }));
        let mut session = Self { control, seen: String::new(), ran, width, worker: Some(worker) }; session.wait("> "); session
    }
    fn wait(&mut self, text: &str) -> String {
        let start = Instant::now();
        loop {
            // The colors of typed text have their own tests.
            for packet in self.control.drain().packets { self.seen.push_str(std::str::from_utf8(&packet).unwrap()); }
            for color in ["\x1b[0m", "\x1b[93m", "\x1b[92m", "\x1b[36m", "\x1b[90m", "\x1b[37m", "\x1b[97m"] { self.seen = self.seen.replace(color, ""); }
            if let Some(at) = self.seen.find(text) { let end = at + text.len(); return self.seen.drain(..end).collect(); }
            assert!(start.elapsed() < Duration::from_secs(10), "no {text:?} in {:?}", self.seen); thread::sleep(Duration::from_millis(1));
        }
    }
    fn keys(&self, text: &str) { self.control.input(text.as_bytes()).unwrap(); }
    fn command(&mut self, text: &str) -> String { self.keys(&format!("{text}\r")); self.wait("> ") }
    fn ran(&self) -> Vec<String> { std::mem::take(&mut self.ran.lock().unwrap()) }
    fn end(mut self) -> Result<(), (Failure, Option<String>)> { self.worker.take().unwrap().join().unwrap() }
}

#[test]
fn commands_errors_and_continuation() {
    let mut s = Session::open();
    assert_eq!(s.command("one"), "\x1b[Jone\r\nran one\r\n\x1b[?2004hPS C:\\> ");
    s.command(""); s.command("   "); assert_eq!(s.ran(), ["one"]);
    assert!(s.command("bad").contains("\x1b[91mit broke\r\n\r\n"));
    // Output without a final newline does not swallow the prompt.
    assert!(s.command("partial").ends_with("no newline\r\n\x1b[?2004hPS C:\\> "));
    // Enter puts a line end into an unfinished command, which runs once when it is finished.
    s.ran(); s.keys("if (1) {\r"); s.wait(">> "); s.keys("a\r"); s.wait(">> "); s.keys("}\r"); s.wait("ran if (1) {|a|}"); s.wait("> ");
    s.keys("{\r"); s.wait(">> "); s.keys("\x03"); assert!(s.wait("PS C:\\> ").contains("^C\r\n")); s.ran();
    assert!(s.command("next").contains("ran next")); assert_eq!(s.ran(), ["next"]);
    let shown = s.command("lots"); assert_eq!(shown.matches("\r\nline ").count(), 20_000);
    s.control.resize(24, 40).unwrap(); s.command("x"); assert_eq!(*s.width.lock().unwrap(), 40);
}
#[test]
fn local_commands_never_reach_the_server() {
    let mut s = Session::open();
    for text in ["cls", "Clear-Host"] { assert!(s.command(text).contains("\x1b[2J")); }
    assert!(s.ran().is_empty()); s.keys("exit\r"); assert!(s.end().is_ok());
    let s = Session::open(); s.keys("\x04"); assert!(s.end().is_ok());
    let s = Session::open(); s.keys("lost\r"); assert_eq!(s.end().unwrap_err().1.as_deref(), Some("The connection was lost."));
    let s = Session::open(); s.keys("wait\r"); thread::sleep(Duration::from_millis(20)); s.control.stop(); assert!(matches!(s.end(), Err((Failure::Cancelled, None))));
}
#[test]
fn control_c_stops_and_hides_late_output() {
    let mut s = Session::open(); s.keys("wait\r"); s.wait("waiting\r\n"); s.keys("typed ahead\r"); s.keys("\x03");
    let shown = s.wait("PS C:\\> "); assert!(shown.contains("^C") && !shown.contains("after the stop"), "{shown:?}");
    assert!(s.command("next").contains("ran next")); assert_eq!(s.ran(), ["wait", "next"]);
    s.keys("half"); s.wait("half"); s.keys("\x03"); s.wait("^C\r\n"); s.wait("> "); s.command(""); assert!(s.ran().is_empty());
    s.keys("slow\t"); s.wait("slow"); s.keys("\x03"); s.wait("^C\r\n"); s.wait("> ");
}
#[test]
fn questions_mask_secrets_and_keep_them_out_of_history() {
    let mut s = Session::open(); s.keys("ask\r"); s.wait("Name: "); s.keys("me\r"); s.wait("Key: "); s.keys("hidden\r");
    let shown = s.wait("[me|hidden]"); assert!(shown.contains("*") && !shown.replace("[me|hidden]", "").contains("hidden"), "{shown:?}"); s.wait("> ");
    // The answers are not in the history: going back to its start finds only the command.
    s.keys("\x1b[A\x1b[A\x1b[A\r"); s.wait("Name: "); s.keys("\x03"); assert!(s.wait("PS C:\\> ").contains("^C")); s.ran();
    // Answers typed before the question arrives are used.
    s.keys("ask\ryou\rpw\r"); s.wait("[you|pw]"); s.wait("> ");
}
#[test]
fn history_and_completion_edit_the_line() {
    let mut s = Session::open(); s.command("first"); s.command("second"); s.command("second"); s.ran();
    s.keys("draft\x1b[A\x1b[A\r"); s.wait("ran first"); s.keys("draft\x1b[A\x1b[A\x1b[B\x1b[B\x1b[B\r"); s.wait("ran draft"); s.wait("> "); s.ran();
    s.keys("Get-\t"); s.wait("Item"); s.keys("\r"); s.wait("ran Get-Item"); s.keys("Get-\t\t"); s.wait("Location"); s.keys("\r"); s.wait("ran Get-Location");
    s.keys("Get-\t\t\t\r"); s.wait("ran Get-Item"); s.keys("Get-\x1b[Z"); s.wait("Location"); s.keys("\r"); s.wait("ran Get-Location");
    s.keys("none\t"); s.wait("\x07"); s.keys("\r"); s.wait("ran none"); s.ran();
    s.keys("😀 Get-L end\x1b[D\x1b[D\x1b[D\x1b[D\t\r"); s.wait("ran 😀 Get-Item end");
}
#[test]
fn an_idle_session_is_kept_alive_and_notices_a_lost_connection() {
    let (control, mut output) = stream::byte_stream(|| {}); let prompts = Arc::new(AtomicUsize::new(0));
    let mut shell = Fake { prompts: prompts.clone(), lose_after: 4, ..Default::default() };
    let worker = thread::spawn(move || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
        let mut console = Console::new(output.take_commands().unwrap(), output, TerminalSize { rows: 24, columns: 80 });
        console.idle = Duration::from_millis(20); console.run(&mut shell).await
    }));
    assert_eq!(worker.join().unwrap().unwrap_err().1.as_deref(), Some("The connection was lost.")); assert_eq!(prompts.load(Ordering::SeqCst), 5);
    // Checking the connection shows nothing.
    assert_eq!(control.drain().packets.concat(), b"\x1b[?2004hPS C:\\> ");
}
#[test]
fn unmarked_pasted_lines_run_in_order() {
    let mut s = Session::open(); s.keys("a\r\nif (1) {\r\n\tb\r\n}\r\nc\r\n"); s.wait("ran c"); assert_eq!(s.ran(), ["a", "if (1) {", "if (1) {\n    b", "if (1) {\n    b\n}", "c"]);
}
#[test]
fn a_marked_paste_waits_for_enter_and_runs_once() {
    let mut s = Session::open(); let paste = |text: &str| format!("\x1b[200~{text}\x1b[201~");
    s.keys(&paste("a\r\nb\r\nc")); assert!(s.wait("c").ends_with("a\r\n>> b\r\n>> c")); thread::sleep(Duration::from_millis(20)); assert!(s.ran().is_empty());
    s.keys("d\r"); s.wait("ran a|b|cd"); s.wait("> "); assert_eq!(s.ran(), ["a\nb\ncd"]);
    // One line copied with its line end does not run by itself either.
    s.keys(&paste("one\n")); s.wait("one\r\n>> "); thread::sleep(Duration::from_millis(20)); assert!(s.ran().is_empty()); s.command(""); assert_eq!(s.ran(), ["one\n"]);
    // The history holds a block as one entry, also one typed line by line.
    s.keys("\x1b[A\x1b[A\r"); s.wait("ran a|b|cd"); s.wait("> "); s.keys("{\r"); s.wait(">> "); s.keys("}\r"); s.wait("ran {|}"); s.wait("> "); s.keys("\x1b[A\r"); s.wait("ran {|}"); s.wait("> ");
    // Pasting during a command keeps the block for the next prompt.
    s.keys("wait\r"); s.wait("waiting"); s.keys("\x03"); s.keys(&paste("x\ny")); s.wait(">> y"); s.ran(); s.command(""); assert_eq!(s.ran(), ["x\ny"]);
    // A paste over the limit is refused whole.
    s.keys("z"); let long = paste(&"line\n".repeat(60_000)); for part in long.as_bytes().chunks(30_000) { while s.control.input(part).is_err() { thread::sleep(Duration::from_millis(1)); } }
    s.wait("\x07"); s.command(""); assert_eq!(s.ran(), ["z"]);
    // Pasted lines answer one question each. Shift+Enter is Enter there.
    s.keys("ask\r"); s.wait("Name: "); s.keys(&paste("me\npw")); s.wait("Key: "); s.wait("**"); s.keys("\x1b[27;2;13~"); s.wait("[me|pw]");
}

// Editing, as recorded from Windows PowerShell 5.1 with PSReadLine 2.0.0 ----------------------------

const UP: &str = "\x1b[A"; const DOWN: &str = "\x1b[B"; const RIGHT: &str = "\x1b[C"; const LEFT: &str = "\x1b[D"; const HOME: &str = "\x1b[H"; const END: &str = "\x1b[F"; const NEW_LINE: &str = "\x1b[27;2;13~";
// The text with the cursor marked, after typing on a prompt of 8 columns in a window of 44.
fn typed(history: &[&str], keys: &[&str]) -> String {
    let history: Vec<String> = history.iter().map(|line| line.to_string()).collect(); let mut line = LineInput::new("PS C:\\> ", 8, size(24, 44)); let mut out = String::new();
    for keys in keys { for key in Keys::default().decode(keys.as_bytes()) { assert!(line.key(key, &history, &mut out).is_none()); } }
    let mut text: Vec<char> = line.text().chars().collect(); text.insert(line.cursor(), '|'); text.into_iter().collect()
}
#[test]
fn lines_and_columns() {
    let block = ["{ aaaaaa", NEW_LINE, "b", NEW_LINE, "ccccc"]; let after = |keys: &[&str]| typed(&["old"], &[&block[..], keys].concat());
    // From the end of a line, Up and Down go to line ends. They never leave the text.
    assert_eq!(after(&[UP]), "{ aaaaaa\nb|\nccccc"); assert_eq!(after(&[UP, UP, UP]), "{ aaaaaa|\nb\nccccc"); assert_eq!(after(&[UP, UP, DOWN]), "{ aaaaaa\nb|\nccccc");
    // From inside a line they keep the column on the screen, next to the prompt at the least.
    assert_eq!(after(&[LEFT, UP]), "{ aaaaaa\nb|\nccccc"); assert_eq!(after(&[LEFT, UP, UP]), "|{ aaaaaa\nb\nccccc"); assert_eq!(after(&[LEFT, UP, UP, DOWN, DOWN]), "{ aaaaaa\nb\ncccc|c");
    // Home and End go to the ends of the line, then of the text.
    assert_eq!(after(&[HOME]), "{ aaaaaa\nb\n|ccccc"); assert_eq!(after(&[HOME, HOME]), "|{ aaaaaa\nb\nccccc"); assert_eq!(after(&[HOME, HOME, END, END]), "{ aaaaaa\nb\nccccc|");
    assert_eq!(after(&[UP, "\x1b[27;5;13~", "x"]), "{ aaaaaa\nx|\nb\nccccc"); assert_eq!(after(&[UP, UP, HOME, "\x1b[27;6;13~", "x"]), "{ aaaaaa\nx|\nb\nccccc");
    assert_eq!(after(&[UP, "\x1b[1;5H"]), "|\nccccc"); assert_eq!(after(&[UP, "\x1b[1;5F"]), "{ aaaaaa\nb|");
}
#[test]
fn words_selection_and_undo() {
    assert_eq!(typed(&[], &["'foo.bar baz'", "\x1b[1;5D"]), "'foo.bar |baz'"); assert_eq!(typed(&[], &["'foo.bar baz'", HOME, "\x1b[1;5C", "\x1b[1;5C"]), "'foo.|bar baz'"); assert_eq!(typed(&[], &["a.b c", HOME, "\x1bd"]), "|.b c"); assert_eq!(typed(&[], &["'xx", "\x1b[1;5D"]), "|'xx"); assert_eq!(typed(&[], &["ab", "\x1b[1;2C", "\x7f"]), "ab|"); assert_eq!(typed(&["cls"], &[UP, "\x1a"]), "cl|");
    assert_eq!(typed(&[], &["abc def", "\x01", "Z"]), "Z|"); assert_eq!(typed(&[], &["'a b c'", "\x1b[1;2D", "\x1b[1;2D", "x"]), "'a b x|"); assert_eq!(typed(&[], &["a b", "\x1b[1;2H", "\x7f"]), "|");
    assert_eq!(typed(&[], &["abc", "\x1a", "\x1a"]), "a|"); assert_eq!(typed(&[], &["abc", "\x1a", "\x1a", "\x19"]), "ab|"); assert_eq!(typed(&[], &["ab c", "\x1b", "\x19", "\x19"]), "ab|");
    // Ctrl+C copies a selection through the terminal instead of cancelling.
    let mut line = LineInput::new("> ", 2, size(24, 44)); let mut out = String::new(); for key in Keys::default().decode("héllo\x01\x03".as_bytes()) { assert!(line.key(key, &[], &mut out).is_none()); }
    assert!(out.contains("\x1b]52;c;aMOpbGxv\x07"), "{out:?}"); assert_eq!(line.text(), "héllo");
}
#[test]
fn history_searches() {
    let history = ["1", "2", "'yz'", "1", "'zz'"];
    // Repeated commands are shown once, and Down returns to what was typed.
    assert_eq!(typed(&history, &["x", UP, UP, UP, UP, UP]), "2|"); assert_eq!(typed(&history, &["x", UP, UP, DOWN, DOWN]), "x|");
    // An edit starts from the newest command again.
    assert_eq!(typed(&history, &[UP, UP, "5", UP]), "'zz'|");
    // F8 finds commands that start like the text before the cursor.
    assert_eq!(typed(&history, &["'", "\x1b[19~"]), "'|zz'"); assert_eq!(typed(&history, &["'", "\x1b[19~", "\x1b[19~"]), "'|yz'"); assert_eq!(typed(&history, &["'y", "\x1b[19~", "\x1b[19;2~"]), "'y|");
    // Ctrl+R searches anywhere in them.
    assert_eq!(typed(&history, &["ab", "\x12", "z"]), "'|zz'"); assert_eq!(typed(&history, &["ab", "\x12", "z", "\x12"]), "'y|z'"); assert_eq!(typed(&history, &["ab", "\x12", "zz", "\x7f"]), "'|zz'"); assert_eq!(typed(&history, &["\x12", "yz", "\x1b", "!"]), "'!|yz'");
    assert_eq!(typed(&["a b", "copy x 'c d'"], &["dir ", "\x1b."]), "dir 'c d'|"); assert_eq!(typed(&["a b", "copy x 'c d'"], &["dir ", "\x1b.", "\x1b."]), "dir b|");
}
#[test]
fn colors_match_powershell() {
    // Texts with the colors that PowerShell's own parser gives them, one letter for each character.
    let data: Vec<(String, String, u8)> = serde_json::from_str(include_str!("data/powershell_colors.json")).unwrap(); assert!(data.len() > 100);
    for (text, expected, error) in &data {
        let (found, wrong) = colors(&text.chars().collect::<Vec<_>>());
        let found: String = found.iter().zip(text.chars()).map(|(color, c)| if c.is_whitespace() { ' ' } else { match color {
            Color::Plain => '.', Color::Command => 'Y', Color::Comment => 'C', Color::Keyword => 'K', Color::Text => 'S', Color::Operator => 'O', Color::Variable => 'V', Color::Parameter => 'P', Color::Type => 'T', Color::Number => 'N', Color::Member => 'M',
        } }).collect();
        assert_eq!(&found, expected, "{text}"); assert_eq!(wrong, *error == 1, "{text}");
    }
    // Any text is safe, and takes no time that grows out of proportion.
    let mut random = Random(3); let parts = ["$", "(", ")", "{", "}", "[", "]", "'", "\"", "@", "`", "\n", "-", ".", ":", "#", "<", ">", "&", "|", "=", ",", ";", "a", "1", "if ", "漢", " "];
    for _ in 0..3000 { let text: Vec<char> = (0..random.next(40)).flat_map(|_| parts[random.next(parts.len())].chars()).collect(); assert_eq!(colors(&text).0.len(), text.len()); }
    let start = Instant::now(); for part in ["$(", "{", "\"$(", "a ", "[", "$a.", "<#", "@(", "-"] { let text: Vec<char> = part.repeat(200_000 / part.len()).chars().collect(); colors(&text); } assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
}
