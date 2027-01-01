//! Against a real Windows computer, on request only. The commands change nothing on it.
//! CMREMOTE_WINRM_HOST, _PORT, _HTTPS (1 or 0), _USER and _PASSWORD select the server:
//! cargo test --locked --test winrm_live -- --ignored --nocapture
use remotemanager_core::ssh::{BackendControl, ffi::WinrmTarget, password_auth, transport::Phase, winrm};
use std::{env, thread, time::{Duration, Instant}};

struct Session { control: BackendControl, seen: String, worker: Option<thread::JoinHandle<()>> }
impl Session {
    fn open() -> Self {
        let get = |name: &str| env::var(format!("CMREMOTE_WINRM_{name}")).unwrap_or_default();
        let https = get("HTTPS") == "1"; let user = get("USER");
        let target = WinrmTarget { host: get("HOST"), port: get("PORT").parse().unwrap_or(if https { 5986 } else { 5985 }), username: user, domain: String::new(), https, rows: 24, columns: 100, via: remotemanager_core::ssh::ffi::Route::direct() };
        let password = password_auth(get("PASSWORD").into_bytes()).unwrap().into_password().unwrap();
        let (control, backend) = winrm::create(target, password, || {}).unwrap();
        Self { control, seen: String::new(), worker: Some(thread::spawn(move || backend.run())) }
    }
    fn poll(&mut self) -> Phase {
        let drain = self.control.drain();
        if let Some(host) = drain.host { println!("certificate {} {}", host.identity.fingerprint, host.chain.len()); assert!(self.control.host_answer(&host.request, true)); }
        for packet in drain.stream.packets { self.seen.push_str(&String::from_utf8_lossy(&packet)); }
        thread::sleep(Duration::from_millis(2)); drain.phase
    }
    fn wait(&mut self, text: &str) -> String {
        let start = Instant::now();
        loop {
            let phase = self.poll();
            if let Some(at) = self.seen.find(text) { let end = at + text.len(); let shown = self.seen[..end].to_owned(); self.seen.drain(..end); return shown; }
            assert!(!matches!(phase, Phase::Failed | Phase::Cancelled | Phase::Disconnected), "{phase:?} {} after {:?}", self.control.poll().error, self.seen);
            assert!(start.elapsed() < Duration::from_secs(10), "no {text:?} in {:?}", self.seen);
        }
    }
    fn keys(&self, text: &str) { self.control.input(text.as_bytes()).unwrap(); }
    // Runs one command and returns everything up to the next prompt.
    fn command(&mut self, text: &str) -> String {
        self.keys(&format!("{text}\r")); let start = Instant::now(); let output = self.wait("\x1b[?2004h"); let shown = output + &self.wait("> ");
        println!("--- {text} ({} ms)\n{}", start.elapsed().as_millis(), shown.escape_debug().to_string().replace("\\r\\n", "\n")); shown
    }
}
#[test]
#[ignore = "needs a Windows computer"]
fn interactive_session() {
    let start = Instant::now(); let mut s = Session::open(); let banner = s.wait("> ");
    println!("connected in {} ms: {banner:?}", start.elapsed().as_millis());
    s.command("Set-Location C:\\");
    assert!(s.command("$x = 6 * 7; $x").contains("\r\n42\r\n"));
    assert!(s.command("\"x is $x\" # a comment").contains("x is 42"));
    assert!(s.command("Get-Process -Id $PID | Format-Table Id, ProcessName").contains("wsmprovhost"));
    let error = s.command("Get-Item C:\\no-such-file"); assert!(error.contains("\x1b[91m") && error.contains("no-such-file"), "{error}");
    let thrown = s.command("throw 'deliberate'"); assert!(thrown.contains("deliberate"));
    s.command("1/0"); s.command("Get-Nonsense");
    assert_eq!(s.command("Write-Warning careful").matches("WARNING: careful").count(), 1);
    assert_eq!(s.command("Write-Verbose detail -Verbose").matches("VERBOSE: detail").count(), 1);
    let color = s.command("Write-Host green -ForegroundColor Green; Write-Host plain"); assert!(color.contains("\x1b[92mgreen\x1b[0m") && color.contains("\r\nplain\r\n"));
    assert!(s.command("cmd /c echo native").contains("\r\nnative\r\n"));
    assert!(s.command("$Host.UI.RawUI.WindowSize.Width").contains("\r\n100\r\n"));
    s.control.resize(30, 60).unwrap(); thread::sleep(Duration::from_millis(50));
    assert!(s.command("$Host.UI.RawUI.WindowSize.Width").contains("\r\n60\r\n"));
    s.keys("if ($true) {\r"); s.wait(">> "); s.keys("'inside'\r"); s.wait(">> "); assert!(s.command("}").contains("\r\ninside\r\n"));
    // A pasted block waits for Enter, then runs as one command.
    s.keys("\x1b[200~$total = 0\r\nforeach ($n in 1..4) {\r\n\t$total += $n\r\n}\r\n\"total $total\"\x1b[201~"); for _ in 0..4 { s.wait(">> "); } thread::sleep(Duration::from_millis(300)); s.poll(); assert!(!s.seen.contains("total 10"));
    let block = s.command(""); assert_eq!(block.matches("PS ").count(), 1, "{block:?}"); assert!(block.contains("\r\ntotal 10\r\n"));
    s.keys("\x1b[200~Get-NoSuchA\nGet-NoSuchB\x1b[201~\r"); let errors = s.wait("PS C:\\> "); assert!(errors.contains("Get-NoSuchA :") && errors.contains("Get-NoSuchB :"), "{errors:?}");
    // Enter in an open quote is a line end, also in the middle of it. Nothing runs before it is closed, and the server's history holds the command once.
    s.keys("'open\r"); s.wait(">> "); s.keys("\r"); s.wait(">> "); s.keys("closed'\r"); let open = s.wait("PS C:\\> "); assert!(open.ends_with("\r\nopen\r\n\r\nclosed\r\n\x1b[?2004hPS C:\\> "), "{open:?}");
    let history = s.command("Get-History | Where-Object CommandLine -like '*closed*' | Measure-Object | ForEach-Object Count"); assert!(history.contains("\r\n1\r\n"), "{history:?}");
    s.keys("1 +\x1b[27;2;13~6\r"); assert!(s.wait("PS C:\\> ").contains("\r\n7\r\n"));
    s.keys("a )\r"); let wrong = s.wait("PS C:\\> "); assert!(wrong.contains("At line:1 char:3\r\n") && wrong.contains("ParserError"), "{wrong:?}");
    let long: String = (0..4000).map(|n| format!("$v = {n} # a line of a long script\n")).collect();
    for part in format!("\x1b[200~{long}$v\x1b[201~\r").as_bytes().chunks(30_000) { while s.control.input(part).is_err() { s.poll(); } }
    let start = Instant::now(); s.wait("\r\n3999\r\n"); s.wait("PS C:\\> "); println!("{} bytes pasted in {} ms", long.len(), start.elapsed().as_millis());
    s.keys("\x1b[200~'before'\nClear-Host\n'after'\x1b[201~\r"); println!("{:?}", s.wait("PS C:\\> "));
    s.keys("$name = Read-Host Name\r"); s.wait("Name: "); s.keys("typed\r"); s.wait("> "); assert!(s.command("$name").contains("\r\ntyped\r\n"));
    s.keys("$secret = Read-Host Key -AsSecureString\r"); s.wait("Key: "); s.keys("hidden\r"); let echo = s.wait("> "); assert!(echo.contains("******") && !echo.contains("hidden"), "{echo:?}");
    assert!(s.command("$secret.Length").contains("\r\n6\r\n"));
    s.keys("$c = Get-Credential\r"); s.wait("User: "); s.keys("someone\r"); s.wait("someone: "); s.keys("pw\r"); s.wait("> "); assert!(s.command("$c.UserName").contains("someone"));
    s.keys("Remove-Variable x -Confirm\r"); s.wait("(default is \"Y\"): "); s.keys("n\r"); s.wait("> "); assert!(s.command("$x").contains("42"));
    s.keys("Get-ChildI\t"); s.wait("tem"); s.keys("\x1b"); thread::sleep(Duration::from_millis(100)); s.keys("Get-Locat\t"); s.wait("ion"); assert!(s.command("").contains("C:\\"));
    s.keys("\x1b[A"); s.wait("Get-Location"); s.keys("\x03"); s.wait("^C"); s.wait("> ");
    s.keys("Start-Sleep 60\r"); thread::sleep(Duration::from_millis(400)); let stop = Instant::now(); s.keys("\x03"); s.wait("^C"); s.wait("> "); println!("stop {} ms", stop.elapsed().as_millis());
    for _ in 0..5 { s.keys("1..1000000\r"); thread::sleep(Duration::from_millis(300)); let stop = Instant::now(); s.keys("\x03"); s.wait("^C"); s.wait("> "); println!("flood stop {} ms", stop.elapsed().as_millis()); }
    let bulk = Instant::now(); assert!(s.command("1..5000").contains("\r\n5000\r\n")); println!("5000 lines {} ms", bulk.elapsed().as_millis());
    assert!(s.command("Get-History -Count 1").contains("1..5000"));
    s.keys("exit\r"); let start = Instant::now(); while s.poll() != Phase::Disconnected { assert!(start.elapsed() < Duration::from_secs(5)); }
    s.worker.take().unwrap().join().unwrap(); println!("closed in {} ms", start.elapsed().as_millis());
}
