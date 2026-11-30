use std::{collections::HashMap, sync::OnceLock};

use harfrust::{Buffer, Direction, Feature, Font, Language, ShapeOptions, ShaperFont};
use resvg::usvg::fontdb::{Database, Family, Query, Style, Weight};
use unicode_bidi::{BidiInfo, Level};
use unicode_linebreak::{break_property, linebreaks, BreakClass};
use unicode_script::{Script, UnicodeScript};

use super::{glyph_advance, wstr, WordThemeFonts, Xml};

const MAX_FONT_BYTES: usize = 32 * 1024 * 1024;
const MAX_FONTS: usize = 64;
pub(super) const MAX_SHAPED_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Default)]
pub(super) struct FontNames<'a> {
    names: [Option<FontName<'a>>; 4],
    east_asia: bool,
}

#[derive(Clone, Copy)]
enum FontName<'a> {
    Named(&'a str),
    Theme { major: bool, slot: &'a str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Ascii,
    HighAnsi,
    EastAsia,
    Complex,
}

impl Slot {
    fn language_index(self) -> usize {
        match self {
            Self::Ascii | Self::HighAnsi => 0,
            Self::EastAsia => 1,
            Self::Complex => 2,
        }
    }
}

pub(super) fn languages(node: Xml<'_>) -> [Option<&str>; 3] {
    ["val", "eastAsia", "bidi"].map(|attribute| {
        wstr(node, attribute).filter(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    })
}

pub(super) fn language_for(languages: [Option<&str>; 3], slot: Slot) -> Option<&str> {
    languages[slot.language_index()]
}

fn theme_script(language: &str) -> Option<&'static str> {
    let mut parts = language.split('-');
    let primary = parts.next()?;
    let has = |part: &str| parts.clone().any(|value| value.eq_ignore_ascii_case(part));
    Some(match primary.to_ascii_lowercase().as_str() {
        "ja" => "Jpan",
        "ko" => "Hang",
        "zh" if ["TW", "HK", "MO", "Hant"].iter().any(|part| has(part)) => "Hant",
        "zh" => "Hans",
        "he" | "yi" => "Hebr",
        "ar" | "fa" | "ps" | "ug" | "ur" => "Arab",
        "hy" => "Armn",
        "bn" => "Beng",
        "am" | "ti" => "Ethi",
        "ka" => "Geor",
        "el" => "Grek",
        "gu" => "Gujr",
        "hi" | "mr" | "ne" => "Deva",
        "km" => "Khmr",
        "kn" => "Knda",
        "lo" => "Laoo",
        "ml" => "Mlym",
        "mn" if has("Mong") => "Mong",
        "my" => "Mymr",
        "or" => "Orya",
        "pa" if has("Arab") => "Arab",
        "pa" => "Guru",
        "si" => "Sinh",
        "syr" => "Syrc",
        "ta" => "Taml",
        "te" => "Telu",
        "th" => "Thai",
        "bo" => "Tibt",
        "ru" | "uk" | "bg" | "mk" | "be" | "kk" | "ky" | "mn" => "Cyrl",
        _ if has("Cyrl") => "Cyrl",
        _ if has("Arab") => "Arab",
        _ => return None,
    })
}

impl<'a> FontNames<'a> {
    pub(super) fn merge(&mut self, fonts: Xml<'a>) {
        let attr = |name| wstr(fonts, name);
        if let Some(hint) = attr("hint") {
            self.east_asia = hint == "eastAsia";
        }
        for (index, (family, theme)) in [
            ("ascii", "asciiTheme"),
            ("hAnsi", "hAnsiTheme"),
            ("eastAsia", "eastAsiaTheme"),
            ("cs", "cstheme"),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(theme) = attr(theme) {
                self.names[index] = theme
                    .strip_prefix("major")
                    .map(|slot| FontName::Theme { major: true, slot })
                    .or_else(|| {
                        theme
                            .strip_prefix("minor")
                            .map(|slot| FontName::Theme { major: false, slot })
                    });
            } else if let Some(name) = attr(family).filter(|name| {
                !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
            }) {
                self.names[index] = Some(FontName::Named(name));
            }
        }
    }

    pub(super) fn get(
        self,
        segment: &Segment,
        theme: Option<&'a WordThemeFonts>,
        settings: &[Option<String>; 3],
        run_languages: [Option<&str>; 3],
    ) -> Option<&'a str> {
        let resolve = |name| match name {
            FontName::Named(name) => Some(name),
            FontName::Theme { major, slot } => {
                let index = match slot {
                    "Ascii" | "HAnsi" => 0,
                    "EastAsia" => 1,
                    "Bidi" => 2,
                    _ => return None,
                };
                let language = settings[index].as_deref().and_then(theme_script);
                let theme = theme?;
                theme.get(major, slot, language.unwrap_or("")).or_else(|| {
                    let script = match segment.script {
                        Script::Han | Script::Common if index == 1 => run_languages[index]
                            .and_then(theme_script)
                            .unwrap_or("Jpan"),
                        Script::Hiragana | Script::Katakana => "Jpan",
                        script => script.short_name(),
                    };
                    theme.get(major, slot, script)
                })
            }
        };
        let font = |slot: Slot| self.names[slot as usize].and_then(resolve);
        let ascii = font(Slot::Ascii);
        let ansi = font(Slot::HighAnsi);
        let selected = font(segment.slot);
        if segment.slot == Slot::EastAsia && selected == Some("Times New Roman") && ascii == ansi {
            return ascii.or(selected);
        }
        selected.or(ascii).or(ansi)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Properties {
    script: Script,
    slot: Slot,
    rtl: bool,
}

pub(super) struct Segment {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) slot: Slot,
    script: Script,
    rtl: bool,
}

fn script_slot(ch: char, hint: bool, chinese: bool) -> Slot {
    match ch {
        '\0'..='\x7f'
        | '\u{0590}'..='\u{07bf}'
        | '\u{fb1d}'..='\u{fdff}'
        | '\u{fe70}'..='\u{feff}' => Slot::Ascii,
        '\u{1100}'..='\u{11ff}'
        | '\u{2f00}'..='\u{a4cf}'
        | '\u{ac00}'..='\u{d7ff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{fe30}'..='\u{fe6f}'
        | '\u{ff00}'..='\u{ffef}'
        | '\u{20000}'..='\u{3ffff}' => Slot::EastAsia,
        '\u{00a1}'
        | '\u{00a4}'
        | '\u{00a7}'..='\u{00a8}'
        | '\u{00aa}'
        | '\u{00ad}'
        | '\u{00af}'..='\u{00b4}'
        | '\u{00b6}'..='\u{00ba}'
        | '\u{00bc}'..='\u{00bf}'
        | '\u{00d7}'
        | '\u{00f7}'
        | '\u{02b0}'..='\u{052f}'
        | '\u{2000}'..='\u{27bf}'
        | '\u{2e80}'..='\u{2eff}'
        | '\u{e000}'..='\u{f8ff}'
        | '\u{fb00}'..='\u{fb1c}'
            if hint =>
        {
            Slot::EastAsia
        }
        '\u{00e0}'..='\u{00e1}'
        | '\u{00e8}'..='\u{00ea}'
        | '\u{00ec}'..='\u{00ed}'
        | '\u{00f2}'..='\u{00f3}'
        | '\u{00f9}'..='\u{00fa}'
        | '\u{00fc}'
        | '\u{0100}'..='\u{02af}'
        | '\u{1e00}'..='\u{1eff}'
            if hint && chinese =>
        {
            Slot::EastAsia
        }
        _ => Slot::HighAnsi,
    }
}

pub(super) fn segments<'a>(
    text: &'a str,
    fonts: FontNames<'_>,
    language: Option<&str>,
    rtl: bool,
    force_complex: bool,
) -> impl Iterator<Item = Segment> + 'a {
    let base = if rtl { Level::rtl() } else { Level::ltr() };
    let bidi = (rtl || !text.is_ascii()).then(|| BidiInfo::new(text, Some(base)));
    let chinese = language.is_some_and(|language| {
        language
            .split('-')
            .next()
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("zh"))
    });
    let east_asia = fonts.east_asia;
    let mut previous = None;
    let mut start = 0;
    let mut join = false;
    let mut characters = text.char_indices();
    std::iter::from_fn(move || loop {
        let Some((index, ch)) = characters.next() else {
            return previous.take().map(|last: Properties| Segment {
                start,
                end: text.len(),
                slot: last.slot,
                script: last.script,
                rtl: last.rtl,
            });
        };
        let extend = matches!(
            break_property(u32::from(ch)),
            BreakClass::CombiningMark | BreakClass::ZeroWidthJoiner | BreakClass::EmojiModifier
        );
        let mut script = ch.script();
        let inherited = matches!(script, Script::Inherited | Script::Common);
        if inherited {
            script = previous.map_or(Script::Common, |part: Properties| part.script);
        }
        let part = Properties {
            script,
            slot: if force_complex {
                Slot::Complex
            } else {
                script_slot(ch, east_asia, chinese)
            },
            rtl: bidi
                .as_ref()
                .map_or(base, |info| info.levels[index])
                .is_rtl(),
        };
        let part = if extend || join {
            previous.unwrap_or(part)
        } else {
            part
        };
        join = ch == '\u{200d}';
        if previous == Some(part) {
            continue;
        }
        let finished = previous.replace(part).map(|last| Segment {
            start,
            end: index,
            slot: last.slot,
            script: last.script,
            rtl: last.rtl,
        });
        start = index;
        if finished.is_some() {
            return finished;
        }
    })
}

pub(super) fn font_css(css: &mut String, family: &str) {
    use std::fmt::Write as _;
    css.push_str("font-family:'");
    for ch in family.chars() {
        if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_') {
            css.push(ch);
        } else {
            let _ = write!(css, "\\{:x} ", u32::from(ch));
        }
    }
    css.push_str("',serif;");
}

#[derive(Default)]
pub(super) struct FontCache<'a> {
    faces: HashMap<(&'a str, bool, bool), Option<Font>>,
    bytes: usize,
}

impl<'a> FontCache<'a> {
    pub(super) fn face(&mut self, name: &'a str, bold: bool, italic: bool) -> Option<&Font> {
        static SYSTEM_FONTS: OnceLock<Database> = OnceLock::new();
        let key = (name, bold, italic);
        if self.faces.len() < MAX_FONTS && !self.faces.contains_key(&key) {
            let db = SYSTEM_FONTS.get_or_init(|| {
                let mut db = Database::new();
                db.load_system_fonts();
                db
            });
            let face = db
                .query(&Query {
                    families: &[Family::Name(name)],
                    weight: if bold { Weight::BOLD } else { Weight::NORMAL },
                    style: if italic { Style::Italic } else { Style::Normal },
                    ..Query::default()
                })
                .and_then(|id| {
                    db.with_face_data(id, |bytes, index| {
                        if bytes.len() > MAX_FONT_BYTES.saturating_sub(self.bytes) {
                            return None;
                        }
                        let font = Font::new(bytes.to_vec(), index)?;
                        self.bytes += bytes.len();
                        Some(font)
                    })
                    .flatten()
                });
            self.faces.insert(key, face);
        }
        self.faces.get(&key).and_then(Option::as_ref)
    }
}

pub(super) struct Cluster {
    pub(super) offset: u32,
    pub(super) width: u32,
    pub(super) size: u32,
}

#[derive(Clone, Copy)]
pub(super) struct ShapeStyle<'a> {
    pub(super) size: u32,
    pub(super) kerning: bool,
    pub(super) spacing: i32,
    pub(super) language: Option<&'a str>,
}

pub(super) struct MeasuredText<'a> {
    pub(super) text: &'a str,
    pub(super) clusters: Vec<Cluster>,
    pub(super) breaks: Vec<usize>,
}

impl<'a> MeasuredText<'a> {
    pub(super) fn new(text: &'a str, size: u32, font: Option<&Font>) -> Self {
        let mut clusters = Vec::new();
        append_clusters(
            text,
            0,
            font,
            None,
            ShapeStyle {
                size,
                kerning: true,
                spacing: 0,
                language: None,
            },
            &mut clusters,
        );
        Self::from_clusters(text, clusters)
    }

    pub(super) fn from_clusters(text: &'a str, clusters: Vec<Cluster>) -> Self {
        let mut breaks = vec![0];
        let mut index = 0;
        for (offset, _) in linebreaks(text) {
            while index < clusters.len() && (clusters[index].offset as usize) < offset {
                index += 1;
            }
            if clusters
                .get(index)
                .is_some_and(|cluster| cluster.offset as usize == offset)
                && breaks.last() != Some(&index)
            {
                breaks.push(index);
            }
        }
        if breaks.last() != Some(&clusters.len()) {
            breaks.push(clusters.len());
        }
        Self {
            text,
            clusters,
            breaks,
        }
    }

    pub(super) fn offset(&self, index: usize) -> usize {
        self.clusters
            .get(index)
            .map_or(self.text.len(), |cluster| cluster.offset as usize)
    }

    pub(super) fn cluster(&self, index: usize) -> &str {
        &self.text[self.offset(index)..self.offset(index + 1)]
    }

    pub(super) fn word_width(&self, start: usize, end: usize) -> u32 {
        let end = (start..end)
            .rev()
            .find(|&index| !matches!(self.cluster(index), " " | "\t" | "\n"))
            .map_or(start, |index| index + 1);
        self.clusters[start..end]
            .iter()
            .fold(0u32, |width, cluster| width.saturating_add(cluster.width))
    }
}

pub(super) fn append_clusters(
    text: &str,
    start: usize,
    font: Option<&Font>,
    segment: Option<&Segment>,
    style: ShapeStyle<'_>,
    out: &mut Vec<Cluster>,
) {
    let mut offset = start;
    for part in text.split_inclusive(['\n', '\t']) {
        let printable = part.trim_end_matches(['\n', '\t']);
        let mark = out.len();
        if !font.is_some_and(|face| shape(printable, style, face, segment, offset, out)) {
            estimate(printable, style.size, offset, out);
        }
        if style.spacing != 0 {
            for cluster in &mut out[mark..] {
                let index = cluster.offset as usize - offset;
                let ch = printable[index..].chars().next().unwrap();
                if ch != '\u{00ad}' && !ch.is_control() && cluster.width > 0 {
                    cluster.width = cluster.width.saturating_add_signed(style.spacing);
                }
            }
        }
        if printable.len() < part.len() {
            out.push(Cluster {
                offset: (offset + printable.len()) as u32,
                width: 0,
                size: style.size,
            });
        }
        offset += part.len();
    }
}

fn estimate(text: &str, size: u32, offset: usize, out: &mut Vec<Cluster>) {
    let mut join = false;
    for (index, ch) in text.char_indices() {
        let class = break_property(u32::from(ch));
        let width = match class {
            BreakClass::CombiningMark | BreakClass::ZeroWidthJoiner | BreakClass::WordJoiner => 0,
            _ if matches!(ch, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {
                0
            }
            _ => glyph_advance(ch, size),
        };
        if index != 0
            && (join
                || matches!(
                    class,
                    BreakClass::CombiningMark
                        | BreakClass::ZeroWidthJoiner
                        | BreakClass::EmojiModifier
                ))
        {
            let last = out.last_mut().unwrap();
            last.width = last.width.saturating_add(width);
        } else {
            out.push(Cluster {
                offset: (offset + index) as u32,
                width,
                size,
            });
        }
        join = class == BreakClass::ZeroWidthJoiner;
    }
}

fn shape(
    text: &str,
    style: ShapeStyle<'_>,
    font: &Font,
    segment: Option<&Segment>,
    offset: usize,
    out: &mut Vec<Cluster>,
) -> bool {
    if text.is_empty() || text.len() > MAX_SHAPED_BYTES {
        return false;
    }
    let mut buffer = Buffer::new();
    buffer.push_str(text);
    if let Some(segment) = segment {
        buffer.set_direction(if segment.rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        });
        buffer.set_script(segment.script.short_name().parse().ok());
        buffer.set_language(style.language.and_then(Language::new));
    }
    buffer.guess_segment_properties();
    let feat = [
        Feature::new(harfrust::Tag::new(b"kern"), u32::from(style.kerning), ..),
        Feature::new(harfrust::Tag::new(b"liga"), 0, ..),
    ];
    let features = &feat[..if style.spacing == 0 { 1 } else { 2 }];
    if harfrust::shape(
        &ShaperFont::new(font).with_scale(style.size as i32),
        &mut buffer,
        ShapeOptions::new().features(features),
    )
    .is_err()
    {
        return false;
    }
    let infos = buffer.glyph_infos();
    if infos.iter().any(|info| {
        info.glyph_id == 0
            || info.cluster as usize >= text.len()
            || !text.is_char_boundary(info.cluster as usize)
    }) || infos.iter().all(|info| info.cluster != 0)
    {
        return false;
    }
    let mark = out.len();
    out.extend(
        infos
            .iter()
            .zip(buffer.glyph_positions())
            .map(|(info, pos)| Cluster {
                offset: offset as u32 + info.cluster,
                width: pos.x_advance.unsigned_abs(),
                size: style.size,
            }),
    );
    out[mark..].sort_unstable_by_key(|cluster| cluster.offset);
    let mut target = mark;
    for next in mark + 1..out.len() {
        if out[next].offset == out[target].offset {
            out[target].width = out[target].width.saturating_add(out[next].width);
        } else {
            target += 1;
            out.swap(target, next);
        }
    }
    out.truncate(target + 1);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_a_named_system_face_with_kerning_when_available() {
        let mut cache = FontCache::default();
        for family in ["Arial", "Liberation Sans", "DejaVu Serif"] {
            if let Some(face) = cache.face(family, false, false) {
                let mut glyphs = Vec::new();
                assert!(shape(
                    "AV",
                    ShapeStyle {
                        size: 960,
                        kerning: true,
                        spacing: 0,
                        language: None
                    },
                    face,
                    None,
                    0,
                    &mut glyphs
                ));
                assert_eq!(glyphs.len(), 2);
                let width = |text| {
                    let measured = MeasuredText::new(text, 960, Some(face));
                    measured.word_width(0, measured.clusters.len())
                };
                assert!(width("AV") < width("A") + width("V"), "{family}");
                return;
            }
        }
        assert!(cache
            .face("absent-docredock-fixture-face", false, false)
            .is_none());
    }
}
