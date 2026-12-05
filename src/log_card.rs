//! Vita stdout/stderr mirror. The buffer is also exercised by the host unit gate.
use std::io::Write;

const TRUNCATED: &[u8] = b"[lg/log-card] truncated\n";
const GAP_PREFIX: &str = "[lg/log-card] dropped ";
const GAP_SUFFIX: &str = " bytes\n";
const GAP_MAX: usize = GAP_PREFIX.len() + 20 + GAP_SUFFIX.len();
const FILE_LIMIT: usize = 8 * 1024 * 1024;
const PENDING_LIMIT: usize = 2 * 1024 * 1024;

pub(crate) fn valid_path(path: &str) -> bool {
    path.strip_prefix("ux0:data/alice/private/lg-log-")
        .and_then(|name| name.strip_suffix(".txt"))
        .is_some_and(|tag| {
            !tag.is_empty() && tag.len() <= 150
                && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

struct Buffer {
    bytes: Vec<u8>,
    complete: usize,
    written: usize,
    dropped: usize,
    truncated: bool,
}

impl Buffer {
    fn new() -> Self {
        Self { bytes: Vec::new(), complete: 0, written: 0, dropped: 0, truncated: false }
    }

    fn reserve(&mut self, capacity: usize) -> Result<(), std::collections::TryReserveError> {
        self.bytes.try_reserve_exact(capacity - self.bytes.len())
    }

    fn push(&mut self, bytes: &[u8], pending_limit: usize) {
        if self.truncated {
            return;
        }
        if self.dropped != 0 {
            self.dropped = self.dropped.saturating_add(bytes.len());
            return;
        }

        let file_room = FILE_LIMIT - TRUNCATED.len() - self.written;
        let room = pending_limit.min(file_room) - self.bytes.len();
        let prefix = &bytes[..room.min(bytes.len())];
        if let Some(last) = prefix.iter().rposition(|&b| b == b'\n') {
            self.complete = self.bytes.len() + last + 1;
        }
        self.bytes.extend_from_slice(prefix);
        if prefix.len() < bytes.len() {
            self.dropped = (self.bytes.len() - self.complete)
                .saturating_add(bytes.len() - prefix.len());
            self.bytes.truncate(self.complete);
            self.truncated = file_room <= pending_limit;
        }
    }

    // Both vectors are preallocated. Keep any partial line for the next flush
    // and hand off the complete prefix without copying it.
    fn stage(&mut self, ready: &mut Vec<u8>, finishing: bool) {
        ready.clear();
        let end = if finishing { self.bytes.len() } else { self.complete };
        ready.extend_from_slice(&self.bytes[end..]);
        std::mem::swap(&mut self.bytes, ready);
        ready.truncate(end);
        self.complete = 0;
        self.written += end;

        if self.dropped != 0 {
            let gap_len = GAP_PREFIX.len() + self.dropped.ilog10() as usize + 1 + GAP_SUFFIX.len();
            if !self.truncated && gap_len <= FILE_LIMIT - TRUNCATED.len() - self.written {
                let _ = write!(ready, "{GAP_PREFIX}{}{GAP_SUFFIX}", self.dropped);
                self.written += gap_len;
            } else {
                ready.extend_from_slice(TRUNCATED);
                self.truncated = true;
            }
            self.dropped = 0;
        }
    }
}

/// The card calls one flush needs. The Vita implementation is `vita::Sce`; tests record calls.
trait CardSystem {
    type File;
    /// Open the reserved file for appending. Never creates it: a missing file is an error.
    fn open_append(&mut self, path: &std::ffi::CStr) -> std::io::Result<Self::File>;
    fn write(&mut self, file: &mut Self::File, bytes: &[u8]) -> std::io::Result<usize>;
    fn sync(&mut self, file: &mut Self::File) -> std::io::Result<()>;
    fn close(&mut self, file: Self::File) -> std::io::Result<()>;
}

/// Write one staged flush through a descriptor that lives only for this flush, so no card
/// descriptor is held across a PS-button suspend between flushes. The staged bytes are offered
/// once: on any error the caller stops capturing instead of replaying a partly written buffer.
fn append_flush<S: CardSystem>(system: &mut S, path: &std::ffi::CStr, bytes: &[u8], sync: bool)
    -> std::io::Result<()> {
    let mut file = system.open_append(path)?;
    let mut rest = bytes;
    let mut write = Ok(());
    while !rest.is_empty() {
        match system.write(&mut file, rest) {
            Ok(0) => { write = Err(std::io::ErrorKind::WriteZero.into()); break; }
            Ok(n) => rest = &rest[n.min(rest.len())..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => { write = Err(error); break; }
        }
    }
    let sync = if sync { system.sync(&mut file) } else { Ok(()) };
    let close = system.close(file);
    write.and(sync).and(close)
}

#[cfg(target_os = "vita")]
mod vita;

#[cfg(target_os = "vita")]
pub(crate) use vita::{begin_config, configure, flush};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_card_path_stays_directly_in_private() {
        assert!(valid_path("ux0:data/alice/private/lg-log-D2-arm_1-4.txt"));
        for bad in [
            "",
            "uma0:data/alice/private/lg-log-s-a-1.txt",
            "ux0:/data/alice/private/lg-log-s-a-1.txt",
            "ux0:data/alice/private/../lg-log-s-a-1.txt",
            "ux0:data/alice/private/lg-log-../a-1.txt",
            "ux0:data/alice/private/lg-log-..\\a-1.txt",
            "ux0:data/alice/private/lg-log-a\0.txt",
            "ux0:data/alice/private/vita_renderer.json",
        ] {
            assert!(!valid_path(bad), "{bad:?}");
        }
    }

    fn drain(buffer: &mut Buffer, out: &mut Vec<u8>, finishing: bool) {
        let mut ready = Vec::with_capacity(PENDING_LIMIT + GAP_MAX);
        buffer.stage(&mut ready, finishing);
        out.extend_from_slice(&ready);
    }

    #[test]
    fn log_card_keeps_partial_line_until_next_boundary() {
        let mut buffer = Buffer::new();
        buffer.reserve(PENDING_LIMIT + GAP_MAX).unwrap();
        let mut out = Vec::new();
        buffer.push(b"stdout\nstder", PENDING_LIMIT);
        drain(&mut buffer, &mut out, false);
        assert_eq!(out, b"stdout\n");
        buffer.push(b"r\nlast", PENDING_LIMIT);
        drain(&mut buffer, &mut out, false);
        drain(&mut buffer, &mut out, true);
        assert_eq!(out, b"stdout\nstderr\nlast");
    }

    #[test]
    fn log_card_recovers_from_pending_overflow_including_config_staging() {
        let mut buffer = Buffer::new();
        let mut out = Vec::new();
        buffer.push(b"first\nunfinished", 12);
        buffer.push(b" tail\n", 12);
        drain(&mut buffer, &mut out, false);
        buffer.push(b"second\n", PENDING_LIMIT);
        drain(&mut buffer, &mut out, false);
        buffer.push(b"quit", PENDING_LIMIT);
        drain(&mut buffer, &mut out, true);
        assert_eq!(out, b"first\n[lg/log-card] dropped 16 bytes\nsecond\nquit");
    }

    #[test]
    fn log_card_keeps_one_terminal_marker_at_file_limit() {
        let mut buffer = Buffer::new();
        let committed = FILE_LIMIT - TRUNCATED.len() - 12;
        buffer.written = committed;
        let mut out = Vec::new();
        buffer.push(b"first\nsecond unfinished\n", PENDING_LIMIT);
        drain(&mut buffer, &mut out, false);
        buffer.push(b"ignored\n", PENDING_LIMIT);
        drain(&mut buffer, &mut out, true);
        assert_eq!(out, b"first\n[lg/log-card] truncated\n");
        assert!(committed + out.len() <= FILE_LIMIT);
    }

    /// A card file model: `exists` is the reserved file, `stale` fails the next calls.
    #[derive(Default)]
    struct Card { exists: bool, data: Vec<u8>, calls: Vec<&'static str>, open: usize,
                  short_writes: bool, fail_open: Option<i32>, fail_write: Option<i32> }
    impl CardSystem for Card {
        type File = ();
        fn open_append(&mut self, _: &std::ffi::CStr) -> std::io::Result<()> {
            self.calls.push("open");
            if let Some(code) = self.fail_open { return Err(std::io::Error::from_raw_os_error(code)); }
            if !self.exists { return Err(std::io::ErrorKind::NotFound.into()); }
            self.open += 1;
            Ok(())
        }
        fn write(&mut self, _: &mut (), bytes: &[u8]) -> std::io::Result<usize> {
            self.calls.push("write");
            if let Some(code) = self.fail_write.take() { return Err(std::io::Error::from_raw_os_error(code)); }
            let n = if self.short_writes { bytes.len().min(3) } else { bytes.len() };
            self.data.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn sync(&mut self, _: &mut ()) -> std::io::Result<()> { self.calls.push("sync"); Ok(()) }
        fn close(&mut self, _: ()) -> std::io::Result<()> {
            self.calls.push("close");
            self.open -= 1;
            Ok(())
        }
    }

    #[test]
    fn log_card_flush_opens_appends_and_closes_each_time() {
        let path = c"ux0:/data/alice/private/lg-log-t.txt";
        let mut card = Card { exists: true, short_writes: true, ..Card::default() };
        append_flush(&mut card, path, b"first\n", false).unwrap();
        assert_eq!(card.open, 0, "no descriptor survives a flush");
        append_flush(&mut card, path, b"second\n", true).unwrap();
        assert_eq!(card.data, b"first\nsecond\n");
        assert_eq!(card.open, 0);
        assert_eq!(card.calls.iter().filter(|&&c| c == "open").count(), 2);
        assert_eq!(card.calls.iter().filter(|&&c| c == "sync").count(), 1);
        assert_eq!(card.calls.last(), Some(&"close"));
    }

    #[test]
    fn log_card_flush_never_creates_or_replays() {
        let path = c"ux0:/data/alice/private/lg-log-t.txt";
        let mut missing = Card::default();
        assert_eq!(append_flush(&mut missing, path, b"line\n", false).unwrap_err().kind(),
            std::io::ErrorKind::NotFound);
        assert!(!missing.exists && missing.data.is_empty() && missing.calls == ["open"]);

        let mut stale = Card { exists: true, fail_open: Some(-2147418093), ..Card::default() };
        assert_eq!(append_flush(&mut stale, path, b"line\n", true).unwrap_err().raw_os_error(),
            Some(-2147418093));
        assert_eq!(stale.calls, ["open"]);

        // A failed write is reported once and still closes; the caller then stops capturing.
        let mut failed = Card { exists: true, short_writes: true, fail_write: Some(19), ..Card::default() };
        assert_eq!(append_flush(&mut failed, path, b"abcdef\n", true).unwrap_err().raw_os_error(), Some(19));
        assert_eq!(failed.calls, ["open", "write", "sync", "close"]);
        assert!(failed.data.is_empty() && failed.open == 0);
    }
}
