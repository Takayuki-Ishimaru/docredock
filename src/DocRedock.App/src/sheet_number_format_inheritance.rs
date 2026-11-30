//! Resolves inherited number formats for workbooks that mask cell values.
//!
//! Inputs are already parsed by the caller: `direct` is the `numFmtId` of the
//! cell's own `xf` (`None` when the attribute is absent, which means the
//! default id 0), `application` is the tri-state `applyNumberFormat` flag, and
//! `base` is the `numFmtId` of the active `cellStyleXf` named by an explicit
//! `xfId` (`None` when there is no base style or the reference is disabled).
//! `masks_value` reports whether a format id can hide or replace cell values.

/// Returns the number format id to use, or `None` when the combination of a
/// base style format and a differing cell format is inconsistent, or when an
/// explicitly disabled application flag rejects a concealing format.
pub(super) fn resolve(
    direct: Option<u32>,
    application: Option<bool>,
    base: Option<u32>,
    masks_value: impl Fn(u32) -> bool,
) -> Option<u32> {
    // An explicit applyNumberFormat="1" makes the cell's own format (default
    // id 0 when absent) win over any base style format.
    if application == Some(true) {
        return Some(direct.unwrap_or(0));
    }
    match (base, direct) {
        // No own format: inherit the base style's format.
        (Some(b), None) => Some(b),
        // Identical ids agree, so the base value is kept as-is.
        (Some(b), Some(d)) if d == b => Some(b),
        // An override that disagrees with the base requires applyNumberFormat.
        // Preserve the stored cell format when neither choice conceals values.
        (Some(b), Some(d)) => (!masks_value(b) && !masks_value(d)).then_some(d),
        // No base style: the cell's own format (default id 0) is used, except
        // that an explicit applyNumberFormat="0" rejects a concealing format.
        // An absent flag places no restriction on a concealing format.
        (None, d) => {
            let id = d.unwrap_or(0);
            (application != Some(false) || !masks_value(id)).then_some(id)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve;

    /// Format ids whose code can hide or replace the underlying value.
    const MASKED: &[u32] = &[49, 200];

    fn masks_value(id: u32) -> bool {
        MASKED.contains(&id)
    }

    #[test]
    fn number_format_inherits_base_when_direct_absent() {
        assert_eq!(resolve(None, None, Some(8), masks_value), Some(8));
        assert_eq!(resolve(None, Some(false), Some(8), masks_value), Some(8));
        // A concealing base is still inherited: the cell asked for no format.
        assert_eq!(resolve(None, None, Some(49), masks_value), Some(49));
    }

    #[test]
    fn number_format_keeps_base_when_direct_matches() {
        assert_eq!(resolve(Some(8), None, Some(8), masks_value), Some(8));
        assert_eq!(resolve(Some(49), None, Some(49), masks_value), Some(49));
        assert_eq!(resolve(Some(0), Some(false), Some(0), masks_value), Some(0));
    }

    #[test]
    fn number_format_explicit_true_overrides_base_in_both_directions() {
        // True with no direct format falls back to the default id 0 instead of
        // inheriting the base style.
        assert_eq!(resolve(None, Some(true), Some(8), masks_value), Some(0));
        // True with a differing direct format keeps the cell's own id.
        assert_eq!(resolve(Some(9), Some(true), Some(8), masks_value), Some(9));
        // A concealing direct format is still honoured under true.
        assert_eq!(
            resolve(Some(49), Some(true), Some(8), masks_value),
            Some(49)
        );
        // And a concealing base cannot veto the explicit true.
        assert_eq!(resolve(Some(9), Some(true), Some(49), masks_value), Some(9));
    }

    #[test]
    fn number_format_rejects_contradictory_masked_overrides() {
        // Base conceals, cell does not.
        assert_eq!(resolve(Some(9), None, Some(49), masks_value), None);
        assert_eq!(resolve(Some(9), Some(false), Some(49), masks_value), None);
        // Cell conceals, base does not.
        assert_eq!(resolve(Some(49), None, Some(8), masks_value), None);
        assert_eq!(resolve(Some(49), Some(false), Some(8), masks_value), None);
        // Both conceal differing ids.
        assert_eq!(resolve(Some(200), None, Some(49), masks_value), None);
    }

    #[test]
    fn number_format_without_base_or_flag_uses_direct_or_default() {
        assert_eq!(resolve(Some(9), None, None, masks_value), Some(9));
        assert_eq!(resolve(None, None, None, masks_value), Some(0));
        assert_eq!(resolve(Some(9), Some(true), None, masks_value), Some(9));
        assert_eq!(resolve(None, Some(true), None, masks_value), Some(0));
    }

    #[test]
    fn number_format_allows_masked_direct_without_base_when_flag_absent() {
        assert_eq!(resolve(Some(49), None, None, masks_value), Some(49));
        assert_eq!(resolve(Some(200), None, None, masks_value), Some(200));
    }

    #[test]
    fn number_format_explicit_disabled_rejects_masked_direct_without_base() {
        assert_eq!(resolve(Some(49), Some(false), None, masks_value), None);
        assert_eq!(resolve(None, Some(false), None, masks_value), Some(0));
        assert_eq!(resolve(Some(9), Some(false), None, masks_value), Some(9));
    }

    #[test]
    fn number_format_retains_ordinary_differing_direct() {
        assert_eq!(resolve(Some(9), None, Some(8), masks_value), Some(9));
        assert_eq!(resolve(Some(9), Some(false), Some(8), masks_value), Some(9));
    }
}
