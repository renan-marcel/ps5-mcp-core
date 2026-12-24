//! Zero-allocation `#![no_std]` JSON field lookup and array iterator.

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn scan_string(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'"' {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                if i > bytes.len() {
                    return None;
                }
            }
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn scan_value(bytes: &[u8], start: usize) -> Option<usize> {
    let i = skip_ws(bytes, start);
    if i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'"' => scan_string(bytes, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            while j < bytes.len() {
                match bytes[j] {
                    b'"' => j = scan_string(bytes, j)?,
                    b'{' | b'[' => {
                        depth += 1;
                        j += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        j += 1;
                        if depth == 0 {
                            return Some(j);
                        }
                    }
                    _ => j += 1,
                }
            }
            None
        }
        _ => {
            let mut j = i;
            while j < bytes.len()
                && !matches!(bytes[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                j += 1;
            }
            if j > i {
                Some(j)
            } else {
                None
            }
        }
    }
}

/// Look up a top-level key in a JSON object string and return the raw value slice.
pub fn json_get_raw<'a>(obj: &'a str, target_key: &str) -> Option<&'a str> {
    let bytes = obj.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    i += 1;

    loop {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] == b'}' {
            return None;
        }
        let key_end = scan_string(bytes, i)?;
        let key = &obj[i + 1..key_end - 1];
        i = skip_ws(bytes, key_end);
        if i >= bytes.len() || bytes[i] != b':' {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        let val_start = i;
        let val_end = scan_value(bytes, val_start)?;
        if key == target_key {
            return Some(obj[val_start..val_end].trim());
        }
        i = skip_ws(bytes, val_end);
        if i >= bytes.len() {
            return None;
        }
        match bytes[i] {
            b',' => i += 1,
            b'}' => return None,
            _ => return None,
        }
    }
}

pub fn json_unquote(raw: &str) -> Option<&str> {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        Some(&t[1..t.len() - 1])
    } else {
        None
    }
}

pub fn json_get_str<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    json_get_raw(obj, key).and_then(json_unquote)
}

pub fn json_get_bool(obj: &str, key: &str) -> Option<bool> {
    match json_get_raw(obj, key)? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub fn json_get_i64(obj: &str, key: &str) -> Option<i64> {
    let raw = json_get_raw(obj, key)?;
    if let Ok(v) = raw.parse::<i64>() {
        return Some(v);
    }
    let f = parse_f32(raw)?;
    Some(f as i64)
}

pub fn json_get_u64(obj: &str, key: &str) -> Option<u64> {
    let v = json_get_i64(obj, key)?;
    if v >= 0 {
        Some(v as u64)
    } else {
        None
    }
}

pub fn json_get_f32(obj: &str, key: &str) -> Option<f32> {
    json_get_raw(obj, key).and_then(parse_f32)
}

pub fn parse_f32(raw: &str) -> Option<f32> {
    let v: f32 = raw.trim().parse().ok()?;
    if v.is_finite() {
        Some(v)
    } else {
        None
    }
}

/// Unescape a JSON string slice (without surrounding quotes) into `out`.
pub fn unescape_json_str<'a>(escaped: &str, out: &'a mut [u8]) -> &'a str {
    let bytes = escaped.as_bytes();
    let mut i = 0usize;
    let mut len = 0usize;
    while i < bytes.len() && len < out.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let mapped = match bytes[i + 1] {
                b'"' => b'"',
                b'\\' => b'\\',
                b'/' => b'/',
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                other => other,
            };
            out[len] = mapped;
            len += 1;
            i += 2;
        } else {
            out[len] = bytes[i];
            len += 1;
            i += 1;
        }
    }
    core::str::from_utf8(&out[..len]).unwrap_or("")
}

pub struct JsonArrayIter<'a> {
    src: &'a str,
    pos: usize,
    done: bool,
}

impl<'a> JsonArrayIter<'a> {
    pub fn new(arr: &'a str) -> Option<Self> {
        let bytes = arr.as_bytes();
        let i = skip_ws(bytes, 0);
        if i >= bytes.len() || bytes[i] != b'[' {
            return None;
        }
        Some(Self {
            src: arr,
            pos: i + 1,
            done: false,
        })
    }
}

impl<'a> Iterator for JsonArrayIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let bytes = self.src.as_bytes();
        let start = skip_ws(bytes, self.pos);
        if start >= bytes.len() || bytes[start] == b']' {
            self.done = true;
            return None;
        }
        let end = scan_value(bytes, start)?;
        let elem = self.src[start..end].trim();
        let after = skip_ws(bytes, end);
        if after < bytes.len() && bytes[after] == b',' {
            self.pos = after + 1;
        } else {
            self.done = true;
        }
        Some(elem)
    }
}

pub fn parse_f32_array<const N: usize>(raw: &str) -> Option<[f32; N]> {
    let mut out = [0.0f32; N];
    let mut iter = JsonArrayIter::new(raw)?;
    for slot in out.iter_mut() {
        *slot = parse_f32(iter.next()?)?;
    }
    if iter.next().is_some() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_nested_fields_and_arrays() {
        let doc = r#"{"a":42,"b":true,"c":"hello \"ps5\"","arr":[1.5,-2.0,3.25]}"#;
        assert_eq!(json_get_i64(doc, "a"), Some(42));
        assert_eq!(json_get_bool(doc, "b"), Some(true));
        let mut buf = [0u8; 32];
        assert_eq!(
            unescape_json_str(json_get_str(doc, "c").unwrap(), &mut buf),
            "hello \"ps5\""
        );
        assert_eq!(
            parse_f32_array::<3>(json_get_raw(doc, "arr").unwrap()),
            Some([1.5, -2.0, 3.25])
        );
    }
}
