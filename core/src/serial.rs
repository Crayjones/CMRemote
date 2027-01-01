//! Serial ports: consoles of switches, routers and boards on a COM port or a USB adapter.
use super::{BackendControl, Failure, ffi::SerialTarget, stream::{PACKET_BYTES, StreamCommand, StreamWorker}, transport::Phase};
use serial2_tokio::{CharSize, FlowControl, Parity, SerialPort, Settings, StopBits};
use std::{io::ErrorKind, time::Duration};

const READ_BYTES: usize = 4096;
/// Long enough for the boot loaders of network devices, which look for a break to stop starting.
const BREAK: Duration = Duration::from_millis(400);

/// The ports that this computer has now. On macOS each port has two names; only cu.* opens
/// without waiting for a modem's carrier.
pub fn serial_ports() -> Vec<String> {
    let mut ports: Vec<String> = SerialPort::available_ports().unwrap_or_default().into_iter()
        .filter_map(|path| path.into_os_string().into_string().ok())
        .filter(|path| !cfg!(target_os = "macos") || !path.starts_with("/dev/tty.")).collect();
    // COM10 comes after COM9.
    ports.sort_by_key(|port| { let name = port.trim_end_matches(|c: char| c.is_ascii_digit()); (name.to_owned(), port[name.len()..].parse::<u64>().unwrap_or(0)) });
    ports
}

fn parts(target: &SerialTarget) -> Result<(CharSize, Parity, StopBits, FlowControl), Failure> {
    let format = crate::model::SerialFormat::parse(&target.format).map_err(|_| Failure::Target)?.name().as_bytes();
    let size = if format[0] == b'7' { CharSize::Bits7 } else { CharSize::Bits8 };
    let parity = match format[1] { b'E' => Parity::Even, b'O' => Parity::Odd, _ => Parity::None };
    let stop = if format[2] == b'2' { StopBits::Two } else { StopBits::One };
    use crate::model::SerialFlow;
    let flow = match SerialFlow::parse(&target.flow).map_err(|_| Failure::Target)? {
        SerialFlow::None => FlowControl::None, SerialFlow::Hardware => FlowControl::RtsCts, SerialFlow::Software => FlowControl::XonXoff,
    };
    Ok((size, parity, stop, flow))
}

fn open(target: &SerialTarget) -> Result<(SerialPort, Reservation), String> {
    let (size, parity, stop, flow) = parts(target).map_err(|error| error.to_string())?;
    let mut unsupported = false;
    let result = reserve(&target.port).and_then(|reservation| {
        let port = SerialPort::open(&target.port, |mut settings: Settings| {
            settings.set_raw(); settings.set_char_size(size); settings.set_parity(parity); settings.set_stop_bits(stop); settings.set_flow_control(flow);
            settings.set_baud_rate(target.speed).inspect_err(|_| unsupported = true)?; complete(&mut settings, flow); Ok(settings)
        })?;
        reservation.exclude()?; Ok((port, reservation))
    });
    result.map_err(|error| match error.kind() {
        _ if unsupported => format!("This computer does not support {} baud.", target.speed),
        ErrorKind::NotFound => format!("There is no serial port named {}.", target.port),
        // Windows reports a port that another program uses as a refused access.
        ErrorKind::PermissionDenied if cfg!(windows) => format!("{} is in use by another program.", target.port),
        ErrorKind::PermissionDenied => format!("You do not have permission to use {}. On Linux, serial ports usually need membership of the group dialout or uucp.", target.port),
        ErrorKind::ResourceBusy | ErrorKind::WouldBlock => format!("{} is in use by another program.", target.port),
        _ => format!("{} could not be opened as a serial port with these settings: {error}", target.port),
    })
}
// What the library leaves as it was. This belongs to the one write of all settings: a second write
// with the standard call fails on macOS at a speed that is not in the system's list.
#[cfg(unix)]
fn complete(settings: &mut Settings, _flow: FlowControl) {
    let settings = settings.as_termios_mut();
    // Console cables rarely connect the carrier signal, so its loss does not end the session.
    settings.c_cflag |= libc::CLOCAL | libc::CREAD;
    // With software flow control only XON resumes sending, not the next character of any kind.
    settings.c_iflag &= !libc::IXANY;
}
#[cfg(windows)]
fn complete(settings: &mut Settings, flow: FlowControl) {
    let dcb = settings.as_raw_dbc_mut(); dcb._bitfield = windows_signals(dcb._bitfield, matches!(flow, FlowControl::RtsCts));
}
/// Windows lowers DTR and RTS unless the settings ask for them, and some devices answer only while
/// they are up. Unix raises both when a port opens. The library keeps them down, and with hardware
/// flow control raises RTS only while sending, which tells the device never to send. The bits are
/// those of the DCB structure.
#[cfg(any(windows, test))]
fn windows_signals(bits: u32, hardware: bool) -> u32 {
    const DTR: u32 = 4; const CONTINUE_AFTER_XOFF: u32 = 7; const RTS: u32 = 12; const ABORT_ON_ERROR: u32 = 14;
    const ENABLE: u32 = 1; const HANDSHAKE: u32 = 2;
    // A port that stops at the first damaged character would stay silent after it.
    let kept = bits & !(0b11 << DTR | 1 << CONTINUE_AFTER_XOFF | 0b11 << RTS | 1 << ABORT_ON_ERROR);
    kept | ENABLE << DTR | (if hardware { HANDSHAKE } else { ENABLE }) << RTS
}
// Windows gives a port to one program at a time. Elsewhere a second program would take some of
// the device's answers, so the port is locked before its settings change: tio and picocom use the
// same lock. Programs that do not look at it are kept out by exclude().
#[cfg(unix)]
fn reserve(path: &str) -> std::io::Result<Reservation> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let port = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC).open(path)?;
    // SAFETY: the descriptor is open. A system without locks for devices still has exclude().
    if unsafe { libc::flock(port.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
        let error = std::io::Error::last_os_error(); if error.kind() == ErrorKind::WouldBlock { return Err(error); }
    }
    Ok(Reservation(port))
}
#[cfg(not(unix))]
fn reserve(_path: &str) -> std::io::Result<Reservation> { Ok(Reservation) }
#[cfg(unix)]
struct Reservation(std::fs::File);
#[cfg(unix)]
impl Reservation {
    fn exclude(&self) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open.
        if unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCEXCL as _) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    }
}
// The flag stays on the port until every program has closed it, not only this one. A program that
// had it open before would otherwise keep the next session, and everyone else, out.
#[cfg(unix)]
impl Drop for Reservation {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open. A port that is already gone has nothing to release.
        unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCNXCL as _); libc::flock(self.0.as_raw_fd(), libc::LOCK_UN); }
    }
}
#[cfg(not(unix))]
struct Reservation;
#[cfg(not(unix))]
impl Reservation { fn exclude(&self) -> std::io::Result<()> { Ok(()) } }

pub struct Backend { target: SerialTarget, control: BackendControl, output: StreamWorker }

pub fn create(target: SerialTarget, wake: impl Fn() + Send + Sync + 'static) -> Result<(BackendControl, Backend), Failure> {
    crate::model::validate_serial_target(&target.port, target.speed).map_err(|_| Failure::Target)?; parts(&target)?;
    let (control, output) = BackendControl::new(wake);
    Ok((control.clone(), Backend { target, control, output }))
}

impl Backend {
    pub fn control(&self) -> Box<BackendControl> { Box::new(self.control.clone()) }
    // Like the SSH backend: called once on the session's own thread, and the final phase is
    // published only after the port is closed.
    pub fn run(self) {
        let Self { target, control, mut output } = self;
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(_) => { control.complete(Err(Failure::Runtime)); return; },
        };
        let result = runtime.block_on(session(&target, &control, &mut output)); drop(runtime);
        if result == Err(Failure::Channel) { control.describe(format!("{} was disconnected.", target.port)); }
        control.complete(result); output.finish();
    }
}

async fn session(target: &SerialTarget, control: &BackendControl, output: &mut StreamWorker) -> Result<(), Failure> {
    control.phase(Phase::Connecting);
    let (port, _reservation) = open(target).map_err(|text| { control.describe(text); Failure::Serial })?;
    let mut commands = output.take_commands().ok_or(Failure::Channel)?;
    control.phase(Phase::Connected);
    // A device that holds up writing with flow control does not stop reading.
    let read = async {
        let mut buffer = vec![0; READ_BYTES.min(PACKET_BYTES)];
        loop {
            match port.read(&mut buffer).await {
                Ok(0) => return Err(Failure::Channel), // the adapter was unplugged
                Ok(length) => output.output(buffer[..length].to_vec()).await?,
                Err(error) if error.kind() == ErrorKind::Interrupted => {},
                Err(_) => return Err(Failure::Channel),
            }
        }
    };
    let write = async {
        loop {
            match commands.next_command().await? {
                StreamCommand::Input(bytes) => {
                    let mut rest = &bytes[..];
                    while !rest.is_empty() {
                        match port.write(rest).await {
                            Ok(length) => rest = &rest[length..],
                            Err(error) if error.kind() == ErrorKind::Interrupted => {},
                            Err(_) => return Err(Failure::Channel),
                        }
                    }
                },
                StreamCommand::Break => {
                    // An adapter that cannot send a break is still a working port.
                    if port.set_break(true).is_ok() { tokio::time::sleep(BREAK).await; let _ = port.set_break(false); }
                },
                StreamCommand::Resize(_) => {},
            }
        }
    };
    let result = tokio::select! { biased;
        _ = control.cancelled() => Err(Failure::Cancelled),
        result = read => result,
        result = write => result,
    };
    // Closing would otherwise wait for a device that does not take the rest.
    let _ = port.set_break(false); let _ = port.discard_output_buffer();
    result
}

#[cfg(test)]
mod tests {
    use super::windows_signals;
    #[test]
    fn windows_ports_raise_the_signals_that_devices_wait_for() {
        // The library's values: fBinary only, and for hardware flow control fOutxCtsFlow with RTS_CONTROL_TOGGLE.
        let (plain, hardware) = (1, 1 | 1 << 2 | 3 << 12);
        assert_eq!(windows_signals(plain, false), 1 | 1 << 4 | 1 << 12);
        assert_eq!(windows_signals(hardware, true), 1 | 1 << 2 | 1 << 4 | 2 << 12);
        // What an earlier program left behind does not stop the port; software flow control stays.
        let software = 1 << 8 | 1 << 9; assert_eq!(windows_signals(plain | software | 1 << 7 | 1 << 14, false), 1 | software | 1 << 4 | 1 << 12);
    }
}
