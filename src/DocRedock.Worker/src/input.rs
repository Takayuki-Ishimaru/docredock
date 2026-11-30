use std::io::{self, BufRead};

#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    End,
    Data,
    Blank,
    TooLarge,
}

// A UTF-16 code unit requires at most three UTF-8 bytes. Keep enough bytes to
// accept every request within the old character limit, and drain longer lines
// before returning an error so one request cannot desynchronize the stream.
pub fn read_line(
    input: &mut impl BufRead,
    line: &mut Vec<u8>,
    skip_lf: &mut bool,
    max_bytes: usize,
) -> io::Result<Line> {
    line.clear();
    if std::mem::take(skip_lf) && input.fill_buf()?.first() == Some(&b'\n') {
        input.consume(1);
    }

    let mut oversized = None;
    loop {
        let chunk = input.fill_buf()?;
        let delimiter = chunk.iter().position(|&byte| matches!(byte, b'\r' | b'\n'));
        let content = &chunk[..delimiter.unwrap_or(chunk.len())];
        if let Some(blank) = &mut oversized {
            Blank::push(blank, content);
        } else if content.len() > max_bytes - line.len() {
            let mut blank = Blank::new();
            blank.push(line);
            blank.push(content);
            oversized = Some(blank);
        } else {
            line.extend_from_slice(content);
        }

        if let Some(index) = delimiter {
            *skip_lf = chunk[index] == b'\r';
            input.consume(index + 1);
            break;
        }
        if content.is_empty() {
            if line.is_empty() && oversized.is_none() {
                return Ok(Line::End);
            }
            break;
        }
        let count = content.len();
        input.consume(count);
    }

    Ok(match oversized {
        Some(blank) if blank.valid && blank.len == 0 => Line::Blank,
        Some(_) => Line::TooLarge,
        None => Line::Data,
    })
}

// The protocol ignores blank lines even when they are longer than the limit.
// This keeps at most the incomplete UTF-8 scalar from the preceding chunk.
struct Blank {
    valid: bool,
    pending: [u8; 4],
    len: usize,
}

impl Blank {
    fn new() -> Self {
        Self {
            valid: true,
            pending: [0; 4],
            len: 0,
        }
    }

    fn push(&mut self, mut content: &[u8]) {
        if !self.valid {
            return;
        }
        while self.len != 0 && !content.is_empty() {
            self.pending[self.len] = content[0];
            self.len += 1;
            content = &content[1..];
            match std::str::from_utf8(&self.pending[..self.len]) {
                Ok(text) => {
                    self.valid = text.chars().all(char::is_whitespace);
                    self.len = 0;
                }
                Err(error) if error.error_len().is_none() => continue,
                Err(_) => self.valid = false,
            }
            if !self.valid {
                return;
            }
        }

        match std::str::from_utf8(content) {
            Ok(text) => self.valid = text.chars().all(char::is_whitespace),
            Err(error) if error.error_len().is_none() => {
                let (prefix, tail) = content.split_at(error.valid_up_to());
                self.valid = std::str::from_utf8(prefix)
                    .is_ok_and(|text| text.chars().all(char::is_whitespace));
                self.len = tail.len();
                self.pending[..self.len].copy_from_slice(tail);
            }
            Err(_) => self.valid = false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn recognizes_all_line_endings_and_an_unterminated_final_line() {
        let mut reader = BufReader::with_capacity(2, b"a\rb\r\n\nc\nd".as_slice());
        let mut line = Vec::new();
        let mut skip = false;
        for expected in ["a", "b", "", "c", "d"] {
            assert_eq!(
                read_line(&mut reader, &mut line, &mut skip, 3).unwrap(),
                Line::Data
            );
            assert_eq!(line, expected.as_bytes());
        }
        assert_eq!(
            read_line(&mut reader, &mut line, &mut skip, 3).unwrap(),
            Line::End
        );
    }

    #[test]
    fn drains_large_requests_and_preserves_oversized_unicode_blanks() {
        let data = "   \u{3000}\u{a0}\nabcdef\r\nok\n";
        let mut reader = BufReader::with_capacity(2, data.as_bytes());
        let mut line = Vec::new();
        let mut skip = false;
        assert_eq!(
            read_line(&mut reader, &mut line, &mut skip, 5).unwrap(),
            Line::Blank
        );
        assert_eq!(
            read_line(&mut reader, &mut line, &mut skip, 5).unwrap(),
            Line::TooLarge
        );
        assert_eq!(
            read_line(&mut reader, &mut line, &mut skip, 5).unwrap(),
            Line::Data
        );
        assert_eq!(line, b"ok");
    }

    #[test]
    fn accepts_recoverable_malformed_utf8_within_the_size_limit() {
        let mut reader = b"a\xffb\nnext\n".as_slice();
        let mut line = Vec::new();
        let mut skip = false;
        assert_eq!(
            read_line(&mut reader, &mut line, &mut skip, 12).unwrap(),
            Line::Data
        );
        assert_eq!(String::from_utf8_lossy(&line), "a\u{fffd}b");
        assert_eq!(
            read_line(&mut reader, &mut line, &mut skip, 12).unwrap(),
            Line::Data
        );
        assert_eq!(line, b"next");
    }
}
