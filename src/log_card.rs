//! Vita stdout/stderr mirror. The buffer is also exercised by the host unit gate.
use std::io::{self, Write};

const TRUNCATED: &[u8] = b"[lg/log-card] truncated\n";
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
    truncated: bool,
}

impl Buffer {
    fn new() -> Self {
        Self { bytes: Vec::new(), complete: 0, written: 0, truncated: false }
    }

    fn reserve(&mut self, capacity: usize) -> Result<(), std::collections::TryReserveError> {
        self.bytes.try_reserve_exact(capacity - self.bytes.len())
    }

    fn push(&mut self, bytes: &[u8], pending_limit: usize, file_limit: usize) {
        if self.truncated {
            return;
        }
        let room = pending_limit.min(file_limit - TRUNCATED.len() - self.written)
            - self.bytes.len();
        let prefix = &bytes[..room.min(bytes.len())];
        if let Some(last) = prefix.iter().rposition(|&b| b == b'\n') {
            self.complete = self.bytes.len() + last + 1;
        }
        self.bytes.extend_from_slice(prefix);
        if prefix.len() < bytes.len() {
            self.bytes.truncate(self.complete);
            self.truncated = true;
        }
    }

    fn drain(&mut self, out: &mut impl Write, finishing: bool) -> io::Result<()> {
        let end = if finishing { self.bytes.len() } else { self.complete };
        out.write_all(&self.bytes[..end])?;
        self.written += end;
        self.bytes.drain(..end);
        self.complete = 0;
        if self.truncated && self.written <= FILE_LIMIT - TRUNCATED.len() {
            out.write_all(TRUNCATED)?;
            // A later boundary or shutdown must never repeat the marker.
            self.written = FILE_LIMIT;
        }
        Ok(())
    }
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

    #[test]
    fn log_card_keeps_partial_line_until_next_boundary() {
        let mut buffer = Buffer::new();
        buffer.reserve(PENDING_LIMIT).unwrap();
        let mut out = Vec::new();
        buffer.push(b"stdout\nstder", PENDING_LIMIT, FILE_LIMIT);
        buffer.drain(&mut out, false).unwrap();
        assert_eq!(out, b"stdout\n");
        buffer.push(b"r\nlast", PENDING_LIMIT, FILE_LIMIT);
        buffer.drain(&mut out, false).unwrap();
        buffer.drain(&mut out, true).unwrap();
        assert_eq!(out, b"stdout\nstderr\nlast");
    }

    #[test]
    fn log_card_truncates_on_line_boundary_at_both_limits() {
        for (pending, committed) in [(12, 0), (PENDING_LIMIT, FILE_LIMIT - TRUNCATED.len() - 12)] {
            let mut buffer = Buffer::new();
            buffer.written = committed;
            let mut out = Vec::new();
            buffer.push(b"first\nsecond", pending, FILE_LIMIT);
            buffer.drain(&mut out, false).unwrap();
            buffer.push(b" unfinished\n", pending, FILE_LIMIT);
            buffer.drain(&mut out, false).unwrap();
            buffer.push(b"ignored\n", pending, FILE_LIMIT);
            buffer.drain(&mut out, true).unwrap();
            assert_eq!(out, b"first\n[lg/log-card] truncated\n");
            assert!(committed + out.len() <= FILE_LIMIT);
        }
    }
}
