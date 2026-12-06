//! Everything that ends up in the container's log goes through here: systemd-lite's own
//! messages, services' stdout and stderr, and what programs send to syslog.
//!
//! Streams are kept apart: systemd-lite's messages and services' stderr go to stderr,
//! services' stdout to stdout, so log collectors can tell them apart by stream. Every line
//! names where it came from:
//!
//! ```text
//! systemd-lite: Started nginx.service
//! nginx.service: 10.0.0.7 - - "GET / HTTP/1.1" 200
//! sshd[42]: Accepted publickey for root
//! ```
//!
//! or, with `log.format=json`, one JSON object per line with `source`, `level`, `stream`
//! and `msg` (and `pid` for syslog messages).

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::io::RawFd;
use std::sync::{Mutex, OnceLock};

use crate::units::UnitId;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Text,
    Json,
}

impl std::str::FromStr for Format {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "text" => Ok(Format::Text),
            "json" => Ok(Format::Json),
            _ => Err(format!("unknown log format {:?} (text or json)", s)),
        }
    }
}

static FORMAT: OnceLock<Format> = OnceLock::new();

pub fn set_format(format: Format) {
    let _ = FORMAT.set(format);
}

/// Syslog levels, as used by `<N>` prefixes, SyslogLevel= and syslog messages.
pub const LEVELS: [&str; 8] = [
    "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
];
pub const LEVEL_WARNING: u8 = 4;
pub const LEVEL_INFO: u8 = 6;
pub const LEVEL_DEBUG: u8 = 7;

pub fn parse_level(s: &str) -> Option<u8> {
    let s = s.trim().to_ascii_lowercase();
    let s = match s.as_str() {
        "error" => "err",
        "warn" => "warning",
        "panic" => "emerg",
        other => other,
    };
    LEVELS
        .iter()
        .position(|l| *l == s)
        .map(|p| p as u8)
        .or_else(|| s.parse::<u8>().ok().filter(|n| *n < 8))
}

/// Lines longer than this are split, like journald's default LineMax=.
pub const LINE_MAX: usize = 48 * 1024;

pub struct Line<'a> {
    pub source: &'a str,
    pub pid: Option<i32>,
    pub level: u8,
    pub stream: Stream,
    pub msg: &'a [u8],
    /// Text format: say "warning:"/"error:" in front of the message. Used for
    /// systemd-lite's own messages; services and syslog senders word their own.
    pub show_level: bool,
}

pub fn emit(line: &Line) {
    let mut out = Vec::with_capacity(line.msg.len() + 64);
    match FORMAT.get().copied().unwrap_or(Format::Text) {
        Format::Text => {
            out.extend_from_slice(line.source.as_bytes());
            if let Some(pid) = line.pid {
                let _ = write!(out, "[{}]", pid);
            }
            out.extend_from_slice(b": ");
            if line.show_level {
                match line.level {
                    0..=3 => out.extend_from_slice(b"error: "),
                    4 => out.extend_from_slice(b"warning: "),
                    7 => out.extend_from_slice(b"debug: "),
                    _ => {}
                }
            }
            out.extend_from_slice(line.msg);
        }
        Format::Json => {
            let json = |s: &str| serde_json::to_string(s).unwrap_or_default();
            let _ = write!(out, "{{\"source\":{}", json(line.source));
            if let Some(pid) = line.pid {
                let _ = write!(out, ",\"pid\":{}", pid);
            }
            let _ = write!(
                out,
                ",\"level\":\"{}\",\"stream\":\"{}\",\"msg\":{}}}",
                LEVELS[(line.level & 7) as usize],
                match line.stream {
                    Stream::Stdout => "stdout",
                    Stream::Stderr => "stderr",
                },
                json(&String::from_utf8_lossy(line.msg))
            );
        }
    }
    out.push(b'\n');
    // A broken or full log pipe must not take the manager down; nothing to report it to.
    let _ = match line.stream {
        Stream::Stdout => {
            let mut out_lock = std::io::stdout().lock();
            out_lock.write_all(&out).and_then(|_| out_lock.flush())
        }
        Stream::Stderr => std::io::stderr().lock().write_all(&out),
    };
}

/// Splits a byte stream into lines. A line without a newline is held back until the rest
/// arrives, the writer goes away (`flush`), or it reaches LINE_MAX.
#[derive(Default)]
pub struct LineBuffer {
    buf: Vec<u8>,
}

impl LineBuffer {
    pub fn push(&mut self, data: &[u8], mut f: impl FnMut(&[u8])) {
        self.buf.extend_from_slice(data);
        let mut start = 0;
        loop {
            let rest = &self.buf[start..];
            match rest.iter().position(|b| *b == b'\n') {
                Some(i) if i <= LINE_MAX => {
                    f(strip_cr(&rest[..i]));
                    start += i + 1;
                }
                _ if rest.len() >= LINE_MAX => {
                    f(&rest[..LINE_MAX]);
                    start += LINE_MAX;
                }
                _ => break,
            }
        }
        self.buf.drain(..start);
    }

    pub fn flush(&mut self, mut f: impl FnMut(&[u8])) {
        if !self.buf.is_empty() {
            f(strip_cr(&self.buf));
            self.buf.clear();
        }
    }
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// A `<N>` syslog level prefix at the start of a line (SyslogLevelPrefix=), as written by
/// sd-daemon's SD_ERR and friends.
pub fn split_level_prefix(line: &[u8]) -> Option<(u8, &[u8])> {
    match line {
        [b'<', d @ b'0'..=b'7', b'>', rest @ ..] => Some((d - b'0', rest)),
        _ => None,
    }
}

/// How a service's output pipe is logged.
#[derive(Clone, Debug)]
pub struct PipeSettings {
    pub unit: UnitId,
    pub stream: Stream,
    /// SyslogLevel=: the level of lines without a prefix.
    pub level: u8,
    /// SyslogLevelPrefix=
    pub parse_prefix: bool,
}

struct Pipe {
    settings: PipeSettings,
    buf: LineBuffer,
}

fn emit_service_line(settings: &PipeSettings, line: &[u8]) {
    let (level, msg) = match settings.parse_prefix {
        true => split_level_prefix(line).unwrap_or((settings.level, line)),
        false => (settings.level, line),
    };
    emit(&Line {
        source: &settings.unit.name,
        pid: None,
        level,
        stream: settings.stream,
        msg,
        show_level: false,
    });
}

impl Pipe {
    /// Reads what is in the pipe now (the read end is non-blocking). Returns false once
    /// the pipe is closed.
    fn read_available(&mut self, fd: RawFd) -> bool {
        let mut buf = [0u8; 64 * 1024];
        loop {
            match nix::unistd::read(fd, &mut buf) {
                Ok(0) => return false,
                Ok(n) => {
                    let settings = &self.settings;
                    self.buf.push(&buf[..n], |l| emit_service_line(settings, l));
                    if n < buf.len() {
                        return true;
                    }
                }
                Err(nix::Error::EINTR) => continue,
                Err(_) => return true,
            }
        }
    }

    fn flush(&mut self) {
        let settings = &self.settings;
        self.buf.flush(|l| emit_service_line(settings, l));
    }
}

/// Services' output pipes, by read end. Pipes live as long as the manager (they are
/// reused across restarts), so entries are never removed.
static PIPES: Mutex<Option<HashMap<RawFd, Pipe>>> = Mutex::new(None);
/// Written to when a pipe is added, so the output thread picks it up.
static WAKE: OnceLock<(RawFd, RawFd)> = OnceLock::new();

fn wake_pipe() -> (RawFd, RawFd) {
    *WAKE.get_or_init(|| {
        nix::unistd::pipe2(nix::fcntl::OFlag::O_CLOEXEC | nix::fcntl::OFlag::O_NONBLOCK)
            .expect("could not create the output thread's wake pipe")
    })
}

/// A new pipe for a service's stdout or stderr: (read end, write end). Both ends are
/// close-on-exec, so they don't leak into other services; the service gets the write end
/// through dup2(). The output thread reads and logs it.
pub fn new_service_pipe(settings: PipeSettings) -> nix::Result<(RawFd, RawFd)> {
    let (r, w) = nix::unistd::pipe2(nix::fcntl::OFlag::O_CLOEXEC)?;
    let flags = nix::fcntl::OFlag::from_bits_truncate(nix::fcntl::fcntl(
        r,
        nix::fcntl::FcntlArg::F_GETFL,
    )?);
    nix::fcntl::fcntl(
        r,
        nix::fcntl::FcntlArg::F_SETFL(flags | nix::fcntl::OFlag::O_NONBLOCK),
    )?;
    PIPES.lock().unwrap().get_or_insert_with(HashMap::new).insert(
        r,
        Pipe {
            settings,
            buf: LineBuffer::default(),
        },
    );
    let _ = nix::unistd::write(wake_pipe().1, &[1]);
    Ok((r, w))
}

/// Reads and logs services' output until the manager exits.
pub fn start_output_thread() {
    let wake = wake_pipe().0;
    std::thread::spawn(move || loop {
        let fds: Vec<RawFd> = PIPES
            .lock()
            .unwrap()
            .as_ref()
            .map(|p| p.keys().copied().collect())
            .unwrap_or_default();
        let mut pollfds: Vec<nix::poll::PollFd> = std::iter::once(wake)
            .chain(fds.iter().copied())
            .map(|fd| nix::poll::PollFd::new(fd, nix::poll::PollFlags::POLLIN))
            .collect();
        if nix::poll::poll(&mut pollfds, -1).is_err() {
            continue;
        }
        let ready = |i: usize| {
            pollfds[i].revents().map_or(false, |r| {
                r.intersects(nix::poll::PollFlags::POLLIN | nix::poll::PollFlags::POLLHUP)
            })
        };
        if ready(0) {
            let mut buf = [0u8; 64];
            while matches!(nix::unistd::read(wake, &mut buf), Ok(n) if n > 0) {}
        }
        let mut pipes = PIPES.lock().unwrap();
        let Some(pipes) = pipes.as_mut() else { continue };
        for (i, fd) in fds.iter().enumerate() {
            if ready(i + 1) {
                if let Some(pipe) = pipes.get_mut(fd) {
                    pipe.read_available(*fd);
                }
            }
        }
    });
}

/// A process of `unit` exited: log what it left in its pipes, including a last line
/// without a newline.
pub fn process_exited(unit: &UnitId) {
    let mut pipes = PIPES.lock().unwrap();
    for (fd, pipe) in pipes.iter_mut().flatten() {
        if pipe.settings.unit == *unit {
            pipe.read_available(*fd);
            pipe.flush();
        }
    }
}

/// Before the manager exits: log everything still in the pipes.
pub fn drain_all() {
    let mut pipes = match PIPES.try_lock() {
        Ok(p) => p,
        // the output thread is stuck writing; don't hang the exit on it
        Err(_) => return,
    };
    for (fd, pipe) in pipes.iter_mut().flatten() {
        pipe.read_available(*fd);
        pipe.flush();
    }
}

/// Output of a command whose stdout/stderr was captured whole (not through a pipe).
pub fn emit_captured(settings: &PipeSettings, data: &[u8]) {
    let mut buf = LineBuffer::default();
    buf.push(data, |l| emit_service_line(settings, l));
    buf.flush(|l| emit_service_line(settings, l));
}
