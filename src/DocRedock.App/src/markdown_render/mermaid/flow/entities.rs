use pulldown_cmark::{Event, Parser};
use std::borrow::Cow;

use super::xml_text_ok;

fn decode(code: &str) -> Option<String> {
    if code.bytes().all(|byte| byte.is_ascii_digit()) {
        let character = char::from_u32(code.parse().ok()?)?;
        let mut utf8 = [0; 4];
        let text = character.encode_utf8(&mut utf8);
        return xml_text_ok(text).then(|| text.to_owned());
    }
    // Ask the Markdown parser to resolve a single named HTML character reference.
    let entity = format!("&{code};");
    let mut value = String::new();
    for event in Parser::new(&entity) {
        if let Event::Text(text) = event {
            value.push_str(&text);
        }
    }
    (value != entity && !value.is_empty() && xml_text_ok(&value)).then_some(value)
}

pub(super) fn decode_label(label: &str) -> Cow<'_, str> {
    let mut replacement = None::<String>;
    let mut cursor = 0;
    let mut consumed = 0;
    while let Some(relative) = label[cursor..].find('#') {
        let from = cursor + relative;
        let rest = &label[from + 1..];
        let width = rest
            .bytes()
            .take(33)
            .take_while(u8::is_ascii_alphanumeric)
            .count();
        if (1..=32).contains(&width) && rest.as_bytes().get(width) == Some(&b';') {
            if let Some(text) = decode(&rest[..width]) {
                let output = replacement.get_or_insert_with(|| String::with_capacity(label.len()));
                output.push_str(&label[consumed..from]);
                output.push_str(&text);
                consumed = from + width + 2;
            }
            cursor = from + width + 2;
        } else {
            cursor = from + 1;
        }
    }
    if let Some(mut output) = replacement {
        output.push_str(&label[consumed..]);
        Cow::Owned(output)
    } else {
        Cow::Borrowed(label)
    }
}
