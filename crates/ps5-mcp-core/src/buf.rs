//! Fixed-capacity `#![no_std]` string buffer and JSON string escaper.

use core::fmt::{self, Write};

pub struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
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
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        let to_copy = bytes.len().min(avail);
        self.buf[self.len..self.len + to_copy].copy_from_slice(&bytes[..to_copy]);
        self.len += to_copy;
        Ok(())
    }
}

/// Write `raw` into `out` escaped for inclusion inside a JSON string literal.
pub fn write_json_escaped<W: Write>(out: &mut W, raw: &str) {
    for b in raw.bytes() {
        match b {
            b'"' => {
                let _ = out.write_str("\\\"");
            }
            b'\\' => {
                let _ = out.write_str("\\\\");
            }
            b'\n' => {
                let _ = out.write_str("\\n");
            }
            b'\r' => {
                let _ = out.write_str("\\r");
            }
            b'\t' => {
                let _ = out.write_str("\\t");
            }
            0x00..=0x1F => {
                let _ = write!(out, "\\u{:04x}", b);
            }
            _ => {
                let arr = [b];
                if let Ok(ch) = core::str::from_utf8(&arr) {
                    let _ = out.write_str(ch);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_json_control_chars_and_quotes() {
        let mut buf = StackBuf::<128>::new();
        write_json_escaped(&mut buf, "a\"b\\c\nd\te");
        assert_eq!(buf.as_str(), r#"a\"b\\c\nd\te"#);
    }
}
