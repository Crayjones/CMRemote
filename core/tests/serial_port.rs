//! Serial sessions against a pseudo-terminal pair, which behaves like a null-modem cable.
#![cfg(unix)]
use remotemanager_core::ssh::{ffi::SerialTarget, serial::{self, serial_ports}, stream::{self, StreamCommand}, transport::{BackendControl, Phase}};
use std::{fs::File, io::{Read, Write}, os::fd::{AsRawFd, FromRawFd, OwnedFd}, thread::{self, JoinHandle}, time::{Duration, Instant}};

struct Device { master: File, port: String, _keep: OwnedFd }
impl Device {
    fn new() -> Self {
        let (mut master, mut slave) = (0, 0); let mut name = [0 as libc::c_char; 256];
        // SAFETY: the pointers are valid, and the name of a pseudo-terminal is shorter than the buffer.
        assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, name.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
        let port = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_str().unwrap().to_owned();
        // The other end stays open, so its settings can be read back.
        Self { master: unsafe { File::from_raw_fd(master) }, port, _keep: unsafe { OwnedFd::from_raw_fd(slave) } }
    }
    fn target(&self) -> SerialTarget { SerialTarget { port: self.port.clone(), speed: 115_200, format: "8N1".into(), flow: "none".into() } }
    fn settings(&self) -> libc::termios {
        let mut settings = unsafe { std::mem::zeroed() }; assert_eq!(unsafe { libc::tcgetattr(self._keep.as_raw_fd(), &mut settings) }, 0); settings
    }
    // The library sets speeds on Linux as numbers, which the older structure cannot show.
    #[cfg(target_os = "linux")]
    fn speed(&self) -> u64 {
        let mut settings: libc::termios2 = unsafe { std::mem::zeroed() }; assert_eq!(unsafe { libc::ioctl(self._keep.as_raw_fd(), libc::TCGETS2, &mut settings) }, 0); u64::from(settings.c_ospeed)
    }
    #[cfg(not(target_os = "linux"))]
    fn speed(&self) -> u64 { self.settings().c_ospeed as u64 }
}
fn start(target: SerialTarget) -> (BackendControl, JoinHandle<()>) { let (control, backend) = serial::create(target, || {}).unwrap(); (control, thread::spawn(move || backend.run())) }
fn wait(control: &BackendControl, phase: Phase) -> (Vec<u8>, String) {
    let deadline = Instant::now() + Duration::from_secs(10); let mut shown = Vec::new();
    loop {
        let drained = control.drain(); shown.extend(drained.stream.packets.concat());
        if drained.phase == phase { let event = control.poll(); shown.extend(event.packets.into_iter().flat_map(|packet| packet.bytes)); return (shown, event.error); }
        assert!(Instant::now() < deadline, "{:?} instead of {phase:?}: {}", drained.phase, control.poll().error); thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn carries_every_byte_both_ways_with_the_chosen_settings() {
    // Pseudo-terminals on Linux have no parity.
    let (format, parity) = if cfg!(target_os = "linux") { ("8N2", 0) } else { ("8E2", libc::PARENB) };
    let mut device = Device::new(); let (control, worker) = start(SerialTarget { flow: "hardware".into(), format: format.into(), ..device.target() });
    wait(&control, Phase::Connected);
    let settings = device.settings();
    assert_eq!(device.speed(), 115_200);
    assert_eq!(settings.c_cflag & (libc::CSTOPB | libc::PARENB | libc::PARODD | libc::CLOCAL), libc::CSTOPB | parity | libc::CLOCAL);
    assert_ne!(settings.c_cflag & libc::CRTSCTS, 0); assert_eq!(settings.c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG), 0);
    // Nothing is translated: not line ends, control keys or bytes outside ASCII.
    let bytes: Vec<u8> = (0..=255).collect(); control.input(&bytes).unwrap();
    let mut received = vec![0; 256]; device.master.read_exact(&mut received).unwrap(); assert_eq!(received, bytes);
    device.master.write_all(&bytes).unwrap(); let deadline = Instant::now() + Duration::from_secs(10); let mut shown = Vec::new();
    while shown.len() < 256 { shown.extend(control.drain().stream.packets.concat()); assert!(Instant::now() < deadline); thread::sleep(Duration::from_millis(5)); }
    assert_eq!(shown, bytes);
    // A break needs a real port; here it must not disturb the session.
    control.send_break().unwrap(); control.input(b"after").unwrap(); let mut after = [0; 5]; device.master.read_exact(&mut after).unwrap(); assert_eq!(&after, b"after");
    control.stop(); wait(&control, Phase::Cancelled); worker.join().unwrap();
}

#[test]
fn a_device_that_does_not_read_blocks_neither_output_nor_closing() {
    let mut device = Device::new(); let (control, worker) = start(device.target()); wait(&control, Phase::Connected);
    for _ in 0..8 { control.input(&[b'x'; stream::PACKET_BYTES]).unwrap(); }
    device.master.write_all(b"still here").unwrap(); let deadline = Instant::now() + Duration::from_secs(10); let mut shown = Vec::new();
    while shown != b"still here" { shown.extend(control.drain().stream.packets.concat()); assert!(Instant::now() < deadline); thread::sleep(Duration::from_millis(5)); }
    let closing = Instant::now(); control.stop(); wait(&control, Phase::Cancelled); worker.join().unwrap();
    assert!(closing.elapsed() < Duration::from_secs(2), "{:?}", closing.elapsed());
}

#[test]
fn unplugging_and_unusable_ports_are_explained() {
    let device = Device::new(); let port = device.port.clone(); let (control, worker) = start(device.target()); wait(&control, Phase::Connected);
    let (second, other) = start(device.target()); let (_, error) = wait(&second, Phase::Failed); other.join().unwrap();
    assert_eq!(error, format!("{port} is in use by another program."));
    drop(device); let (_, error) = wait(&control, Phase::Failed); worker.join().unwrap(); assert_eq!(error, format!("{port} was disconnected."));
    let target = SerialTarget { port: "/dev/cu.missing".into(), speed: 9600, format: "8N1".into(), flow: "none".into() };
    let (control, worker) = start(target); assert_eq!(wait(&control, Phase::Failed).1, "There is no serial port named /dev/cu.missing."); worker.join().unwrap();
    let file = std::env::temp_dir().join(format!("cmremote-not-a-port-{}", std::process::id())); std::fs::write(&file, "keep").unwrap();
    let (control, worker) = start(SerialTarget { port: file.to_str().unwrap().into(), speed: 9600, format: "8N1".into(), flow: "none".into() });
    let (_, error) = wait(&control, Phase::Failed); worker.join().unwrap(); assert!(error.contains("could not be opened as a serial port"), "{error}");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep"); std::fs::remove_file(file).unwrap();
}

#[test]
fn a_port_that_another_program_locked_keeps_its_settings() {
    let device = Device::new(); let before = device.settings(); let other = File::options().read(true).write(true).open(&device.port).unwrap();
    assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    let (control, worker) = start(device.target()); assert_eq!(wait(&control, Phase::Failed).1, format!("{} is in use by another program.", device.port)); worker.join().unwrap();
    let after = device.settings(); assert_eq!((before.c_cflag, before.c_iflag, before.c_lflag), (after.c_cflag, after.c_iflag, after.c_lflag));
    // The lock ends with the program, and ours with the session.
    drop(other); let (control, worker) = start(device.target()); wait(&control, Phase::Connected); control.stop(); wait(&control, Phase::Cancelled); worker.join().unwrap();
    assert_eq!(unsafe { libc::flock(device._keep.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
}

#[test]
fn software_flow_control_resumes_only_on_xon() {
    let device = Device::new(); let mut settings = device.settings(); settings.c_iflag |= libc::IXANY;
    assert_eq!(unsafe { libc::tcsetattr(device._keep.as_raw_fd(), libc::TCSANOW, &settings) }, 0);
    let (control, worker) = start(SerialTarget { flow: "software".into(), ..device.target() }); wait(&control, Phase::Connected);
    assert_eq!(device.settings().c_iflag & (libc::IXON | libc::IXOFF | libc::IXANY), libc::IXON | libc::IXOFF);
    control.stop(); wait(&control, Phase::Cancelled); worker.join().unwrap();
}

// Pseudo-terminals on macOS have only the listed speeds.
#[cfg(target_os = "linux")]
#[test]
fn an_unusual_speed_reaches_the_port() {
    let device = Device::new(); let (control, worker) = start(SerialTarget { speed: 250_000, ..device.target() }); wait(&control, Phase::Connected);
    assert_eq!(device.speed(), 250_000); control.stop(); wait(&control, Phase::Cancelled); worker.join().unwrap();
}

#[test]
fn a_break_follows_what_was_typed_before_it() {
    let (control, mut worker) = stream::byte_stream(|| {}); control.send_break().unwrap(); control.input(b"typed").unwrap();
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
        assert!(matches!(worker.next_command().await.unwrap(), StreamCommand::Input(bytes) if bytes == b"typed"));
        assert!(matches!(worker.next_command().await.unwrap(), StreamCommand::Break));
    });
}

#[test]
fn settings_are_checked_and_ports_listed() {
    let device = Device::new();
    let changes: [fn(&mut SerialTarget); 5] = [|target| target.port = " ".into(), |target| target.port = "a\nb".into(), |target| target.speed = 0, |target| target.format = "9N1".into(), |target| target.flow = "maybe".into()];
    for change in changes {
        let mut target = device.target(); change(&mut target); assert!(serial::create(target, || {}).is_err());
    }
    let ports = serial_ports(); assert!(ports.iter().all(|port| port.starts_with("/dev/") && !port.starts_with("/dev/tty.")), "{ports:?}");
}
