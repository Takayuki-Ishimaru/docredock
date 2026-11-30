use core::mem::size_of;

fn matches_ascii(units: &[u16], value: &[u8]) -> bool {
    units.len() == value.len()
        && units
            .iter()
            .zip(value)
            .all(|(&unit, &byte)| unit == u16::from(byte))
}

unsafe fn utf16_or_empty<'a>(input: *const u16, len: usize) -> &'a [u16] {
    if len == 0 || input.is_null() || len > isize::MAX as usize / size_of::<u16>() {
        &[]
    } else {
        // SAFETY: The caller supplies a readable, aligned, initialized slice.
        unsafe { core::slice::from_raw_parts(input, len) }
    }
}

/// Classifies a JSON-RPC object once the host has parsed its field types.
/// The id state is 0 absent, 1 string or number, and 2 invalid.
///
/// # Safety
///
/// Nonempty input must be readable, aligned, initialized UTF-16.
#[no_mangle]
pub unsafe extern "C" fn dr_mcp_envelope(
    version: *const u16,
    len: usize,
    id_state: u32,
    method_is_string: u32,
    has_response: u32,
) -> u32 {
    // SAFETY: The ABI contract covers this read.
    let version = unsafe { utf16_or_empty(version, len) };
    if !matches_ascii(version, b"2.0") {
        1 // Invalid protocol.
    } else if id_state > 1 {
        2 // Invalid identifier.
    } else if method_is_string == 0 {
        if has_response != 0 {
            0
        } else {
            3
        }
    } else if id_state == 0 {
        0 // Notification.
    } else {
        4 // Dispatch.
    }
}

/// # Safety
///
/// Nonempty input must be readable, aligned, initialized UTF-16.
#[no_mangle]
pub unsafe extern "C" fn dr_mcp_method(method: *const u16, len: usize) -> u32 {
    // SAFETY: The ABI contract covers this read.
    let method = unsafe { utf16_or_empty(method, len) };
    [
        b"initialize".as_slice(),
        b"ping",
        b"tools/list",
        b"tools/call",
    ]
    .iter()
    .position(|name| matches_ascii(method, name))
    .map_or(0, |index| index as u32 + 1)
}

/// # Safety
///
/// Both nonempty inputs must be readable, aligned, initialized UTF-16.
#[no_mangle]
pub unsafe extern "C" fn dr_mcp_protocol_supported(
    requested: *const u16,
    requested_len: usize,
    latest: *const u16,
    latest_len: usize,
) -> u32 {
    // SAFETY: The ABI contract covers both reads.
    let (requested, latest) = unsafe {
        (
            utf16_or_empty(requested, requested_len),
            utf16_or_empty(latest, latest_len),
        )
    };
    u32::from(
        !requested.is_empty()
            && (requested == latest
                || matches_ascii(requested, b"2025-03-26")
                || matches_ascii(requested, b"2024-11-05")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ptr::null;

    #[test]
    fn envelope_preserves_error_order_and_ignores_notifications_and_responses() {
        let version = [0x32, 0x2e, 0x30];
        let classify = |id, method, response| unsafe {
            dr_mcp_envelope(version.as_ptr(), version.len(), id, method, response)
        };
        assert_eq!(unsafe { dr_mcp_envelope(null(), 0, 2, 0, 1) }, 1);
        assert_eq!(classify(2, 0, 1), 2);
        assert_eq!(classify(1, 0, 0), 3);
        assert_eq!(classify(0, 0, 0), 3);
        assert_eq!(classify(1, 0, 1), 0);
        assert_eq!(classify(0, 1, 0), 0);
        assert_eq!(classify(1, 1, 1), 4);
    }

    #[test]
    fn methods_match_exactly() {
        for (text, expected) in [
            ("initialize", 1),
            ("ping", 2),
            ("tools/list", 3),
            ("tools/call", 4),
            ("tools/CALL", 0),
            ("pıng", 0),
            ("", 0),
        ] {
            let units: Vec<_> = text.encode_utf16().collect();
            assert_eq!(
                unsafe { dr_mcp_method(units.as_ptr(), units.len()) },
                expected
            );
        }
    }

    #[test]
    fn protocol_negotiation_accepts_the_latest_and_both_older_versions() {
        let latest: Vec<_> = "2025-06-18".encode_utf16().collect();
        for (text, expected) in [
            ("2025-06-18", 1),
            ("2025-03-26", 1),
            ("2024-11-05", 1),
            ("future", 0),
            ("", 0),
        ] {
            let units: Vec<_> = text.encode_utf16().collect();
            assert_eq!(
                unsafe {
                    dr_mcp_protocol_supported(
                        units.as_ptr(),
                        units.len(),
                        latest.as_ptr(),
                        latest.len(),
                    )
                },
                expected
            );
        }
    }
}
