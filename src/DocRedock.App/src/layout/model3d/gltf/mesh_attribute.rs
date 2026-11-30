#[derive(Clone, Copy, Debug)]
pub(super) enum MeshAttribute {
    Position,
    Normal,
    Tangent,
    TexCoord,
    Color,
}

pub(super) fn valid(
    semantic: MeshAttribute,
    delta: bool,
    quantized: bool,
    component: u32,
    normalized: bool,
) -> bool {
    use MeshAttribute::*;

    if component == 5126 {
        return !normalized;
    }
    if !matches!(component, 5120..=5123) {
        return false;
    }
    let signed = matches!(component, 5120 | 5122);
    match (semantic, delta) {
        (Position, false) => quantized,
        (Position, true) => quantized && signed,
        (Normal | Tangent, _) => quantized && signed && normalized,
        (TexCoord, false) => quantized || !signed && normalized,
        (TexCoord, true) => normalized || quantized && signed,
        (Color, false) => !signed && normalized,
        (Color, true) => normalized,
    }
}

#[cfg(test)]
mod tests {
    use super::{valid, MeshAttribute::*};

    #[test]
    fn attribute_components_follow_core_and_quantization_tables() {
        // Each pair of bits is one component type, starting with signed byte.
        // The low bit is unnormalized and the high bit is normalized.
        for (semantic, expected) in [
            (Position, [0x00, 0x00, 0xff, 0x33]),
            (Normal, [0x00, 0x00, 0x22, 0x22]),
            (Tangent, [0x00, 0x00, 0x22, 0x22]),
            (TexCoord, [0x88, 0xaa, 0xff, 0xbb]),
            (Color, [0x88, 0xaa, 0x88, 0xaa]),
        ] {
            for ((quantized, delta), mask) in
                [(false, false), (false, true), (true, false), (true, true)]
                    .into_iter()
                    .zip(expected)
            {
                for component in 5120..=5123 {
                    for normalized in [false, true] {
                        let bit = 2 * (component - 5120) + u32::from(normalized);
                        assert_eq!(
                            valid(semantic, delta, quantized, component, normalized),
                            mask & (1 << bit) != 0,
                            "{semantic:?} delta={delta} quantized={quantized} component={component} normalized={normalized}"
                        );
                    }
                }
                assert!(valid(semantic, delta, quantized, 5126, false));
                assert!(!valid(semantic, delta, quantized, 5126, true));
                for unsupported in [5124, 5125, 5130] {
                    assert!(!valid(semantic, delta, quantized, unsupported, false));
                    assert!(!valid(semantic, delta, quantized, unsupported, true));
                }
            }
        }
    }
}
