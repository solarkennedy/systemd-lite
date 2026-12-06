//! Receives what programs send to syslog and to the journal, and logs it like service
//! output. Without this, daemons that log through syslog(3) (cron, sshd, postfix, ...)
//! would be silent in a container: nothing listens on /dev/log there.
//!
//! Listens on `<journal dir>/dev-log` (syslog, what /dev/log points to under systemd) and
//! `<journal dir>/socket` (journald's native protocol, sd_journal_print()). As PID 1 it
//! also creates /dev/log pointing to the former, if the image has none.
//!
//! Messages at warning level and worse go to stderr, the rest to stdout.

use log::{info, trace, warn};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixDatagram;
use std::path::Path;

use crate::output::{self, Line, Stream};

pub fn start(journal_dir: &Path) {
    let mut sockets = Vec::new();
    if let Err(e) = std::fs::create_dir_all(journal_dir) {
        info!("Not receiving syslog messages: can't create {:?}: {}", journal_dir, e);
        return;
    }
    let dev_log = journal_dir.join("dev-log");
    if let Some(s) = listen(&dev_log) {
        sockets.push((s, Protocol::Syslog));
        if nix::unistd::getpid().as_raw() == 1 {
            link_dev_log(&dev_log);
        }
    }
    if let Some(s) = listen(&journal_dir.join("socket")) {
        sockets.push((s, Protocol::Journal));
    }
    if sockets.is_empty() {
        return;
    }
    std::thread::spawn(move || receive(sockets));
}

#[derive(Clone, Copy)]
enum Protocol {
    Syslog,
    Journal,
}

/// Binds a datagram socket anyone may write to, unless something already listens there
/// (journald on a host, a syslog daemon started earlier).
fn listen(path: &Path) -> Option<UnixDatagram> {
    if path.exists() || path.symlink_metadata().is_ok() {
        if UnixDatagram::unbound().and_then(|s| s.connect(path)).is_ok() {
            info!("{:?} is already served by another program; leaving it alone", path);
            return None;
        }
        let _ = std::fs::remove_file(path);
    }
    match UnixDatagram::bind(path) {
        Ok(s) => {
            let _ = nix::fcntl::fcntl(
                s.as_raw_fd(),
                nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
            );
            // services running as other users log here too
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666));
            trace!("Receiving log messages on {:?}", path);
            Some(s)
        }
        Err(e) => {
            info!("Not receiving log messages on {:?}: {}", path, e);
            None
        }
    }
}

/// /dev/log is where syslog(3) sends to. Container runtimes give a fresh /dev without it.
fn link_dev_log(target: &Path) {
    let dev_log = Path::new("/dev/log");
    if dev_log.symlink_metadata().is_ok() {
        if UnixDatagram::unbound().and_then(|s| s.connect(dev_log)).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(dev_log);
    }
    if let Err(e) = std::os::unix::fs::symlink(target, dev_log) {
        warn!("Could not create /dev/log, syslog messages will be lost: {}", e);
    }
}

fn receive(sockets: Vec<(UnixDatagram, Protocol)>) {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let mut pollfds: Vec<nix::poll::PollFd> = sockets
            .iter()
            .map(|(s, _)| nix::poll::PollFd::new(s.as_raw_fd(), nix::poll::PollFlags::POLLIN))
            .collect();
        if nix::poll::poll(&mut pollfds, -1).is_err() {
            continue;
        }
        for (i, (socket, protocol)) in sockets.iter().enumerate() {
            if pollfds[i].revents().map_or(true, |r| r.is_empty()) {
                continue;
            }
            let Ok(n) = socket.recv(&mut buf) else { continue };
            let msg = match protocol {
                Protocol::Syslog => parse_syslog(&buf[..n]),
                Protocol::Journal => parse_journal(&buf[..n]),
            };
            log_message(&msg);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub level: u8,
    pub ident: Option<String>,
    pub pid: Option<i32>,
    pub text: std::borrow::Cow<'a, [u8]>,
}

fn log_message(msg: &Message) {
    let source = msg.ident.as_deref().unwrap_or("syslog");
    let stream = if msg.level <= output::LEVEL_WARNING {
        Stream::Stderr
    } else {
        Stream::Stdout
    };
    for line in msg.text.split(|b| *b == b'\n') {
        if line.is_empty() && msg.text.len() > 0 {
            continue;
        }
        for chunk in line.chunks(output::LINE_MAX) {
            output::emit(&Line {
                source,
                pid: msg.pid,
                level: msg.level,
                stream,
                msg: chunk,
                show_level: false,
            });
        }
    }
}

/// A syslog datagram: `<PRI>` followed by RFC 3164 (`Dec  5 14:02:11 tag[pid]: text`,
/// what glibc sends; the timestamp and hostname are optional) or RFC 5424
/// (`1 timestamp host app procid msgid structured-data text`).
pub fn parse_syslog(data: &[u8]) -> Message<'_> {
    let data = trim_end(data);
    let mut level = output::LEVEL_INFO;
    let mut rest = data;
    if let Some(end) = data.iter().take(5).position(|b| *b == b'>') {
        if data.first() == Some(&b'<') {
            if let Some(pri) = std::str::from_utf8(&data[1..end]).ok().and_then(|s| s.parse::<u32>().ok()) {
                level = (pri & 7) as u8;
                rest = &data[end + 1..];
            }
        }
    }

    if let Some(after) = rest.strip_prefix(b"1 ") {
        return parse_rfc5424(after, level);
    }

    // "Mmm dd hh:mm:ss "
    if rest.len() >= 16
        && rest[3] == b' '
        && rest[6] == b' '
        && rest[9] == b':'
        && rest[12] == b':'
        && rest[15] == b' '
    {
        rest = &rest[16..];
    }

    let (ident, pid, text) = split_tag(rest);
    Message {
        level,
        ident,
        pid,
        text: text.into(),
    }
}

/// "tag[pid]: text", "tag: text", or with a hostname in front: "host tag[pid]: text".
fn split_tag(s: &[u8]) -> (Option<String>, Option<i32>, &[u8]) {
    let Some(colon) = s.windows(2).take(256).position(|w| w == b": ") else {
        return (None, None, s);
    };
    let head = &s[..colon];
    let text = &s[colon + 2..];
    let tag = match head.iter().filter(|b| **b == b' ').count() {
        0 => head,
        1 => &head[head.iter().position(|b| *b == b' ').unwrap() + 1..],
        _ => return (None, None, s),
    };
    let Ok(tag) = std::str::from_utf8(tag) else {
        return (None, None, s);
    };
    if tag.is_empty() {
        return (None, None, s);
    }
    match tag.strip_suffix(']').and_then(|t| t.split_once('[')) {
        Some((name, pid)) => match pid.parse::<i32>() {
            Ok(pid) => (Some(name.to_owned()), Some(pid), text),
            Err(_) => (Some(tag.to_owned()), None, text),
        },
        None => (Some(tag.to_owned()), None, text),
    }
}

fn parse_rfc5424(s: &[u8], level: u8) -> Message<'_> {
    // timestamp host app procid msgid
    let mut fields = Vec::new();
    let mut rest = s;
    for _ in 0..5 {
        let end = rest.iter().position(|b| *b == b' ').unwrap_or(rest.len());
        fields.push(&rest[..end]);
        rest = rest.get(end + 1..).unwrap_or(&[]);
    }
    // structured data: "-" or one or more [id key="value" ...]
    if rest.first() == Some(&b'-') {
        rest = rest.get(2..).unwrap_or(&[]);
    } else {
        while rest.first() == Some(&b'[') {
            let mut escaped = false;
            let mut in_quotes = false;
            let mut end = rest.len();
            for (i, b) in rest.iter().enumerate() {
                match b {
                    _ if escaped => escaped = false,
                    b'\\' => escaped = true,
                    b'"' => in_quotes = !in_quotes,
                    b']' if !in_quotes => {
                        end = i + 1;
                        break;
                    }
                    _ => {}
                }
            }
            rest = rest.get(end..).unwrap_or(&[]);
        }
        rest = rest.strip_prefix(b" ").unwrap_or(rest);
    }
    let rest = rest.strip_prefix("\u{feff}".as_bytes()).unwrap_or(rest);
    let field = |i: usize| {
        fields
            .get(i)
            .filter(|f| **f != b"-" && !f.is_empty())
            .and_then(|f| std::str::from_utf8(f).ok())
    };
    Message {
        level,
        ident: field(2).map(str::to_owned),
        pid: field(3).and_then(|p| p.parse().ok()),
        text: rest.into(),
    }
}

/// journald's native protocol: `KEY=value` lines, or for values with newlines `KEY`, a
/// newline, a little-endian 64 bit length, the value and a newline.
pub fn parse_journal(mut data: &[u8]) -> Message<'_> {
    let mut msg = Message {
        level: output::LEVEL_INFO,
        ident: None,
        pid: None,
        text: std::borrow::Cow::Borrowed(&[]),
    };
    while !data.is_empty() {
        let Some(nl) = data.iter().position(|b| *b == b'\n') else {
            break;
        };
        let line = &data[..nl];
        let (key, value): (&[u8], &[u8]) = match line.iter().position(|b| *b == b'=') {
            Some(eq) => {
                data = &data[nl + 1..];
                (&line[..eq], &line[eq + 1..])
            }
            None => {
                let rest = &data[nl + 1..];
                if rest.len() < 8 {
                    break;
                }
                let len = u64::from_le_bytes(std::convert::TryInto::<[u8; 8]>::try_into(&rest[..8]).unwrap()) as usize;
                if rest.len() < 8 + len {
                    break;
                }
                data = rest.get(8 + len + 1..).unwrap_or(&[]);
                (line, &rest[8..8 + len])
            }
        };
        match key {
            b"MESSAGE" => msg.text = std::borrow::Cow::Borrowed(trim_end(value)),
            b"PRIORITY" => {
                if let Some(l) = std::str::from_utf8(value).ok().and_then(|v| v.parse::<u8>().ok()) {
                    msg.level = l & 7;
                }
            }
            b"SYSLOG_IDENTIFIER" => msg.ident = Some(String::from_utf8_lossy(value).into_owned()),
            b"SYSLOG_PID" => msg.pid = std::str::from_utf8(value).ok().and_then(|v| v.parse().ok()),
            _ => {}
        }
    }
    msg
}

fn trim_end(mut s: &[u8]) -> &[u8] {
    while let [rest @ .., b'\n' | b'\0' | b'\r'] = s {
        s = rest;
    }
    s
}
