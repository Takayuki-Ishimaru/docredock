//! Bounded translation of numeric VML path commands to inert SVG geometry.

use std::fmt::Write as _;

use super::{formulas::Parameters, number, Coordinates, Xml, MAX_POINTS, PX_PER_POINT};
use crate::model::BoxError;

const MAX_PATH_BYTES: usize = 64 * 1024;
const MAX_PATH_COORDINATES: usize = 4096;

pub(super) fn write(
    out: &mut String,
    node: Xml<'_>,
    template: Option<Xml<'_>>,
    size: [f64; 2],
    path: &str,
    appearance: &str,
) -> Result<bool, BoxError> {
    let Some(converted) = geometry(node, template, size, path) else {
        return Ok(false);
    };
    write!(out, r#"<path d="{converted}" {appearance}/>"#)?;
    Ok(true)
}

pub(super) fn geometry(
    node: Xml<'_>,
    template: Option<Xml<'_>>,
    size: [f64; 2],
    path: &str,
) -> Option<String> {
    let space = Coordinates::for_shape(node, template, size)?;
    let parameters = if path.contains(['@', '#']) {
        Some(Parameters::read(node, template, size, space)?)
    } else {
        None
    };
    convert(path, space, parameters.as_ref())
}

fn convert(path: &str, space: Coordinates, parameters: Option<&Parameters>) -> Option<String> {
    if path.len() > MAX_PATH_BYTES || !path.is_ascii() {
        return None;
    }
    let mut path = path.trim();
    let mut svg = String::new();
    let mut points_total = 0;
    let mut started = false;
    while !path.is_empty() {
        let (command, arity, relative) = match path.as_bytes()[0] {
            b'm' => ('M', 2, false),
            b't' => ('m', 2, true),
            b'l' => ('L', 2, false),
            b'r' => ('l', 2, true),
            b'c' => ('C', 6, false),
            b'v' => ('c', 6, true),
            b'q' if path.starts_with("qb") => ('Q', 4, false),
            b'x' if started => {
                path = path[1..].trim_start();
                svg.push('Z');
                continue;
            }
            b'e' if started && path[1..].trim().is_empty() => break,
            _ => return None,
        };
        if !started && command != 'M' {
            return None;
        }
        path = path[if command == 'Q' { 2 } else { 1 }..].trim_start();
        let boundary = path
            .bytes()
            .position(|byte| byte.is_ascii_alphabetic())
            .unwrap_or(path.len());
        let tail = &path[..boundary];
        // Comma-separated omitted coordinates have the VML default of zero.
        let mut count = 0;
        svg.push(command);
        for run in tail.split(',') {
            let values = run.split_ascii_whitespace();
            let empty = values.clone().next().is_none();
            for mut value in values.chain(empty.then_some("0")) {
                while !value.is_empty() {
                    let end = value[1..].find(['@', '#']).map_or(value.len(), |i| i + 1);
                    let token = &value[..end];
                    let input = if token.starts_with(['@', '#']) {
                        f64::from(parameters?.value(token)?)
                    } else {
                        number(token)?
                    };
                    let i = count % 2;
                    let scaled = input * space.scale[i];
                    let coordinate = if relative {
                        scaled
                    } else {
                        scaled - space.origin[i] * space.scale[i]
                    };
                    if !coordinate.is_finite()
                        || coordinate.abs() > MAX_POINTS
                        || points_total == MAX_PATH_COORDINATES
                    {
                        return None;
                    }
                    write!(svg, "{:.4} ", coordinate * PX_PER_POINT).ok()?;
                    count += 1;
                    points_total += 1;
                    value = &value[end..];
                }
            }
        }
        if count == 0 || count % arity != 0 || (matches!(command, 'M' | 'm') && count != 2) {
            return None;
        }
        path = path[boundary..].trim_start();
        started = true;
    }
    started.then_some(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_numeric_freeform_commands_and_rejects_unresolved_formulas() {
        let space = Coordinates {
            scale: [2.0, 1.0],
            origin: [0.0, 0.0],
            extent: [0.0, 0.0],
        };
        assert_eq!(
            convert("m,0l10,0 10,5xe", space, None).as_deref(),
            Some("M0.0000 0.0000 L26.6667 0.0000 26.6667 6.6667 Z")
        );
        assert!(convert("m0,0c1,2,3,4,5,6e", space, None)
            .unwrap()
            .contains('C'));
        for path in ["m0,0l@0,20e", "l0,0m0,0e", "m0,0l0e", "m0,0ex"] {
            assert!(convert(path, space, None).is_none(), "{path}");
        }
    }
}
