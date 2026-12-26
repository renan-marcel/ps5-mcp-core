//! Fixed-capacity `#![no_std]` string buffer and UTF-8-safe JSON string escaper.

use core::fmt::{self, Write};

pub struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
    overflowed: bool,
}

impl<const N: usize> Default for StackBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> StackBuf<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
            overflowed: false,
        }
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn remaining(&self) -> usize {
        N.saturating_sub(self.len)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_overflowed(&self) -> bool {
        self.overflowed
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.overflowed = false;
    }

    pub fn try_push_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        if bytes.len() > N.saturating_sub(self.len) {
            self.overflowed = true;
            return Err(fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

impl<const N: usize> fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.try_push_str(s)
    }
}

/// Exact UTF-8 byte length that [`write_json_escaped`] will emit for `raw`.
pub fn json_escaped_len(raw: &str) -> usize {
    let mut total = 0usize;
    for b in raw.bytes() {
        total += match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' => 2,
            0x00..=0x1F => 6,
            _ => 1,
        };
    }
    total
}

/// Write `raw` into `out` escaped for inclusion inside a JSON string literal,
/// preserving valid multibyte UTF-8 sequences intact and propagating write errors.
pub fn write_json_escaped<W: Write + ?Sized>(out: &mut W, raw: &str) -> fmt::Result {
    let bytes = raw.as_bytes();
    let mut chunk_start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0x00..=0x1F => None,
            _ => continue,
        };
        if i > chunk_start {
            out.write_str(&raw[chunk_start..i])?;
        }
        if let Some(s) = esc {
            out.write_str(s)?;
        } else {
            write!(out, "\\u{:04x}", b)?;
        }
        chunk_start = i + 1;
    }
    if chunk_start < bytes.len() {
        out.write_str(&raw[chunk_start..])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_json_control_chars_quotes_and_multibyte_utf8() {
        let input = "Ação 🎮 \"quote\" \\slash\\\nline\r\t\x00\x1f";
        let mut buf = StackBuf::<128>::new();
        write_json_escaped(&mut buf, input).unwrap();
        assert_eq!(
            buf.as_str(),
            "Ação 🎮 \\\"quote\\\" \\\\slash\\\\\\nline\\r\\t\\u0000\\u001f"
        );
        assert_eq!(buf.len(), json_escaped_len(input));
        assert!(!buf.is_overflowed());
    }

    #[test]
    fn stack_buf_detects_overflow_without_partial_utf8() {
        let mut buf = StackBuf::<6>::new();
        buf.write_str("ok").unwrap();
        assert_eq!(buf.remaining(), 4);
        // "🎮" is 4 bytes, "A🎮" is 5 bytes -> must fail without writing partial prefix.
        assert!(buf.write_str("A🎮").is_err());
        assert!(buf.is_overflowed());
        assert_eq!(buf.as_str(), "ok");

        buf.clear();
        assert!(!buf.is_overflowed());
        assert_eq!(buf.len(), 0);
        buf.write_str("Ação").unwrap(); // 1 + 2 + 2 + 1 = 6 bytes exact fit
        assert_eq!(buf.as_str(), "Ação");
    }

    #[test]
    fn write_json_escaped_propagates_overflow_error() {
        let mut buf = StackBuf::<8>::new();
        assert!(write_json_escaped(&mut buf, "12345\"789").is_err());
        assert!(buf.is_overflowed());
    }
}
