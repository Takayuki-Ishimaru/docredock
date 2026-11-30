//! Byte ranges of Word body blocks, text boxes, and fragment elements.

use std::alloc::{alloc, Layout};
use std::collections::HashMap;
use std::ffi::c_void;
use std::{ptr, slice};

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanError {
    InvalidArgument = -1,
    MalformedTag = -2,
    MalformedNesting = -3,
    UnbalancedBody = -4,
    FragmentDeclaration = -5,
    MalformedFragment = -6,
    UnbalancedFragment = -7,
    UnterminatedSpecial = -8,
    UnterminatedTag = -9,
    AllocationFailed = -10,
}

#[repr(C)]
pub struct ScanResult {
    pub handle: *mut c_void,
    pub records: *const SliceRecord,
    pub count: i32,
    pub body_end: i32,
    pub paths: *const u8,
    pub path_len: i32,
}

impl ScanResult {
    const EMPTY: Self = Self {
        handle: ptr::null_mut(),
        records: ptr::null(),
        count: 0,
        body_end: -1,
        paths: ptr::null(),
        path_len: 0,
    };
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SliceRecord {
    pub start: i32,
    pub end: i32,
    pub name_start: i32,
    pub name_length: i32,
    pub context: i32,
    pub ordinal: i32,
    pub path_start: i32,
    pub path_length: i32,
    pub kind: i32,
}

impl SliceRecord {
    fn new(tag: Tag, end: usize, kind: i32) -> Self {
        Self {
            start: tag.start as i32,
            end: end as i32,
            name_start: tag.name_start as i32,
            name_length: (tag.name_end - tag.name_start) as i32,
            context: -1,
            ordinal: -1,
            path_start: -1,
            path_length: 0,
            kind,
        }
    }
}

struct OwnedScan {
    records: Vec<SliceRecord>,
    paths: Vec<u8>,
}

fn allocate_result(owned: OwnedScan) -> Result<Box<OwnedScan>, ScanError> {
    // OwnedScan has a nonzero size. Box takes over the allocation from the
    // global allocator with the same layout after the value is initialized.
    let address = unsafe { alloc(Layout::new::<OwnedScan>()) }.cast::<OwnedScan>();
    if address.is_null() {
        return Err(ScanError::AllocationFailed);
    }
    unsafe {
        address.write(owned);
        Ok(Box::from_raw(address))
    }
}

fn reserve<T>(items: &mut Vec<T>, additional: usize) -> Result<(), ScanError> {
    items
        .try_reserve(additional)
        .map_err(|_| ScanError::AllocationFailed)
}

fn push<T>(items: &mut Vec<T>, value: T) -> Result<(), ScanError> {
    reserve(items, 1)?;
    items.push(value);
    Ok(())
}

/// Produce the Word body index (mode 0) or the element index of a fragment (mode 1).
/// A successful result owns the two arrays until its handle is freed. The input
/// remains the caller's property and is not used after this call. Failure to
/// reserve storage returns -10 and leaves the result empty.
///
/// # Safety
/// Positive `len` requires `input` to address that many readable bytes.
/// Non-null `out` must be aligned and writable for one `ScanResult`, disjoint
/// from the input. Free a preceding result before replacing it.
#[no_mangle]
pub unsafe extern "C" fn dr_xml_scan(
    input: *const u8,
    len: i32,
    mode: i32,
    out: *mut ScanResult,
) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return ScanError::InvalidArgument as i32;
    }
    unsafe { out.write(ScanResult::EMPTY) };

    if len < 0 || (len > 0 && input.is_null()) || !matches!(mode, 0 | 1) {
        return ScanError::InvalidArgument as i32;
    }
    let input = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(input, len as usize) }
    };
    let (owned, body_end) = match if mode == 0 {
        scan_body(input)
    } else {
        scan_fragment(input)
    } {
        Ok(result) => result,
        Err(error) => return error as i32,
    };

    let Ok(count) = i32::try_from(owned.records.len()) else {
        return ScanError::InvalidArgument as i32;
    };
    let Ok(path_len) = i32::try_from(owned.paths.len()) else {
        return ScanError::InvalidArgument as i32;
    };
    let owned = match allocate_result(owned) {
        Ok(owned) => owned,
        Err(error) => return error as i32,
    };
    let records = if count == 0 {
        ptr::null()
    } else {
        owned.records.as_ptr()
    };
    let paths = if path_len == 0 {
        ptr::null()
    } else {
        owned.paths.as_ptr()
    };
    unsafe {
        out.write(ScanResult {
            handle: Box::into_raw(owned).cast(),
            records,
            count,
            body_end,
            paths,
            path_len,
        })
    };
    0
}

/// Release the arrays described by a scan result.
///
/// # Safety
/// A non-null `handle` must come from a successful call to `dr_xml_scan`
/// and must be passed here exactly once. Array pointers cannot be used after this call.
#[no_mangle]
pub unsafe extern "C" fn dr_xml_scan_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle.cast::<OwnedScan>()) });
    }
}

#[derive(Clone, Copy)]
struct Tag {
    start: usize,
    end: usize,
    name_start: usize,
    name_end: usize,
    closing: bool,
    empty: bool,
}

impl Tag {
    fn name(self, input: &[u8]) -> &[u8] {
        &input[self.name_start..self.name_end]
    }
}

struct Lexer<'a> {
    input: &'a [u8],
    cursor: usize,
    fragment: bool,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a [u8], fragment: bool) -> Self {
        Self {
            input,
            cursor: 0,
            fragment,
        }
    }

    fn next(&mut self) -> Result<Option<Tag>, ScanError> {
        let input = self.input;
        while let Some(offset) = input[self.cursor..].iter().position(|&byte| byte == b'<') {
            let start = self.cursor + offset;
            let tail = &input[start..];
            let special = if tail.starts_with(b"<!--") {
                Some((4, &b"-->"[..]))
            } else if tail.starts_with(b"<![CDATA[") {
                Some((9, &b"]]>"[..]))
            } else if tail.starts_with(b"<?") {
                Some((2, &b"?>"[..]))
            } else {
                None
            };
            if let Some((prefix, terminator)) = special {
                let body = start + prefix;
                let Some(close) = input[body..]
                    .windows(terminator.len())
                    .position(|window| window == terminator)
                else {
                    return Err(ScanError::UnterminatedSpecial);
                };
                self.cursor = body + close + terminator.len();
                continue;
            }
            if tail.starts_with(b"<!") {
                if self.fragment {
                    return Err(ScanError::FragmentDeclaration);
                }
                self.cursor = tag_end(input, start + 2)? + 1;
                continue;
            }

            let closing = tail.starts_with(b"</");
            let qualified_start = start + 1 + usize::from(closing);
            let mut name_start = qualified_start;
            let mut name_end = qualified_start;
            while let Some(&byte) = input.get(name_end).filter(|&&byte| is_name_byte(byte)) {
                name_end += 1;
                if byte == b':' {
                    name_start = name_end;
                }
            }
            if name_end == qualified_start {
                return Err(if self.fragment {
                    ScanError::MalformedFragment
                } else {
                    ScanError::MalformedTag
                });
            }
            let close = tag_end(input, name_end)?;
            let empty = !closing
                && input[name_end..close]
                    .iter()
                    .rev()
                    .find(|&&byte| !is_latin1_whitespace(byte))
                    == Some(&b'/');
            self.cursor = close + 1;
            return Ok(Some(Tag {
                start,
                end: self.cursor,
                name_start,
                name_end,
                closing,
                empty,
            }));
        }
        Ok(None)
    }
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.')
}

fn is_latin1_whitespace(byte: u8) -> bool {
    // The original calls .NET char.IsWhiteSpace on the byte widened to char.
    matches!(byte, 0x09..=0x0d | 0x20 | 0x85 | 0xa0)
}

fn tag_end(input: &[u8], start: usize) -> Result<usize, ScanError> {
    let mut quote = None;
    for (offset, &byte) in input[start..].iter().enumerate() {
        match quote {
            Some(current) if current == byte => quote = None,
            Some(_) => {}
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if byte == b'>' => return Ok(start + offset),
            None => {}
        }
    }
    Err(ScanError::UnterminatedTag)
}

fn scan_fragment(input: &[u8]) -> Result<(OwnedScan, i32), ScanError> {
    let mut lexer = Lexer::new(input, true);
    let mut stack: Vec<Tag> = Vec::new();
    let mut records = Vec::new();
    while let Some(tag) = lexer.next()? {
        if tag.closing {
            let Some(opened) = stack.pop() else {
                return Err(ScanError::UnbalancedFragment);
            };
            if opened.name(input) != tag.name(input) {
                return Err(ScanError::UnbalancedFragment);
            }
            push(&mut records, SliceRecord::new(opened, tag.end, 2))?;
        } else if tag.empty {
            push(&mut records, SliceRecord::new(tag, tag.end, 2))?;
        } else {
            push(&mut stack, tag)?;
        }
    }
    if !stack.is_empty() {
        return Err(ScanError::UnbalancedFragment);
    }
    records.sort_unstable_by_key(|record| record.start);
    Ok((
        OwnedScan {
            records,
            paths: Vec::new(),
        },
        -1,
    ))
}

#[derive(Clone, Copy)]
struct Frame {
    tag: Tag,
    transparent: bool,
    alternate: i32,
    branch: Option<usize>,
    alternate_host: bool,
    inline_alternate: Option<usize>,
    inline_path: Option<usize>,
}

struct TextBox {
    tag: Tag,
    host_start: i32,
    ordinal: i32,
    path: Option<usize>,
}

#[derive(Default)]
struct BodyIndex {
    stack: Vec<Frame>,
    active_blocks: Vec<usize>,
    body_depth: Option<usize>,
    body_end: Option<usize>,
    alternate_ordinal: i32,
    branch_counts: HashMap<i32, usize>,
    inline_counts: HashMap<i32, usize>,
    box_counts: HashMap<i32, usize>,
    box_depth: usize,
    pending_box: Option<TextBox>,
    records: Vec<SliceRecord>,
    paths: Paths,
}

impl BodyIndex {
    fn open(&mut self, tag: Tag, name: &[u8]) -> Result<(), ScanError> {
        let parent = self.stack.last().copied();
        let transparent_parent = parent.filter(|frame| frame.transparent);
        let is_block =
            transparent_parent.is_some() && matches!(name, b"p" | b"tbl" | b"oMathPara" | b"oMath");
        let mut frame = Frame {
            tag,
            transparent: false,
            alternate: transparent_parent.map_or(-1, |frame| frame.alternate),
            branch: transparent_parent.and_then(|frame| frame.branch),
            alternate_host: false,
            inline_alternate: None,
            inline_path: parent.and_then(|frame| frame.inline_path),
        };
        if name == b"body" {
            frame.transparent = true;
            frame.alternate = -1;
            frame.branch = None;
        } else if transparent_parent.is_some() && matches!(name, b"sdt" | b"sdtContent") {
            frame.transparent = true;
        } else if let Some(parent) = transparent_parent.filter(|_| name == b"AlternateContent") {
            frame.alternate_host = true;
            if parent.alternate < 0 {
                frame.alternate = self.alternate_ordinal;
                self.alternate_ordinal += 1;
                frame.branch = None;
            }
        } else if let Some(parent) = parent.filter(|frame| frame.alternate_host && is_branch(name))
        {
            frame.transparent = true;
            frame.alternate = parent.alternate;
            let branch = self.branch_label(name, parent.tag.start)?;
            frame.branch = Some(self.paths.add(parent.branch, branch, None)?);
        } else if name == b"AlternateContent" {
            let host = self.host_start();
            frame.inline_alternate = Some(next_count(&mut self.inline_counts, host)?);
        } else if let Some((parent, ordinal)) = parent
            .filter(|_| is_branch(name))
            .and_then(|frame| frame.inline_alternate.map(|ordinal| (frame, ordinal)))
        {
            let branch = self.branch_label(name, parent.tag.start)?;
            frame.inline_path = Some(self.paths.add(None, branch, Some(ordinal))?);
        }

        if name == b"txbxContent" {
            if self.box_depth == 0 {
                let host_start = self.host_start();
                self.pending_box = Some(TextBox {
                    tag,
                    host_start,
                    ordinal: next_count(&mut self.box_counts, host_start)? as i32,
                    path: frame.inline_path,
                });
            }
            self.box_depth += 1;
        }
        if name == b"body" {
            self.body_depth = Some(self.stack.len() + 1);
        }

        if tag.empty {
            if is_block {
                self.record_block(frame, tag.end)?;
            }
            if name == b"txbxContent" {
                self.close_box(tag.start, tag.end)?;
            }
            if name == b"body" {
                self.body_end = Some(tag.start);
            }
        } else {
            push(&mut self.stack, frame)?;
            if is_block {
                push(&mut self.active_blocks, tag.start)?;
            }
        }
        Ok(())
    }

    fn close(&mut self, tag: Tag, input: &[u8]) -> Result<(), ScanError> {
        let name = tag.name(input);
        let Some(opened) = self.stack.pop() else {
            return Err(ScanError::MalformedNesting);
        };
        if opened.tag.name(input) != name {
            return Err(ScanError::MalformedNesting);
        }
        if self.active_blocks.last() == Some(&opened.tag.start) {
            self.active_blocks.pop();
            self.record_block(opened, tag.end)?;
        }
        if name == b"txbxContent" {
            self.close_box(opened.tag.start, tag.end)?;
        }
        if name == b"body" && self.body_depth == Some(self.stack.len() + 1) {
            self.body_end = Some(tag.start);
        }
        Ok(())
    }

    fn host_start(&self) -> i32 {
        self.active_blocks.last().map_or(-1, |&start| start as i32)
    }

    fn branch_label(&mut self, name: &[u8], host: usize) -> Result<BranchLabel, ScanError> {
        if name == b"Fallback" {
            Ok(BranchLabel::Fallback)
        } else {
            let choice = next_count(&mut self.branch_counts, host as i32)?;
            Ok(BranchLabel::Choice(choice))
        }
    }

    fn record_block(&mut self, opened: Frame, end: usize) -> Result<(), ScanError> {
        let mut record = SliceRecord::new(opened.tag, end, 0);
        record.context = opened.alternate;
        self.record(record, opened.branch)
    }

    fn close_box(&mut self, start: usize, end: usize) -> Result<(), ScanError> {
        self.box_depth -= 1;
        if self.box_depth == 0
            && self
                .pending_box
                .as_ref()
                .is_some_and(|item| item.tag.start == start)
        {
            if let Some(item) = self.pending_box.take() {
                let mut record = SliceRecord::new(item.tag, end, 1);
                record.name_start = 0;
                record.name_length = 0;
                record.context = item.host_start;
                record.ordinal = item.ordinal;
                self.record(record, item.path)?;
            }
        }
        Ok(())
    }

    fn record(&mut self, mut record: SliceRecord, path: Option<usize>) -> Result<(), ScanError> {
        if let Some(path) = path {
            let (start, length) = self.paths.materialize(path)?;
            record.path_start = start;
            record.path_length = length;
        }
        push(&mut self.records, record)
    }
}

fn next_count(counts: &mut HashMap<i32, usize>, key: i32) -> Result<usize, ScanError> {
    if let Some(current) = counts.get_mut(&key) {
        let next = *current;
        *current += 1;
        return Ok(next);
    }
    counts
        .try_reserve(1)
        .map_err(|_| ScanError::AllocationFailed)?;
    counts.insert(key, 1);
    Ok(0)
}

fn is_branch(name: &[u8]) -> bool {
    matches!(name, b"Choice" | b"Fallback")
}

#[derive(Clone, Copy)]
enum BranchLabel {
    Choice(usize),
    Fallback,
}

const CHOICE_PREFIX: &[u8] = b"Choice#";
const FALLBACK_LABEL: &[u8] = b"Fallback";

struct PathNode {
    parent: Option<usize>,
    branch: BranchLabel,
    inline_ordinal: Option<usize>,
    serialized: Option<(i32, i32)>,
}

impl PathNode {
    fn byte_count(&self) -> usize {
        let prefix = self
            .inline_ordinal
            .map_or(0, |value| decimal_width(value) + 1);
        let label = match self.branch {
            BranchLabel::Choice(value) => CHOICE_PREFIX.len() + decimal_width(value),
            BranchLabel::Fallback => FALLBACK_LABEL.len(),
        };
        prefix + label + usize::from(self.parent.is_some())
    }

    // The path serializer reserves the corresponding byte_count first.
    fn append(&self, bytes: &mut Vec<u8>) {
        if self.parent.is_some() {
            bytes.push(b'/');
        }
        if let Some(ordinal) = self.inline_ordinal {
            append_decimal(bytes, ordinal);
            bytes.push(b':');
        }
        match self.branch {
            BranchLabel::Choice(value) => {
                bytes.extend_from_slice(CHOICE_PREFIX);
                append_decimal(bytes, value);
            }
            BranchLabel::Fallback => bytes.extend_from_slice(FALLBACK_LABEL),
        }
    }
}

fn decimal_width(value: usize) -> usize {
    value.checked_ilog10().unwrap_or(0) as usize + 1
}

fn append_decimal(bytes: &mut Vec<u8>, mut value: usize) {
    let mut digits = [0u8; usize::BITS as usize];
    let digits = &mut digits[..decimal_width(value)];
    for slot in digits.iter_mut().rev() {
        *slot = b'0' + (value % 10) as u8;
        value /= 10;
    }
    bytes.extend_from_slice(digits);
}

/// Keep newly found branches as parent links. Copy a path only if a result
/// uses it, even when many nested forks contain no addressable block.
#[derive(Default)]
struct Paths {
    nodes: Vec<PathNode>,
    bytes: Vec<u8>,
    ancestors: Vec<usize>,
}

impl Paths {
    fn add(
        &mut self,
        parent: Option<usize>,
        branch: BranchLabel,
        inline_ordinal: Option<usize>,
    ) -> Result<usize, ScanError> {
        let id = self.nodes.len();
        push(
            &mut self.nodes,
            PathNode {
                parent,
                branch,
                inline_ordinal,
                serialized: None,
            },
        )?;
        Ok(id)
    }

    fn materialize(&mut self, id: usize) -> Result<(i32, i32), ScanError> {
        if let Some(range) = self.nodes[id].serialized {
            return Ok(range);
        }
        self.ancestors.clear();
        let mut len = 0_usize;
        let mut current = Some(id);
        while let Some(index) = current {
            let node = &self.nodes[index];
            push(&mut self.ancestors, index)?;
            len = len
                .checked_add(node.byte_count())
                .ok_or(ScanError::InvalidArgument)?;
            current = node.parent;
        }
        let start = self.bytes.len();
        if len > i32::MAX as usize - start {
            return Err(ScanError::InvalidArgument);
        }
        reserve(&mut self.bytes, len)?;
        for &index in self.ancestors.iter().rev() {
            self.nodes[index].append(&mut self.bytes);
        }
        let range = (start as i32, len as i32);
        self.nodes[id].serialized = Some(range);
        Ok(range)
    }
}

fn scan_body(input: &[u8]) -> Result<(OwnedScan, i32), ScanError> {
    let mut lexer = Lexer::new(input, false);
    let mut index = BodyIndex::default();
    while let Some(tag) = lexer.next()? {
        if tag.closing {
            index.close(tag, input)?;
        } else {
            index.open(tag, tag.name(input))?;
        }
    }
    let Some(body_end) = index.body_end.filter(|_| index.stack.is_empty()) else {
        return Err(ScanError::UnbalancedBody);
    };
    index
        .records
        .sort_unstable_by_key(|record| (record.kind, record.start));
    Ok((
        OwnedScan {
            records: index.records,
            paths: index.paths.bytes,
        },
        body_end as i32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offset(xml: &[u8], marker: &[u8]) -> i32 {
        xml.windows(marker.len())
            .position(|window| window == marker)
            .expect("test marker in XML") as i32
    }

    fn name<'a>(xml: &'a [u8], record: &SliceRecord) -> &'a [u8] {
        let start = record.name_start as usize;
        &xml[start..start + record.name_length as usize]
    }

    fn path<'a>(scan: &'a OwnedScan, record: &SliceRecord) -> Option<&'a str> {
        let start = usize::try_from(record.path_start).ok()?;
        std::str::from_utf8(&scan.paths[start..start + record.path_length as usize]).ok()
    }

    #[test]
    fn overflowing_reservation_is_an_allocation_failure() {
        let mut items = vec![42u8];
        let capacity = items.capacity();
        assert_eq!(
            reserve(&mut items, usize::MAX),
            Err(ScanError::AllocationFailed)
        );
        assert_eq!(items, [42]);
        assert_eq!(items.capacity(), capacity);
    }

    #[test]
    fn branch_label_width_matches_its_bytes_at_maximum_ordinal() {
        let node = PathNode {
            parent: Some(0),
            branch: BranchLabel::Choice(usize::MAX),
            inline_ordinal: Some(usize::MAX),
            serialized: None,
        };
        let mut bytes = Vec::new();
        reserve(&mut bytes, node.byte_count()).unwrap();
        let capacity = bytes.capacity();
        node.append(&mut bytes);
        assert_eq!(bytes.len(), node.byte_count());
        assert_eq!(bytes.capacity(), capacity);
        assert_eq!(bytes, format!("/{0}:Choice#{0}", usize::MAX).as_bytes());
    }

    #[test]
    fn finds_word_blocks_through_content_controls_and_opaque_sections() {
        let xml = br#"<?xml version="1.0"?>
<w:document><w:body><w:p data="has > inside" />
<w:sdt><w:sdtPr><w:p id="opaque"/></w:sdtPr><w:sdtContent>
<w:tbl><w:p id="table child"/></w:tbl><m:oMathPara><m:oMath /></m:oMathPara>
<w:sdt><w:sdtContent><m:oMath /></w:sdtContent></w:sdt>
</w:sdtContent></w:sdt>
<w:sectPr/><w:p><w:r>text</w:r></w:p></w:body></w:document>"#;
        let (scan, body_end) = scan_body(xml).unwrap();
        assert_eq!(body_end, offset(xml, b"</w:body>"));
        let observed: Vec<_> = scan
            .records
            .iter()
            .map(|record| name(xml, record))
            .collect();
        assert_eq!(observed, [&b"p"[..], b"tbl", b"oMathPara", b"oMath", b"p"]);
        assert!(scan
            .records
            .iter()
            .all(|r| r.context == -1 && r.ordinal == -1 && r.path_start == -1 && r.kind == 0));
        let first = scan.records[0];
        let expected = b"<w:p data=\"has > inside\" />";
        assert_eq!(first.start, offset(xml, expected));
        assert_eq!(&xml[first.start as usize..first.end as usize], expected);
        let tbl = scan.records[1];
        assert_eq!(tbl.end, offset(xml, b"</w:tbl>") + 8);
        assert_eq!(tbl.name_start, tbl.start + 3);
        assert!(scan.paths.is_empty());
    }

    #[test]
    fn tracks_nested_body_branch_paths_and_inherited_ordinals() {
        let xml = br#"<w:body><w:sdt><w:sdtContent><mc:AlternateContent>
<mc:Choice><w:p id="first"/><w:p id="same-path"/><mc:AlternateContent>
<mc:Choice><w:p id="inner"/></mc:Choice><mc:Fallback><w:p id="inner-fallback"/></mc:Fallback>
</mc:AlternateContent></mc:Choice>
<mc:Fallback><w:p id="root-fallback"/></mc:Fallback><mc:Choice><w:p id="second"/></mc:Choice>
</mc:AlternateContent></w:sdtContent></w:sdt>
<mc:AlternateContent><mc:Choice><w:p id="other"/></mc:Choice></mc:AlternateContent></w:body>"#;
        let (scan, _) = scan_body(xml).unwrap();
        let observed: Vec<_> = scan
            .records
            .iter()
            .map(|r| (r.context, path(&scan, r)))
            .collect();
        assert_eq!(
            observed,
            [
                (0, Some("Choice#0")),
                (0, Some("Choice#0")),
                (0, Some("Choice#0/Choice#0")),
                (0, Some("Choice#0/Fallback")),
                (0, Some("Fallback")),
                (0, Some("Choice#1")),
                (1, Some("Choice#0")),
            ]
        );
        assert_eq!(scan.records[0].path_start, scan.records[1].path_start);
        assert!(scan
            .records
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start));
    }

    #[test]
    fn text_boxes_keep_host_order_and_inner_inline_branch() {
        let xml = br#"<w:body><w:txbxContent id="standalone" />
<w:p id="host"><mc:AlternateContent>
<mc:Choice><w:txbxContent id="outer"><w:txbxContent id="nested"/></w:txbxContent></mc:Choice>
<mc:Choice><w:txbxContent id="other"/></mc:Choice>
<mc:Fallback><mc:AlternateContent><mc:Choice><w:txbxContent id="inside"/></mc:Choice></mc:AlternateContent></mc:Fallback>
</mc:AlternateContent><w:txbxContent id="plain"/></w:p><w:p/></w:body>"#;
        let (scan, _) = scan_body(xml).unwrap();
        let host = offset(xml, b"<w:p id=\"host\"");
        let blocks = &scan.records[..2];
        assert_eq!(
            (blocks[0].start, blocks[0].end),
            (host, offset(xml, b"</w:p>") + 6)
        );
        assert_eq!(
            (blocks[1].start, blocks[1].end),
            (offset(xml, b"<w:p/>"), offset(xml, b"<w:p/>") + 6)
        );
        let boxes = &scan.records[2..];
        assert!(boxes
            .iter()
            .all(|r| r.kind == 1 && r.name_start == 0 && r.name_length == 0));
        let observed: Vec<_> = boxes
            .iter()
            .map(|r| (r.start, r.context, r.ordinal, path(&scan, r)))
            .collect();
        assert_eq!(
            observed,
            [
                (
                    offset(xml, b"<w:txbxContent id=\"standalone\""),
                    -1,
                    0,
                    None
                ),
                (
                    offset(xml, b"<w:txbxContent id=\"outer\""),
                    host,
                    0,
                    Some("0:Choice#0")
                ),
                (
                    offset(xml, b"<w:txbxContent id=\"other\""),
                    host,
                    1,
                    Some("0:Choice#1")
                ),
                (
                    offset(xml, b"<w:txbxContent id=\"inside\""),
                    host,
                    2,
                    Some("1:Choice#0")
                ),
                (offset(xml, b"<w:txbxContent id=\"plain\""), host, 3, None),
            ]
        );
        assert_eq!(boxes[1].end, offset(xml, b"</w:txbxContent>") + 16);
        assert_eq!(
            &xml[boxes[4].start as usize..boxes[4].end as usize],
            b"<w:txbxContent id=\"plain\"/>"
        );
    }

    #[test]
    fn fragment_names_and_offsets_ignore_special_sections_and_quotes() {
        let xml = b"<!--<fake/>--><one:outer a='>'><?p ignored?><![CDATA[</one:outer>]]><x:part:x/\xa0></two:outer>";
        let (scan, body_end) = scan_fragment(xml).unwrap();
        assert_eq!(body_end, -1);
        let outer = scan.records[0];
        let inner = scan.records[1];
        assert_eq!(scan.records.len(), 2);
        assert_eq!(
            (outer.start, outer.end),
            (offset(xml, b"<one:outer"), xml.len() as i32)
        );
        assert_eq!(
            (inner.start, inner.end),
            (offset(xml, b"<x:part:x"), offset(xml, b"<x:part:x") + 12)
        );
        assert_eq!(name(xml, &outer), b"outer");
        assert_eq!(name(xml, &inner), b"x");
        assert!(scan
            .records
            .iter()
            .all(|r| r.kind == 2 && r.context == -1 && r.path_start == -1));
        assert!(scan.paths.is_empty());
        assert!(scan_fragment(b"<elem/\x85>").is_ok());
        assert!(scan_fragment(b"<elem/\x1c>").is_err());
    }

    #[test]
    fn declaration_policy_and_empty_body_match_the_lexical_scanner() {
        let xml = b"<!DOCTYPE body><body/>";
        let (scan, body_end) = scan_body(xml).unwrap();
        assert_eq!(body_end, offset(xml, b"<body"));
        assert!(scan.records.is_empty());
        assert_eq!(
            scan_fragment(xml).err(),
            Some(ScanError::FragmentDeclaration)
        );
        assert_eq!(scan_body(b"<body><n:body/></body>").unwrap().1, 6);
        assert_eq!(
            scan_body(b"<body></body><x").err(),
            Some(ScanError::UnterminatedTag)
        );
    }

    #[test]
    fn reports_the_first_legacy_failure_for_each_mode() {
        let body_cases: [(&[u8], ScanError); 7] = [
            (b"< ><!--", ScanError::MalformedTag),
            (b"<body></x><!--", ScanError::MalformedNesting),
            (b"<body></x", ScanError::UnterminatedTag),
            (b"<body>", ScanError::UnbalancedBody),
            (b"<x/>", ScanError::UnbalancedBody),
            (b"<body><!--", ScanError::UnterminatedSpecial),
            (b"<!DOCTYPE body", ScanError::UnterminatedTag),
        ];
        for (xml, error) in body_cases {
            assert_eq!(scan_body(xml).err(), Some(error), "{xml:?}");
        }
        let fragment_cases: [(&[u8], ScanError); 7] = [
            (b"<x>< >", ScanError::MalformedFragment),
            (b"<x></y>", ScanError::UnbalancedFragment),
            (b"<x>", ScanError::UnbalancedFragment),
            (b"</x>", ScanError::UnbalancedFragment),
            (b"<!D", ScanError::FragmentDeclaration),
            (b"<?p", ScanError::UnterminatedSpecial),
            (b"<x a='>", ScanError::UnterminatedTag),
        ];
        for (xml, error) in fragment_cases {
            assert_eq!(scan_fragment(xml).err(), Some(error), "{xml:?}");
        }
    }

    #[test]
    fn ffi_uses_owned_results_and_resets_output_on_error() {
        let xml =
            b"<body><AlternateContent><Choice><p/></Choice></AlternateContent></body>".to_vec();
        let mut result = ScanResult::EMPTY;
        assert_eq!(
            unsafe { dr_xml_scan(xml.as_ptr(), xml.len() as i32, 0, &mut result) },
            0
        );
        assert!(!result.handle.is_null());
        assert_eq!(result.body_end, offset(&xml, b"</body>"));
        assert_eq!(result.count, 1);
        drop(xml);
        let record = unsafe { *result.records };
        let paths = unsafe { slice::from_raw_parts(result.paths, result.path_len as usize) };
        assert_eq!(
            &paths[record.path_start as usize..][..record.path_length as usize],
            b"Choice#0"
        );
        unsafe { dr_xml_scan_free(result.handle) };
        assert_eq!(unsafe { dr_xml_scan(ptr::null(), 1, 1, &mut result) }, -1);
        assert!(result.handle.is_null() && result.records.is_null() && result.paths.is_null());
        assert_eq!((result.count, result.body_end, result.path_len), (0, -1, 0));
        assert_eq!(unsafe { dr_xml_scan(ptr::null(), 0, 1, &mut result) }, 0);
        assert!(!result.handle.is_null() && result.records.is_null() && result.paths.is_null());
        unsafe {
            dr_xml_scan_free(result.handle);
            dr_xml_scan_free(ptr::null_mut());
        }
        assert_eq!(unsafe { dr_xml_scan(ptr::null(), 0, 5, &mut result) }, -1);
    }
}
