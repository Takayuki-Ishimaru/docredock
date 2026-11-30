// The Rust port of CliApplication.Arguments.Parse and its option tables: the single
// argument grammar shared by the normal CLI and the MCP routes.
//
// Tokens arrive as ranges into one concatenated UTF-16 buffer so every code unit,
// unpaired surrogates included, passes through without re-encoding. The parser emits a
// dense sequence of actions in original token order; each action points back into the
// buffer with (argument index, offset, length) triples, offsets relative to the
// referenced token, -1 when a coordinate is absent.
//
// The native library must not allocate: actions are written through the raw output
// pointer and the option tables are binary-searched directly from the UTF-16 input,
// mirroring the case-sensitive StringComparer.Ordinal hash sets of the C# original.

/// A half-open range `[start, start + len)` into the concatenated UTF-16 token buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArgRange {
    pub start: i32,
    pub len: i32,
}

/// One emitted action. `kind` is 1 positional, 2 flag, 3 option, 4 unknown single-dash
/// token, 5 unknown long option, 6 flag refusing an inline value, or 7 option missing
/// its value; kinds 4..=7 are terminal. `key_*` locates the option key sub-token and
/// `value_*` locates the value; a coordinate of -1 means absent, and key_start -1 with
/// a present key_arg marks the `-o` alias whose key text the managed adapter supplies.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArgAction {
    pub kind: i32,
    pub key_arg: i32,
    pub key_start: i32,
    pub key_len: i32,
    pub value_arg: i32,
    pub value_start: i32,
    pub value_len: i32,
}

const KIND_POSITIONAL: i32 = 1;
const KIND_FLAG: i32 = 2;
const KIND_OPTION: i32 = 3;
const KIND_UNKNOWN_SHORT: i32 = 4;
const KIND_UNKNOWN_LONG: i32 = 5;
const KIND_FLAG_REFUSES_VALUE: i32 = 6;
const KIND_OPTION_NEEDS_VALUE: i32 = 7;

const HYPHEN: u16 = 0x2D;
const EQUALS: u16 = 0x3D;

// ValueOptions from CliApplication.Arguments, sorted for a binary search.
const VALUE_OPTIONS: [&str; 37] = [
    "ai-package",
    "chunk-chars",
    "content-policy",
    "font-face-index",
    "font-path",
    "format",
    "image",
    "images",
    "lang",
    "max-chars",
    "mermaid-cli",
    "node",
    "ocr",
    "ocr-lang",
    "ocr-review",
    "office-layout",
    "offset",
    "output",
    "output-dir",
    "page",
    "part",
    "pdf-fallback-images",
    "profile",
    "query",
    "range",
    "revisions",
    "sheet",
    "sheets",
    "sidecar",
    "slide",
    "source",
    "table-layout",
    "template",
    "title",
    "to-schema",
    "token-estimate-multiplier",
    "visual-inference",
];

// FlagOptions from CliApplication.Arguments, sorted for a binary search.
const FLAG_OPTIONS: [&str; 29] = [
    "allow-pdf",
    "allow-render-fallback",
    "allow-review",
    "allow-revision-sharing",
    "embed-images",
    "expand-merged-cells",
    "fail-on-review",
    "force",
    "in-place",
    "json",
    "keep-source-extension",
    "no-diagrams",
    "no-expand-merged-cells",
    "no-source-references",
    "no-table-of-contents",
    "ocr-strict",
    "portable-markdown",
    "quiet",
    "replace-original",
    "require-hidden-review",
    "show-formulas",
    "sidecar",
    "split-sheets",
    "strict",
    "svg-previews",
    "table-row-blocks",
    "verbose",
    "verify",
    "with-sources",
];

/// Ordinal comparison of an ASCII table name against a UTF-16 code-unit slice, so a
/// lookup never copies or re-encodes the candidate key.
fn compare_name(name: &str, candidate: &[u16]) -> core::cmp::Ordering {
    let bytes = name.as_bytes();
    let shared = bytes.len().min(candidate.len());
    for (byte, unit) in bytes[..shared].iter().zip(&candidate[..shared]) {
        let order = u16::from(*byte).cmp(unit);
        if order != core::cmp::Ordering::Equal {
            return order;
        }
    }
    bytes.len().cmp(&candidate.len())
}

fn contains_name(table: &[&str], candidate: &[u16]) -> bool {
    let mut low = 0usize;
    let mut high = table.len();
    while low < high {
        let middle = low + (high - low) / 2;
        match compare_name(table[middle], candidate) {
            core::cmp::Ordering::Less => low = middle + 1,
            core::cmp::Ordering::Greater => high = middle,
            core::cmp::Ordering::Equal => return true,
        }
    }
    false
}

/// `value.StartsWith("--", StringComparison.Ordinal)` over code units.
fn starts_with_double_dash(value: &[u16]) -> bool {
    value.first() == Some(&HYPHEN) && value.get(1) == Some(&HYPHEN)
}

/// The `=` split point of a long token, mirroring `string.IndexOf('=')`.
fn find_equals(value: &[u16]) -> Option<usize> {
    value.iter().position(|unit| *unit == EQUALS)
}

const NO_COORD: i32 = -1;

fn positional(arg: i32, len: usize) -> ArgAction {
    ArgAction {
        kind: KIND_POSITIONAL,
        key_arg: NO_COORD,
        key_start: NO_COORD,
        key_len: NO_COORD,
        value_arg: arg,
        value_start: 0,
        value_len: len as i32,
    }
}

fn flag(arg: i32, key_start: i32, key_len: usize) -> ArgAction {
    ArgAction {
        kind: KIND_FLAG,
        key_arg: arg,
        key_start,
        key_len: key_len as i32,
        value_arg: NO_COORD,
        value_start: NO_COORD,
        value_len: NO_COORD,
    }
}

fn option(arg: i32, key_start: i32, key_len: usize, value: ArgCoord) -> ArgAction {
    ArgAction {
        kind: KIND_OPTION,
        key_arg: arg,
        key_start,
        key_len: key_len as i32,
        value_arg: value.arg,
        value_start: value.start,
        value_len: value.len,
    }
}

fn terminal(kind: i32, arg: i32, key_start: i32, key_len: usize) -> ArgAction {
    ArgAction {
        kind,
        key_arg: arg,
        key_start,
        key_len: key_len as i32,
        value_arg: NO_COORD,
        value_start: NO_COORD,
        value_len: NO_COORD,
    }
}

/// A value coordinate: token index plus offset and length within that token.
struct ArgCoord {
    arg: i32,
    start: i32,
    len: i32,
}

/// The `-o` alias has no key text in the buffer: key_start -1 tells the managed
/// adapter to supply "output" while key_arg still identifies the token.
const ALIAS_KEY_START: i32 = -1;
const ALIAS_KEY_LEN: usize = 6;

fn name_is(units: &[u16], name: &str) -> bool {
    compare_name(name, units) == core::cmp::Ordering::Equal
}

fn token_at<'a>(input: &'a [u16], range: &ArgRange) -> &'a [u16] {
    let start = range.start as usize;
    &input[start..start + range.len as usize]
}

fn parse(
    input: &[u16],
    values: &[ArgRange],
    output: &mut [core::mem::MaybeUninit<ArgAction>],
) -> isize {
    let mut written = 0;
    let mut index = 0;
    while index < values.len() {
        let token = token_at(input, &values[index]);
        let arg = index as i32;
        let alias = name_is(token, "-o");
        let (action, consumed) = if !alias && !starts_with_double_dash(token) {
            if token.first() == Some(&HYPHEN) && token.len() != 1 {
                (terminal(KIND_UNKNOWN_SHORT, arg, 0, token.len()), 0)
            } else {
                (positional(arg, token.len()), 0)
            }
        } else {
            long_option(input, values, index, token, alias)
        };
        output[written].write(action);
        written += 1;
        if action.kind >= KIND_UNKNOWN_SHORT {
            break;
        }
        index += 1 + consumed;
    }
    written as isize
}

fn long_option(
    input: &[u16],
    values: &[ArgRange],
    index: usize,
    token: &[u16],
    alias: bool,
) -> (ArgAction, usize) {
    let arg = index as i32;
    let (key, start, len, equals) = if alias {
        (&[][..], ALIAS_KEY_START, ALIAS_KEY_LEN, None)
    } else {
        let equals = find_equals(&token[2..]).map(|position| position + 2);
        let key = &token[2..equals.unwrap_or(token.len())];
        (key, 2, key.len(), equals)
    };
    let next = values.get(index + 1).map(|range| token_at(input, range));
    let next_value = next.filter(|candidate| !starts_with_double_dash(candidate));
    let sidecar_value = name_is(key, "sidecar") && (equals.is_some() || next_value.is_some());
    let ocr_flag = name_is(key, "ocr")
        && equals.is_none()
        && !next.is_some_and(|token| {
            name_is(token, "auto") || name_is(token, "on") || name_is(token, "off")
        });

    if ocr_flag || (!sidecar_value && contains_name(&FLAG_OPTIONS, key)) {
        if equals.is_some() {
            return (terminal(KIND_FLAG_REFUSES_VALUE, arg, start, len), 0);
        }
        return (flag(arg, start, len), 0);
    }
    if !alias && !contains_name(&VALUE_OPTIONS, key) {
        return (terminal(KIND_UNKNOWN_LONG, arg, start, len), 0);
    }
    if let Some(position) = equals {
        let value = ArgCoord {
            arg,
            start: (position + 1) as i32,
            len: (token.len() - position - 1) as i32,
        };
        return (option(arg, start, len, value), 0);
    }
    if let Some(value) = next_value {
        let value = ArgCoord {
            arg: arg + 1,
            start: 0,
            len: value.len() as i32,
        };
        return (option(arg, start, len, value), 1);
    }
    (terminal(KIND_OPTION_NEEDS_VALUE, arg, start, len), 0)
}

/// Parses the token ranges of a command line into actions in one left-to-right pass.
///
/// # Safety
///
/// When `args_len` is nonzero, `args` and `output` must be aligned and point to
/// disjoint buffers with room for at least `args_len` items, `source` must be aligned
/// and point to a disjoint initialized buffer with room for `source_len` UTF-16 units,
/// and every range must lie within `source`. The output may be uninitialized.
///
/// `args_len == 0` returns 0 and accepts null pointers; `source_len == 0` accepts a
/// null `source`. A null `args` or `output` with nonzero `args_len`, an `output_len`
/// below `args_len`, or a range outside the source returns -1 without touching the
/// output. Success returns the number of actions written; a terminal error action is
/// the last one.
#[no_mangle]
pub unsafe extern "C" fn dr_cli_arguments(
    source: *const u16,
    source_len: usize,
    args: *const ArgRange,
    args_len: usize,
    output: *mut ArgAction,
    output_len: usize,
) -> isize {
    if args_len == 0 {
        return 0;
    }
    if source_len > isize::MAX as usize / core::mem::size_of::<u16>()
        || args_len > i32::MAX as usize
        || args_len > isize::MAX as usize / core::mem::size_of::<ArgRange>()
        || output_len < args_len
        || args_len > isize::MAX as usize / core::mem::size_of::<ArgAction>()
    {
        return -1;
    }
    if args.is_null()
        || !args.is_aligned()
        || output.is_null()
        || !output.is_aligned()
        || (source_len != 0 && (source.is_null() || !source.is_aligned()))
    {
        return -1;
    }
    // SAFETY: the checks above leave nonnull, aligned, in-bounds buffers; the source
    // is initialized and the output may be uninitialized.
    let (input, tokens, actions) = unsafe {
        (
            // A null source is only accepted with zero length, where no units are read.
            if source_len == 0 {
                &[][..]
            } else {
                core::slice::from_raw_parts(source, source_len)
            },
            core::slice::from_raw_parts(args, args_len),
            core::slice::from_raw_parts_mut(
                output.cast::<core::mem::MaybeUninit<ArgAction>>(),
                args_len,
            ),
        )
    };
    // Validate every range before writing: a malformed call returns -1 untouched.
    for range in tokens {
        if range.start < 0
            || range.len < 0
            || range.start as usize > source_len
            || range.len as usize > source_len - range.start as usize
        {
            return -1;
        }
    }
    parse(input, tokens, actions)
}

#[cfg(test)]
mod tests {
    use super::{dr_cli_arguments, ArgAction, ArgRange, FLAG_OPTIONS, VALUE_OPTIONS};

    const SENTINEL: ArgAction = ArgAction {
        kind: 99,
        key_arg: 99,
        key_start: 99,
        key_len: 99,
        value_arg: 99,
        value_start: 99,
        value_len: 99,
    };

    /// Concatenates tokens into one UTF-16 buffer and returns the buffer with ranges.
    fn buffer(tokens: &[&[u16]]) -> (Vec<u16>, Vec<ArgRange>) {
        let mut source = Vec::new();
        let mut ranges = Vec::new();
        for token in tokens {
            ranges.push(ArgRange {
                start: source.len() as i32,
                len: token.len() as i32,
            });
            source.extend_from_slice(token);
        }
        (source, ranges)
    }

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// Parses string tokens, returning the call result and the whole output buffer so
    /// tests can inspect what was written and what was left as the sentinel.
    fn parse(tokens: &[&str]) -> (isize, Vec<ArgAction>) {
        let owned: Vec<Vec<u16>> = tokens.iter().map(|token| units(token)).collect();
        let refs: Vec<&[u16]> = owned.iter().map(Vec::as_slice).collect();
        parse_units(&refs)
    }

    fn parse_units(tokens: &[&[u16]]) -> (isize, Vec<ArgAction>) {
        let (source, ranges) = buffer(tokens);
        let mut output = vec![SENTINEL; tokens.len()];
        let count = unsafe {
            dr_cli_arguments(
                source.as_ptr(),
                source.len(),
                ranges.as_ptr(),
                ranges.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        (count, output)
    }

    fn actions(output: &[ArgAction], count: isize) -> &[ArgAction] {
        &output[..count as usize]
    }

    fn pos(arg: i32, len: usize) -> ArgAction {
        ArgAction {
            kind: 1,
            key_arg: -1,
            key_start: -1,
            key_len: -1,
            value_arg: arg,
            value_start: 0,
            value_len: len as i32,
        }
    }

    fn flag(arg: i32, start: i32, len: i32) -> ArgAction {
        ArgAction {
            kind: 2,
            key_arg: arg,
            key_start: start,
            key_len: len,
            value_arg: -1,
            value_start: -1,
            value_len: -1,
        }
    }

    fn opt(arg: i32, start: i32, len: i32, value: ArgAction) -> ArgAction {
        ArgAction {
            kind: 3,
            key_arg: arg,
            key_start: start,
            key_len: len,
            value_arg: value.value_arg,
            value_start: value.value_start,
            value_len: value.value_len,
        }
    }

    fn terminal(kind: i32, arg: i32, start: i32, len: i32) -> ArgAction {
        ArgAction {
            kind,
            key_arg: arg,
            key_start: start,
            key_len: len,
            value_arg: -1,
            value_start: -1,
            value_len: -1,
        }
    }

    fn inline(arg: i32, start: i32, len: i32) -> ArgAction {
        ArgAction {
            kind: 1,
            key_arg: -1,
            key_start: -1,
            key_len: -1,
            value_arg: arg,
            value_start: start,
            value_len: len,
        }
    }

    #[test]
    fn flags_positionals_and_the_output_alias() {
        let (count, output) = parse(&["--json", "in.md", "-o", "out.md"]);
        assert_eq!(count, 3, "{output:?}");
        assert_eq!(
            actions(&output, count),
            &[flag(0, 2, 4), pos(1, 5), opt(2, -1, 6, pos(3, 6)),]
        );
        // The untouched tail proves only `count` actions were written.
        assert_eq!(output[3], SENTINEL);
    }

    #[test]
    fn case_sensitive_tables_reject_otherwise() {
        // "JSON" is not the "json" flag: StringComparer.Ordinal, exact case.
        let (count, output) = parse(&["--JSON"]);
        assert_eq!(count, 1);
        assert_eq!(actions(&output, count), &[terminal(5, 0, 2, 4)]);
        let (count, output) = parse(&["--Output", "x"]);
        assert_eq!(count, 1);
        assert_eq!(actions(&output, count), &[terminal(5, 0, 2, 6)]);
    }

    #[test]
    fn unknown_single_dash_is_whole_token_and_stops() {
        let (count, output) = parse(&["in.md", "-x", "--json"]);
        assert_eq!(count, 2);
        assert_eq!(actions(&output, count), &[pos(0, 5), terminal(4, 1, 0, 2)]);
        // A bare "-" is a positional, not an unknown option.
        let (count, output) = parse(&["-"]);
        assert_eq!(count, 1);
        assert_eq!(actions(&output, count), &[pos(0, 1)]);
    }

    #[test]
    fn sidecar_and_ocr_switch_between_flag_and_option() {
        // --sidecar: flag when nothing or a "--" token follows, option otherwise.
        let (count, output) = parse(&["--sidecar"]);
        assert_eq!(actions(&output, count), &[flag(0, 2, 7)]);
        let (count, output) = parse(&["--sidecar", "--json"]);
        assert_eq!(actions(&output, count), &[flag(0, 2, 7), flag(1, 2, 4)]);
        let (count, output) = parse(&["--sidecar", "dir"]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 7, pos(1, 3))]);
        let (count, output) = parse(&["--sidecar=", "x"]);
        assert_eq!(
            actions(&output, count),
            &[opt(0, 2, 7, inline(0, 10, 0)), pos(1, 1)]
        );
        // --ocr: flag unless '=' or exactly auto/on/off follows it.
        let (count, output) = parse(&["--ocr"]);
        assert_eq!(actions(&output, count), &[flag(0, 2, 3)]);
        let (count, output) = parse(&["--ocr", "auto"]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 3, pos(1, 4))]);
        let (count, output) = parse(&["--ocr", "Auto"]);
        assert_eq!(actions(&output, count), &[flag(0, 2, 3), pos(1, 4)]);
        let (count, output) = parse(&["--ocr=off"]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 3, inline(0, 6, 3))]);
        let (count, output) = parse(&["--ocr", "-x", "ignored"]);
        assert_eq!(
            actions(&output, count),
            &[flag(0, 2, 3), terminal(4, 1, 0, 2)]
        );
    }

    #[test]
    fn inline_equals_empty_values_and_refused_flags() {
        let (count, output) = parse(&["--lang="]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 4, inline(0, 7, 0))]);
        let (count, output) = parse(&["--lang=a=b"]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 4, inline(0, 7, 3))]);
        // A flag with '=' is terminal: the key is the sub-token before '='.
        let (count, output) = parse(&["--json=1", "x"]);
        assert_eq!(actions(&output, count), &[terminal(6, 0, 2, 4)]);
    }

    #[test]
    fn missing_values_and_dash_prefixed_next_tokens() {
        // A next token beginning with a single dash is still consumed as the value.
        let (count, output) = parse(&["--lang", "-x"]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 4, pos(1, 2))]);
        // A next token beginning with "--" is not: the option needs a value.
        let (count, output) = parse(&["--lang", "--json"]);
        assert_eq!(actions(&output, count), &[terminal(7, 0, 2, 4)]);
        let (count, output) = parse(&["--lang"]);
        assert_eq!(actions(&output, count), &[terminal(7, 0, 2, 4)]);
        // "-o" at the end needs a value too, with the alias key coordinates.
        let (count, output) = parse(&["-o"]);
        assert_eq!(actions(&output, count), &[terminal(7, 0, -1, 6)]);
    }

    #[test]
    fn duplicates_keep_original_order() {
        let (count, output) = parse(&["--json", "a", "--json", "--lang", "x", "--lang", "y"]);
        assert_eq!(count, 5);
        assert_eq!(
            actions(&output, count),
            &[
                flag(0, 2, 4),
                pos(1, 1),
                flag(2, 2, 4),
                opt(3, 2, 4, pos(4, 1)),
                opt(5, 2, 4, pos(6, 1)),
            ]
        );
    }

    #[test]
    fn searches_every_option_and_flag_in_ordinal_tables() {
        assert!(VALUE_OPTIONS.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(FLAG_OPTIONS.windows(2).all(|pair| pair[0] < pair[1]));
        for key in VALUE_OPTIONS {
            let token = format!("--{key}=value");
            let (count, output) = parse(&[&token]);
            assert_eq!(count, 1, "{token}");
            assert_eq!(output[0].kind, 3, "{token}");
        }
        for key in FLAG_OPTIONS {
            let token = format!("--{key}");
            let (count, output) = parse(&[&token]);
            assert_eq!(count, 1, "{token}");
            assert_eq!(output[0].kind, 2, "{token}");
        }
        let (count, output) = parse(&["--token-estimate-multiplier", "1.4"]);
        assert_eq!(actions(&output, count), &[opt(0, 2, 25, pos(1, 3))]);
    }

    #[test]
    fn accepts_long_command_lines_without_an_inline_buffer_limit() {
        let mut tokens = vec!["input"; 513];
        tokens.extend_from_slice(&["-o", "target"]);
        let (count, output) = parse(&tokens);
        assert_eq!(count, 514);
        assert_eq!(output[512], pos(512, 5));
        assert_eq!(output[513], opt(513, -1, 6, pos(514, 6)));
    }

    #[test]
    fn double_dash_and_degenerate_long_keys() {
        // "--" has an empty key: unknown long option, terminal.
        let (count, output) = parse(&["--"]);
        assert_eq!(actions(&output, count), &[terminal(5, 0, 2, 0)]);
        let (count, output) = parse(&["--=x"]);
        assert_eq!(actions(&output, count), &[terminal(5, 0, 2, 0)]);
        // "--=" keeps an empty key too; the '=' is found at index 2.
        let (count, output) = parse(&["--="]);
        assert_eq!(actions(&output, count), &[terminal(5, 0, 2, 0)]);
    }

    #[test]
    fn unicode_and_surrogates_pass_through_by_range() {
        // A value token with an emoji (surrogate pair) and an unpaired high surrogate.
        let mut value = units("写");
        value.push(0xD83D);
        value.push(0xDE00);
        value.push(0xD800);
        let (count, output) = parse_units(&[&units("--lang"), &value]);
        assert_eq!(count, 1);
        assert_eq!(
            actions(&output, count),
            &[opt(0, 2, 4, pos(1, value.len()))]
        );
        // The value range covers every code unit, surrogates included.
        // "写" (1) + U+1F600 pair (2) + lone U+D800 (1) = 4 code units.
        assert_eq!(output[0].value_len, 4);
        // A positional keeps its raw units too.
        let (count, output) = parse_units(&[&value]);
        assert_eq!(actions(&output, count), &[pos(0, 4)]);
    }

    #[test]
    fn range_and_pointer_validation_returns_minus_one_untouched() {
        let (source, mut ranges) = buffer(&[&units("--json")]);
        let mut output = vec![SENTINEL; 1];
        let run = |source: *const u16,
                   source_len: usize,
                   ranges: *const ArgRange,
                   ranges_len: usize,
                   output: *mut ArgAction,
                   output_len: usize| unsafe {
            dr_cli_arguments(source, source_len, ranges, ranges_len, output, output_len)
        };
        let ok = (source.as_ptr(), source.len(), ranges.as_ptr(), ranges.len());
        assert_eq!(
            run(ok.0, ok.1, ok.2, ok.3, output.as_mut_ptr(), output.len()),
            1
        );
        // Out-of-source ranges: start past the end, length past the end, negative.
        for bad in [
            ArgRange { start: 7, len: 0 },
            ArgRange { start: 5, len: 2 },
            ArgRange { start: -1, len: 2 },
            ArgRange { start: 0, len: -1 },
        ] {
            ranges[0] = bad;
            let mut output = vec![SENTINEL; 1];
            assert_eq!(
                run(
                    ok.0,
                    ok.1,
                    ranges.as_ptr(),
                    ranges.len(),
                    output.as_mut_ptr(),
                    1
                ),
                -1,
                "for {bad:?}"
            );
            assert_eq!(output[0], SENTINEL);
        }
        ranges[0] = ArgRange { start: 0, len: 6 };
        // Null pointers with nonzero lengths, and a too-small output.
        assert_eq!(
            run(ok.0, ok.1, core::ptr::null(), 1, output.as_mut_ptr(), 1),
            -1
        );
        assert_eq!(
            run(ok.0, ok.1, ranges.as_ptr(), 1, core::ptr::null_mut(), 1),
            -1
        );
        assert_eq!(
            run(
                core::ptr::null(),
                3,
                ranges.as_ptr(),
                1,
                output.as_mut_ptr(),
                1
            ),
            -1
        );
        assert_eq!(
            run(ok.0, ok.1, ranges.as_ptr(), 1, output.as_mut_ptr(), 0),
            -1
        );
        // Empty args returns 0; null source is accepted with zero length.
        assert_eq!(
            run(
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                core::ptr::null_mut(),
                0
            ),
            0
        );
        assert_eq!(
            run(
                core::ptr::null(),
                0,
                ranges.as_ptr(),
                1,
                output.as_mut_ptr(),
                1
            ),
            -1
        );
    }

    #[test]
    fn concurrent_calls_do_not_interfere() {
        let threads: Vec<_> = (0..4)
            .map(|slot| {
                std::thread::spawn(move || {
                    for round in 0..200u32 {
                        // "--langN" is in no table: a terminal unknown-long action.
                        let token = format!("--lang{slot}");
                        let (count, output) = parse(&[&token, "value"]);
                        assert_eq!(count, 1, "round {round}");
                        assert_eq!(actions(&output, count), &[terminal(5, 0, 2, 5)]);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("worker thread");
        }
    }
}
