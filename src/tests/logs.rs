use crate::output::{parse_level, split_level_prefix, LineBuffer, LINE_MAX};
use crate::syslog::{parse_journal, parse_syslog};

fn lines(chunks: &[&[u8]]) -> (Vec<Vec<u8>>, LineBuffer) {
    let mut buf = LineBuffer::default();
    let mut out = Vec::new();
    for c in chunks {
        buf.push(c, |l| out.push(l.to_vec()));
    }
    (out, buf)
}

#[test]
fn lines_are_split_and_partial_lines_held_back() {
    let (out, mut buf) = lines(&[b"one\ntw", b"o\r\n\nthr", b"ee"]);
    assert_eq!(out, vec![b"one".to_vec(), b"two".to_vec(), b"".to_vec()]);
    let mut rest = Vec::new();
    buf.flush(|l| rest.push(l.to_vec()));
    assert_eq!(rest, vec![b"three".to_vec()]);
}

#[test]
fn long_lines_are_split_at_line_max() {
    let long = vec![b'x'; LINE_MAX * 2 + 10];
    let (out, mut buf) = lines(&[&long]);
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|l| l.len() == LINE_MAX));
    let mut rest = Vec::new();
    buf.flush(|l| rest.push(l.len()));
    assert_eq!(rest, vec![10]);
}

#[test]
fn level_prefixes_and_names() {
    assert_eq!(split_level_prefix(b"<3>disk full"), Some((3, &b"disk full"[..])));
    assert_eq!(split_level_prefix(b"<9>no"), None);
    assert_eq!(split_level_prefix(b"plain"), None);
    assert_eq!(parse_level("warning"), Some(4));
    assert_eq!(parse_level("err"), Some(3));
    assert_eq!(parse_level("5"), Some(5));
    assert_eq!(parse_level("loud"), None);
}

#[test]
fn syslog_rfc3164_as_glibc_sends_it() {
    let m = parse_syslog(b"<86>Dec  5 14:02:11 sshd[123]: Accepted publickey for root\n");
    assert_eq!(m.level, 6);
    assert_eq!(m.ident.as_deref(), Some("sshd"));
    assert_eq!(m.pid, Some(123));
    assert_eq!(&*m.text, b"Accepted publickey for root");

    let m = parse_syslog(b"<11>CRON: no pid here");
    assert_eq!((m.level, m.ident.as_deref(), m.pid), (3, Some("CRON"), None));

    // with a hostname
    let m = parse_syslog(b"<13>Dec  5 14:02:11 web-1 app[7]: hi");
    assert_eq!((m.ident.as_deref(), m.pid, &*m.text), (Some("app"), Some(7), &b"hi"[..]));

    // no tag at all
    let m = parse_syslog(b"<14>just some words: and more words");
    assert_eq!(m.ident, None);
    assert_eq!(&*m.text, b"just some words: and more words");
}

#[test]
fn syslog_rfc5424() {
    let m = parse_syslog(
        b"<12>1 2026-12-05T14:02:11Z host app 42 ID47 [ex@1 k=\"a]b\"] the message",
    );
    assert_eq!(m.level, 4);
    assert_eq!((m.ident.as_deref(), m.pid), (Some("app"), Some(42)));
    assert_eq!(&*m.text, b"the message");
    let m = parse_syslog(b"<14>1 - - - - - - plain");
    assert_eq!((m.ident, m.pid, &*m.text), (None, None, &b"plain"[..]));
}

#[test]
fn journal_native_protocol() {
    let mut data = b"PRIORITY=3\nSYSLOG_IDENTIFIER=app\nSYSLOG_PID=9\nMESSAGE\n".to_vec();
    let msg = b"two\nlines";
    data.extend((msg.len() as u64).to_le_bytes());
    data.extend(msg);
    data.extend(b"\nCODE_FILE=x.c\n");
    let m = parse_journal(&data);
    assert_eq!(m.level, 3);
    assert_eq!((m.ident.as_deref(), m.pid), (Some("app"), Some(9)));
    assert_eq!(&*m.text, b"two\nlines");
}
