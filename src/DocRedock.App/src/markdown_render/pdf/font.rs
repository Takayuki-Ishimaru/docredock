use super::{dictionary, invalid, Document, Object, ObjectId, Stream};
use crate::Error;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use ttf_parser::{Face, GlyphId, Permissions, Tag};

const FONT_LIMIT: u64 = 64 * 1024 * 1024;
const SYSTEM_SCAN_BYTES: u64 = 512 * 1024 * 1024;
const SYSTEM_FONT_LIMIT: usize = 2048;

#[derive(Clone, Copy)]
struct Glyph {
    cid: u16,
    glyph: GlyphId,
    width: u16,
}

pub(super) struct EmbeddedFont {
    program: Vec<u8>,
    glyphs: BTreeMap<char, Glyph>,
    name: String,
    units: u16,
    bounds: [i16; 4],
    ascender: i16,
    descender: i16,
    cap_height: i16,
}

impl EmbeddedFont {
    pub(super) fn resolve(
        characters: &BTreeSet<char>,
        explicit: Option<&Path>,
        face_index: Option<u32>,
    ) -> Result<Option<Self>, Error> {
        let environment_path = std::env::var_os("DOCREDOCK_PDF_FONT_PATH")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let path = explicit.or(environment_path.as_deref());
        if path.is_none() && characters.iter().all(char::is_ascii) && face_index.is_none() {
            return Ok(None);
        }
        let face_index = face_index.map(Ok).unwrap_or_else(|| {
            match std::env::var("DOCREDOCK_PDF_FONT_FACE_INDEX") {
                Ok(value) => value.parse::<u32>().map_err(|_| {
                    Error::InvalidInput(
                        "DOCREDOCK_PDF_FONT_FACE_INDEX must be a non-negative integer.",
                    )
                }),
                Err(std::env::VarError::NotPresent) => Ok(0),
                Err(std::env::VarError::NotUnicode(_)) => Err(Error::InvalidInput(
                    "DOCREDOCK_PDF_FONT_FACE_INDEX must be a non-negative integer.",
                )),
            }
        })?;
        if let Some(path) = path {
            let bytes = crate::read_input(path, FONT_LIMIT)?;
            return Self::from_bytes(bytes, face_index, characters).map(Some);
        }
        let mut remaining = SYSTEM_SCAN_BYTES;
        let mut candidates = system_fonts();
        candidates.sort_by_key(|path| {
            let preferred = path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy().to_ascii_lowercase();
                ["ipa", "msgoth", "meiryo", "yu", "noto", "dejavu"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            });
            (!preferred, path.clone())
        });
        for path in candidates {
            crate::cancellation::checkpoint()?;
            let Ok(metadata) = path.metadata() else {
                continue;
            };
            let len = metadata.len();
            if len > FONT_LIMIT || len > remaining {
                continue;
            }
            remaining -= len;
            if let Ok(bytes) = crate::read_input(&path, FONT_LIMIT) {
                let count = ttf_parser::fonts_in_collection(&bytes).unwrap_or(1).min(32);
                for index in face_index..count {
                    if Self::glyphs(&bytes, index, characters).is_ok() {
                        return Self::from_bytes(bytes, index, characters).map(Some);
                    }
                }
            }
        }
        Err(Error::Unsupported(
            "PDF text requires an embeddable TrueType font covering every character. Set --font-path or DOCREDOCK_PDF_FONT_PATH.",
        ))
    }

    fn glyphs<'a>(
        bytes: &'a [u8],
        index: u32,
        characters: &BTreeSet<char>,
    ) -> Result<(Face<'a>, BTreeMap<char, Glyph>), Error> {
        let face = Face::parse(bytes, index).map_err(invalid)?;
        if face.raw_face().table(Tag::from_bytes(b"glyf")).is_none()
            || face.raw_face().table(Tag::from_bytes(b"fvar")).is_some()
        {
            return Err(Error::Unsupported(
                "PDF requires a static TrueType outline font.",
            ));
        }
        // Older OS/2 versions can treat combined permission flags or the
        // later bitmap-only bit as permissive. Keep the original renderer's
        // conservative handling of the actual embedding flags.
        let fs_type = face
            .raw_face()
            .table(Tag::from_bytes(b"OS/2"))
            .and_then(|table| table.get(8..10))
            .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]));
        if !fs_type.is_some_and(|flags| flags & (0x0002 | 0x0200) == 0)
            || !matches!(
                face.permissions(),
                Some(
                    Permissions::Installable | Permissions::PreviewAndPrint | Permissions::Editable
                )
            )
            || !face.is_outline_embedding_allowed()
        {
            return Err(Error::Unsupported(
                "The selected PDF font does not permit outline embedding.",
            ));
        }
        let mut glyphs = BTreeMap::new();
        for (i, character) in characters.iter().copied().enumerate() {
            let cid = u16::try_from(i + 1)
                .map_err(|_| Error::Unsupported("PDF contains too many distinct characters."))?;
            let glyph = face
                .glyph_index(character)
                .filter(|glyph| glyph.0 != 0)
                .ok_or(Error::Unsupported(
                    "The selected PDF font does not contain all document characters.",
                ))?;
            let width = face.glyph_hor_advance(glyph).ok_or(Error::InvalidInput(
                "PDF font horizontal metrics are missing.",
            ))?;
            glyphs.insert(character, Glyph { cid, glyph, width });
        }
        Ok((face, glyphs))
    }

    fn from_bytes(bytes: Vec<u8>, index: u32, characters: &BTreeSet<char>) -> Result<Self, Error> {
        let (face, glyphs) = Self::glyphs(&bytes, index, characters)?;
        let name = face
            .names()
            .into_iter()
            .filter(|name| name.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
            .filter_map(|name| name.to_string())
            .find(|name| {
                name.len() <= 63
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
            .unwrap_or_else(|| "DocRedockTrueType".into());
        let bounds = face.global_bounding_box();
        let units = face.units_per_em();
        let ascender = face.ascender();
        let descender = face.descender();
        let cap_height = face.capital_height().unwrap_or(ascender);
        let program = if bytes.starts_with(b"ttcf") {
            extract_face(&bytes, index)?
        } else {
            bytes
        };
        Ok(Self {
            program,
            glyphs,
            name,
            units,
            bounds: [bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max],
            ascender,
            descender,
            cap_height,
        })
    }

    pub(super) fn advance(&self, character: char) -> f32 {
        self.glyphs
            .get(&character)
            .map_or(0.0, |glyph| f32::from(glyph.width) / f32::from(self.units))
    }

    pub(super) fn encode(&self, line: &str) -> Vec<u8> {
        line.chars()
            .flat_map(|character| self.glyphs[&character].cid.to_be_bytes())
            .collect()
    }

    pub(super) fn install(self, document: &mut Document) -> ObjectId {
        let scale = |value: i32| value * 1000 / i32::from(self.units);
        let descriptor = dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => Object::Name(self.name.as_bytes().to_vec()),
            "Flags" => 4,
            "FontBBox" => self.bounds.iter().map(|value| Object::from(scale(i32::from(*value)))).collect::<Vec<_>>(),
            "ItalicAngle" => 0,
            "Ascent" => scale(i32::from(self.ascender)),
            "Descent" => scale(i32::from(self.descender)),
            "CapHeight" => scale(i32::from(self.cap_height)),
            "StemV" => 80,
        };
        let length = self.program.len() as i64;
        let fontfile = document.add_object(Stream::new(
            dictionary! { "Length1" => length },
            self.program,
        ));
        let mut descriptor = descriptor;
        descriptor.set("FontFile2", fontfile);
        let descriptor = document.add_object(descriptor);
        let mut glyph_map = vec![0, 0];
        let widths = self
            .glyphs
            .values()
            .map(|glyph| {
                glyph_map.extend_from_slice(&glyph.glyph.0.to_be_bytes());
                Object::from(scale(i32::from(glyph.width)))
            })
            .collect::<Vec<_>>();
        let glyph_map = document.add_object(Stream::new(dictionary! {}, glyph_map));
        let descendant = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => Object::Name(self.name.as_bytes().to_vec()),
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "FontDescriptor" => descriptor,
            "CIDToGIDMap" => glyph_map,
            "W" => vec![1.into(), Object::Array(widths)],
        });
        let unicode = document.add_object(Stream::new(dictionary! {}, to_unicode(&self.glyphs)));
        document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0",
            "BaseFont" => Object::Name(self.name.into_bytes()),
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![Object::Reference(descendant)],
            "ToUnicode" => unicode,
        })
    }
}

fn to_unicode(glyphs: &BTreeMap<char, Glyph>) -> Vec<u8> {
    let mut output = String::from(concat!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n",
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n",
        "/CMapName /DocRedockUnicode def\n/CMapType 2 def\n",
        "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    ));
    let entries = glyphs.iter().collect::<Vec<_>>();
    for batch in entries.chunks(100) {
        let _ = writeln!(output, "{} beginbfchar", batch.len());
        for (&character, glyph) in batch.iter().copied() {
            let _ = write!(output, "<{:04X}> <", glyph.cid);
            for unit in character.encode_utf16(&mut [0; 2]) {
                let _ = write!(output, "{unit:04X}");
            }
            output.push_str(">\n");
        }
        output.push_str("endbfchar\n");
    }
    output.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    output.into_bytes()
}

fn system_fonts() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("WINDIR") {
        roots.push(PathBuf::from(root).join("Fonts"));
    }
    #[cfg(target_os = "macos")]
    roots.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
    #[cfg(all(unix, not(target_os = "macos")))]
    roots.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
    let mut paths = Vec::new();
    let mut entries = 0;
    let mut pending = roots.into_iter().map(|path| (path, 0)).collect::<Vec<_>>();
    while let Some((directory, depth)) = pending.pop() {
        if let Ok(children) = fs::read_dir(directory) {
            for entry in children.flatten() {
                entries += 1;
                if entries > 8 * SYSTEM_FONT_LIMIT || paths.len() == SYSTEM_FONT_LIMIT {
                    return paths;
                }
                if let Ok(kind) = entry.file_type() {
                    let path = entry.path();
                    if kind.is_dir() && depth < 8 {
                        pending.push((path, depth + 1));
                    } else if kind.is_file()
                        && path.extension().is_some_and(|ext| {
                            ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("ttc")
                        })
                    {
                        paths.push(path);
                    }
                }
            }
        }
    }
    paths
}

fn extract_face(data: &[u8], face: u32) -> Result<Vec<u8>, Error> {
    let bad = || Error::InvalidInput("The TrueType collection face could not be extracted.");
    let word = |start: usize| -> Option<u32> {
        Some(u32::from_be_bytes(
            data.get(start..start.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    let index = usize::try_from(face).map_err(|_| bad())?;
    let offset = word(
        index
            .checked_mul(4)
            .and_then(|i| i.checked_add(12))
            .ok_or_else(bad)?,
    )
    .ok_or_else(bad)? as usize;
    let fixed = data
        .get(offset..offset.checked_add(12).ok_or_else(bad)?)
        .ok_or_else(bad)?;
    let tables = u16::from_be_bytes([fixed[4], fixed[5]]) as usize;
    if !(1..=512).contains(&tables) {
        return Err(bad());
    }
    let start = offset + 12;
    let end = start + 16 * tables;
    let directory = data.get(start..end).ok_or_else(bad)?;
    let mut result = Vec::from(fixed);
    result.extend_from_slice(directory);
    let mut head = None;
    for index in 0..tables {
        let record = start + index * 16;
        let table_start = word(record + 8).ok_or_else(bad)? as usize;
        let table_size = word(record + 12).ok_or_else(bad)? as usize;
        let table = data
            .get(table_start..table_start.checked_add(table_size).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        let output_offset = result.len();
        if output_offset.saturating_add(table_size + 3) as u64 > FONT_LIMIT {
            return Err(bad());
        }
        result.extend_from_slice(table);
        result.resize((result.len() + 3) & !3, 0);
        if &data[record..record + 4] == b"head" {
            if table_size < 12 || head.replace(output_offset + 8).is_some() {
                return Err(bad());
            }
            result[output_offset + 8..output_offset + 12].fill(0);
        }
        let checksum = checksum(&result[output_offset..]);
        let output_record = 12 + index * 16;
        result[output_record + 4..output_record + 8].copy_from_slice(&checksum.to_be_bytes());
        result[output_record + 8..output_record + 12]
            .copy_from_slice(&(output_offset as u32).to_be_bytes());
    }
    let head = head.ok_or_else(bad)?;
    let adjustment = 0xB1B0AFBAu32.wrapping_sub(checksum(&result));
    result[head..head + 4].copy_from_slice(&adjustment.to_be_bytes());
    Ok(result)
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks_exact(4).fold(0u32, |sum, bytes| {
        sum.wrapping_add(u32::from_be_bytes(
            bytes.try_into().expect("four-byte chunk"),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font_with_permissions(fs_type: u16) -> Vec<u8> {
        let mut os2 = vec![0; 78];
        os2[8..10].copy_from_slice(&fs_type.to_be_bytes());
        let mut head = vec![0; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let tables = [
            (*b"OS/2", os2),
            (*b"glyf", vec![0; 10]),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"maxp", vec![0, 1, 0, 0, 0, 1]),
        ];
        let mut data = vec![0; 12 + 16 * tables.len()];
        data[..4].copy_from_slice(&1u32.wrapping_shl(16).to_be_bytes());
        data[4..6].copy_from_slice(&(tables.len() as u16).to_be_bytes());
        for (index, (tag, bytes)) in tables.into_iter().enumerate() {
            let record = 12 + 16 * index;
            let offset = data.len() as u32;
            data[record..record + 4].copy_from_slice(&tag);
            data[record + 8..record + 12].copy_from_slice(&offset.to_be_bytes());
            data[record + 12..record + 16].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
            data.extend(bytes);
            data.resize((data.len() + 3) & !3, 0);
        }
        data
    }

    #[test]
    fn explicit_and_discovered_font_paths_reject_restricted_and_bitmap_only_embedding() {
        let characters = BTreeSet::new();
        let permitted = font_with_permissions(0);
        assert!(EmbeddedFont::from_bytes(permitted, 0, &characters).is_ok());
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("synthetic.ttf");
        for flag in [2, 0x0200] {
            let bytes = font_with_permissions(flag);
            let face = Face::parse(&bytes, 0).unwrap();
            if flag == 2 {
                assert_eq!(face.permissions(), Some(Permissions::Restricted));
                assert!(face.is_outline_embedding_allowed());
            }
            // Automatic discovery uses this parser before accepting candidates.
            assert!(matches!(
                EmbeddedFont::glyphs(&bytes, 0, &characters),
                Err(Error::Unsupported(_))
            ));
            fs::write(&path, bytes).unwrap();
            assert!(matches!(
                EmbeddedFont::resolve(&characters, Some(&path), Some(0)),
                Err(Error::Unsupported(_))
            ));
        }
    }
}
