//! Statements that are not UTF-8. mysqldump (without --hex-blob) and old
//! clients write binary values as they are between quotes: `_binary '...'`.
//! Such a literal becomes X'...', so no byte is lost. (They were read with
//! U+FFFD in place of what was not UTF-8, and stored so.)

use std::borrow::Cow;

/// The statement as text; Err: something that is not a value is not UTF-8.
pub fn text(b: &[u8]) -> Result<Cow<'_, str>, String> {
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(Cow::Borrowed(s));
    }
    let mut out = Vec::with_capacity(b.len() + b.len() / 2);
    let mut i = 0;
    // The end of a comment that starts at `i`, if one does.
    let comment = |i: usize| -> Option<usize> {
        let rest = &b[i..];
        let find = |p: &[u8]| rest.windows(p.len()).position(|w| w == p).map_or(b.len(), |n| i + n + p.len());
        match rest {
            [b'#', ..] => Some(find(b"\n")),
            [b'-', b'-', c, ..] if c.is_ascii_whitespace() => Some(find(b"\n")),
            // (An executable one holds statement text.)
            [b'/', b'*', ..] if nadb_sql::lexer::executable(rest).is_none() => Some(nadb_sql::lexer::skipped(rest).map_or(b.len(), |n| i + n)),
            _ => None,
        }
    };
    while i < b.len() {
        if let Some(end) = comment(i) {
            out.extend_from_slice(String::from_utf8_lossy(&b[i..end]).as_bytes());
            i = end;
            continue;
        }
        let q = b[i];
        if !matches!(q, b'\'' | b'"' | b'`') {
            out.push(q);
            i += 1;
            continue;
        }
        let from = i;
        let mut bytes = Vec::new();
        i += 1;
        loop {
            match (b.get(i), b.get(i + 1)) {
                (None, _) => return Err("a quoted text has no end".into()),
                (Some(&c), Some(&d)) if c == q && d == q => {
                    bytes.push(q);
                    i += 2;
                }
                (Some(&c), _) if c == q => break,
                (Some(b'\\'), Some(&e)) if q != b'`' => {
                    match e {
                        b'n' => bytes.push(b'\n'),
                        b't' => bytes.push(b'\t'),
                        b'r' => bytes.push(b'\r'),
                        b'0' => bytes.push(0),
                        b'b' => bytes.push(8),
                        b'Z' => bytes.push(26),
                        b'%' | b'_' => bytes.extend_from_slice(&[b'\\', e]),
                        e => bytes.push(e),
                    }
                    i += 2;
                }
                (Some(&c), _) => {
                    bytes.push(c);
                    i += 1;
                }
            }
        }
        i += 1;
        if q == b'`' || std::str::from_utf8(&b[from..i]).is_ok() {
            out.extend_from_slice(&b[from..i]);
            continue;
        }
        let word = out.trim_ascii_end().len();
        if word >= 7 && out[word - 7..word].eq_ignore_ascii_case(b"_binary") {
            out.truncate(word - 7);
        } else if out.last().is_some_and(|c| c.is_ascii_alphanumeric()) {
            out.push(b' '); // (_latin1'...', as mysqldump writes it)
        }
        out.extend_from_slice(b"X'");
        for x in bytes {
            out.extend([x >> 4, x & 15].map(|n| b"0123456789abcdef"[n as usize]));
        }
        out.push(b'\'');
    }
    String::from_utf8(out).map(Cow::Owned).map_err(|_| "Invalid utf8mb4 character string: the statement is not UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::text;

    #[test]
    fn binary_values_keep_their_bytes() {
        assert_eq!(text(b"INSERT INTO t VALUES (1,_binary '\xff\\0\\'\\\\a''\\n',\"\xfe\",'\xc3\xa9')").unwrap(), "INSERT INTO t VALUES (1,X'ff00275c61270a',X'fe','\u{e9}')");
        assert!(matches!(text(b"SELECT _binary 'a\\0'"), Ok(std::borrow::Cow::Borrowed(_))));
        assert_eq!(text(b"SELECT _latin1'\xe9'").unwrap(), "SELECT _latin1 X'e9'");
        // A quote in a comment starts nothing.
        assert_eq!(text(b"SELECT /*!90705 /* */ ' */ '\xff'").unwrap(), "SELECT /*!90705 /* */ ' */ X'ff'");
        assert_eq!(text(b"-- it's \xff\nSELECT '\xff' /* ' */ # '\n, '\xfe'").unwrap(), "-- it's \u{fffd}\nSELECT X'ff' /* ' */ # '\n, X'fe'");
        assert!(text(b"SELECT `\xff`").is_err());
        assert!(text(b"SELECT '\xff").is_err());
    }
}
