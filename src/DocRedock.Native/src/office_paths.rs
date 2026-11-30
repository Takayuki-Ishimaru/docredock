use core::mem::{size_of, MaybeUninit};

const NORMALIZE: u32 = 0;
const WORD_TARGET: u32 = 1;
const SOURCE_TARGET: u32 = 2;
const DRAWING_TARGET: u32 = 3;
const SLASH: u16 = b'/' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const DOT: u16 = b'.' as u16;

struct ResultPath<'a> {
    buffer: &'a mut [MaybeUninit<u16>],
    start: usize,
    has_segment: bool,
    parents: usize,
}

impl ResultPath<'_> {
    fn prepend(&mut self, segment: &[u16]) {
        if self.parents != 0 {
            self.parents -= 1;
            return;
        }
        if self.has_segment {
            self.start -= 1;
            self.buffer[self.start].write(SLASH);
        }
        self.has_segment = true;
        self.start -= segment.len();
        for (unit, slot) in segment.iter().zip(&mut self.buffer[self.start..]) {
            slot.write(*unit);
        }
    }

    fn normalize(&mut self, path: &[u16], accept_backslash: bool) {
        for segment in path.rsplit(|&unit| unit == SLASH || (accept_backslash && unit == BACKSLASH))
        {
            match segment {
                [] | [DOT] => (),
                [DOT, DOT] => self.parents += 1,
                _ => self.prepend(segment),
            }
        }
    }
}

/// Writes the resolved UTF-16 part name to the end of the supplied buffer and
/// returns its length. -1 indicates invalid arguments, -2 an unresolved drawing
/// target. The buffer must have room for both input lengths plus one separator.
///
/// # Safety
///
/// Nonempty inputs must point to readable, initialized and aligned UTF-16.
/// Output must be aligned and writable, and must be disjoint from the inputs.
#[no_mangle]
pub unsafe extern "C" fn dr_office_part_path(
    profile: u32,
    source: *const u16,
    source_len: usize,
    target: *const u16,
    target_len: usize,
    output: *mut u16,
    output_len: usize,
) -> isize {
    let max_len = isize::MAX as usize / size_of::<u16>();
    let required = source_len
        .checked_add(target_len)
        .and_then(|length| length.checked_add(1));
    if profile > DRAWING_TARGET
        || output.is_null()
        || output_len > max_len
        || required.is_none_or(|length| length > output_len)
        || (source.is_null() && source_len != 0)
        || (target.is_null() && target_len != 0)
    {
        return -1;
    }
    if profile == DRAWING_TARGET && !(1..=1024).contains(&target_len) {
        return -2;
    }

    // SAFETY: empty inputs need no pointer, and all nonempty input and output
    // sizes fit Rust slices. The caller supplies valid, aligned buffers.
    let (source, target, buffer) = unsafe {
        (
            units(source, source_len),
            units(target, target_len),
            core::slice::from_raw_parts_mut(output.cast::<MaybeUninit<u16>>(), output_len),
        )
    };
    let rooted = target.first() == Some(&SLASH);
    let mut path = ResultPath {
        start: output_len,
        buffer,
        has_segment: false,
        parents: 0,
    };
    path.normalize(target, profile != DRAWING_TARGET);
    match profile {
        WORD_TARGET => {
            // Word retains empty, backslash, and dot segments from the base entry.
            if let Some(slash) = source.iter().rposition(|&unit| unit == SLASH) {
                for segment in source[..slash].rsplit(|&unit| unit == SLASH) {
                    path.prepend(segment);
                }
            }
        }
        SOURCE_TARGET if !rooted => {
            if let Some(slash) = source.iter().rposition(|&unit| unit == SLASH) {
                path.normalize(&source[..slash], true);
            }
        }
        DRAWING_TARGET if !rooted => {
            for segment in source
                .rsplit(|&unit| unit == SLASH)
                .filter(|segment| !segment.is_empty())
            {
                path.prepend(segment);
            }
        }
        NORMALIZE | SOURCE_TARGET | DRAWING_TARGET => (),
        _ => unreachable!("profile was checked before scanning"),
    }
    let written = output_len - path.start;
    if profile == DRAWING_TARGET && (path.parents != 0 || written == 0) {
        return -2;
    }
    written as isize
}

unsafe fn units<'a>(data: *const u16, len: usize) -> &'a [u16] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: the caller supplies a readable array for a nonempty input.
        unsafe { core::slice::from_raw_parts(data, len) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(profile: u32, source: &str, target: &str) -> Option<String> {
        let source: Vec<_> = source.encode_utf16().collect();
        let target: Vec<_> = target.encode_utf16().collect();
        let mut output = vec![0u16; source.len() + target.len() + 1];
        let len = unsafe {
            dr_office_part_path(
                profile,
                source.as_ptr(),
                source.len(),
                target.as_ptr(),
                target.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        (len >= 0).then(|| String::from_utf16(&output[output.len() - len as usize..]).unwrap())
    }

    #[test]
    fn general_names_collapse_separators_and_parent_segments() {
        assert_eq!(
            path(NORMALIZE, "", "/xl\\drawings//./../sheet.xml").as_deref(),
            Some("xl/sheet.xml")
        );
        assert_eq!(path(NORMALIZE, "", "../../💡 /x").as_deref(), Some("💡 /x"));
        assert_eq!(path(NORMALIZE, "", ".//x/..").as_deref(), Some(""));
    }

    #[test]
    fn word_retains_base_segments_and_joins_rooted_targets_the_legacy_way() {
        assert_eq!(
            path(WORD_TARGET, "/a//./part", "/../next").as_deref(),
            Some("/a//next")
        );
        assert_eq!(
            path(WORD_TARGET, "word/part", "/media/i").as_deref(),
            Some("word/media/i")
        );
        assert_eq!(path(WORD_TARGET, "part", "../y").as_deref(), Some("y"));
    }

    #[test]
    fn source_reader_recognizes_only_forward_slashes_as_absolute() {
        assert_eq!(
            path(SOURCE_TARGET, "a/./x/y.xml", "../image").as_deref(),
            Some("a/image")
        );
        assert_eq!(
            path(SOURCE_TARGET, "a/./x/y.xml", "/image").as_deref(),
            Some("image")
        );
        assert_eq!(
            path(SOURCE_TARGET, "a/./x/y.xml", "\\image").as_deref(),
            Some("a/x/image")
        );
    }

    #[test]
    fn drawing_targets_use_strict_forward_slash_paths() {
        assert_eq!(
            path(DRAWING_TARGET, "a/b", "../media/x").as_deref(),
            Some("a/media/x")
        );
        assert_eq!(path(DRAWING_TARGET, "a/b", "/../image"), None);
        assert_eq!(path(DRAWING_TARGET, "a/b", "../../.."), None);
        assert_eq!(path(DRAWING_TARGET, "a/b", "/"), None);
        assert_eq!(
            path(DRAWING_TARGET, "a/b", "tab\\x").as_deref(),
            Some("a/b/tab\\x")
        );
    }

    #[test]
    fn invalid_buffer_is_untouched_and_empty_paths_can_use_null_sources() {
        let mut output = [91u16; 2];
        let input = [b'a' as u16; 2];
        let status = unsafe {
            dr_office_part_path(
                NORMALIZE,
                core::ptr::null(),
                0,
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert_eq!(status, -1);
        assert_eq!(output, [91; 2]);
        let status = unsafe {
            dr_office_part_path(
                NORMALIZE,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert_eq!(status, 0);
    }
}
