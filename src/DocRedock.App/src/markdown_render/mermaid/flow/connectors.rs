use super::{extended, strip_quotes, xml_text_ok, Connector, Head, Link, Mode};

fn mark(byte: Option<u8>, arrow: u8) -> Head {
    match byte {
        Some(b'o') => Head::Circle,
        Some(b'x') => Head::Cross,
        Some(value) if value == arrow => Head::Arrow,
        _ => Head::None,
    }
}

fn token(input: &str, can_start_with_letter: bool, mode: Mode) -> Option<(usize, Connector)> {
    let bytes = input.as_bytes();
    let mut start = mark(bytes.first().copied(), b'<');
    if matches!(start, Head::Cross | Head::Circle) && !can_start_with_letter {
        start = Head::None;
    }
    let head_width = usize::from(start != Head::None);
    let remaining = &bytes[head_width..];
    let first = *remaining.first()?;
    let (mut len, link, mut length, min_open) = match first {
        b'-' | b'=' | b'~' if remaining.get(1) == Some(&first) => {
            let count = remaining.iter().take_while(|&&byte| byte == first).count();
            let link = match first {
                b'=' => Link::Heavy,
                b'~' => Link::Invisible,
                _ => Link::Solid,
            };
            (count, link, count - 1, 3)
        }
        b'-' | b'.' => {
            let offset = usize::from(first == b'-');
            let dots = remaining[offset..]
                .iter()
                .take_while(|&&byte| byte == b'.')
                .count();
            if dots == 0 || remaining.get(offset + dots) != Some(&b'-') {
                return None;
            }
            (offset + dots + 1, Link::Dashed, dots, 0)
        }
        _ => return None,
    };
    let end = if remaining[len..].starts_with(b"|>") && link == Link::Solid {
        len += 2;
        Head::Triangle
    } else if link == Link::Invisible {
        if start != Head::None || len < 3 {
            return None;
        }
        Head::None
    } else {
        let end = mark(remaining.get(len).copied(), b'>');
        len += usize::from(end != Head::None);
        end
    };
    if link != Link::Dashed && start == Head::None && end == Head::None {
        if len < min_open
            && !(mode == Mode::UseCase
                && link == Link::Solid
                && remaining.get(len).is_none_or(u8::is_ascii_whitespace))
        {
            return None;
        }
        length = length.saturating_sub(1).max(1);
    }
    let kind = match (mode, link, start, end) {
        (_, Link::Invisible, _, _) => "invisible",
        (_, _, _, Head::Triangle) => "generalization",
        (Mode::Agent, Link::Solid, _, Head::Cross) => "failure",
        (Mode::Agent, Link::Dashed, Head::None, Head::None) => "reference",
        (Mode::UseCase, _, _, _) => "association",
        (_, _, Head::None, Head::Arrow) => "sequence",
        _ => "association",
    };
    Some((
        head_width + len,
        Connector {
            link,
            start,
            end,
            kind,
            length,
        },
    ))
}

pub(super) fn read(
    source: &str,
    at: usize,
    mode: Mode,
) -> Option<(usize, Connector, Option<String>)> {
    let input = &source[at..];
    if mode == Mode::UseCase && input.starts_with("..>") {
        let tail = input[3..].trim_start().strip_prefix(':')?.trim_start();
        let (word, label) = [("include", "«include»"), ("extend", "«extend»")]
            .into_iter()
            .find(|(word, _)| {
                tail.strip_prefix(word)
                    .is_some_and(|after| after.starts_with(char::is_whitespace))
            })?;
        return Some((
            source.len() - tail.len() + word.len(),
            Connector::new(Link::Dashed, Head::Arrow, word),
            Some(label.to_owned()),
        ));
    }
    let letter_start =
        source[..at].ends_with(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '}' | '@'));
    let direct = token(input, letter_start, mode);
    if let Some((len, connector)) = direct.filter(|(len, _)| *len != 2 || !input.starts_with("-- "))
    {
        let end = at + len;
        if let Some(body) = source[end..].trim_start().strip_prefix('|') {
            let close = extended::pipe_close(body)?;
            let label = strip_quotes(&body[..close]);
            return xml_text_ok(&label).then_some((
                source.len() - body.len() + close + 1,
                connector,
                Some(label),
            ));
        }
        return Some((end, connector, None));
    }
    let Some((open, stroke)) = [
        ("--", Link::Solid),
        ("-.", Link::Dashed),
        ("==", Link::Heavy),
    ]
    .into_iter()
    .find(|(prefix, _)| {
        input
            .strip_prefix(prefix)
            .is_some_and(|after| after.starts_with(char::is_whitespace))
    }) else {
        return direct.map(|(len, connector)| (at + len, connector, None));
    };
    let body = &input[open.len()..];
    for (index, c) in extended::top_level(body) {
        if !matches!(c, '-' | '.' | '=') || !body[..index].ends_with(char::is_whitespace) {
            continue;
        }
        if let Some((len, connector)) = token(&body[index..], false, mode) {
            let label = strip_quotes(&body[..index]);
            if connector.link == stroke && !label.is_empty() && xml_text_ok(&label) {
                return Some((at + open.len() + index + len, connector, Some(label)));
            }
        }
    }
    direct.map(|(len, connector)| (at + len, connector, None))
}
