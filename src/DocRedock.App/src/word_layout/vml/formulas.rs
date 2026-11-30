//! Guide values used by local VML shapetypes and freeform paths.

use super::{child, is_off, number, pair, stroke_weight, Coordinates, Xml, PX_PER_POINT, VML};

const MAX_GUIDES: usize = 256;
const ANGLE_SCALE: i64 = 65_536;

pub(super) struct Parameters {
    adjustment: [i32; 8],
    guides: Vec<i32>,
    extent: [f64; 2],
    center: [f64; 2],
    pixels: [f64; 2],
    emus: [f64; 2],
    limo: [f64; 2],
    fill: bool,
    stroke: bool,
    stroke_pixels: f64,
}

impl Parameters {
    pub(super) fn read(
        node: Xml<'_>,
        template: Option<Xml<'_>>,
        size: [f64; 2],
        space: Coordinates,
    ) -> Option<Self> {
        let mut adjustment = [0; 8];
        for source in template.into_iter().chain(std::iter::once(node)) {
            if let Some(values) = source.attribute("adj") {
                if values.len() > 256 {
                    return None;
                }
                for (i, value) in values.split(',').enumerate() {
                    let slot = adjustment.get_mut(i)?;
                    let value = value.trim();
                    if !value.is_empty() {
                        *slot = value.parse().ok()?;
                    }
                }
            }
        }
        let extent = space.extent;
        let center = [
            space.origin[0] + extent[0] / 2.0,
            space.origin[1] + extent[1] / 2.0,
        ];
        let path = child(node, "path").or_else(|| child(template?, "path"));
        let limo = path
            .and_then(|path| path.attribute("limo"))
            .map_or(Some([0.0; 2]), |value| pair(value, |_, n| number(n)))?;
        let enabled = |flag, part| {
            !is_off(node.attribute(flag))
                && !is_off(child(node, part).and_then(|node| node.attribute("on")))
        };
        let mut parameters = Self {
            adjustment,
            guides: Vec::new(),
            extent,
            center,
            pixels: size.map(|value| value * PX_PER_POINT),
            emus: size.map(|value| value * 12_700.0),
            limo,
            fill: enabled("filled", "fill"),
            stroke: enabled("stroked", "stroke"),
            stroke_pixels: stroke_weight(node),
        };
        if let Some(guides) = child(node, "formulas").or_else(|| child(template?, "formulas")) {
            for guide in guides
                .children()
                .filter(|node| node.has_tag_name((VML, "f")))
            {
                if parameters.guides.len() == MAX_GUIDES {
                    return None;
                }
                let value = parameters.formula(guide.attribute("eqn")?)?;
                parameters.guides.push(value);
            }
        }
        Some(parameters)
    }

    pub(super) fn value(&self, value: &str) -> Option<i32> {
        if let Some(index) = value.strip_prefix('@') {
            return self.guides.get(index.parse::<usize>().ok()?).copied();
        }
        if let Some(index) = value.strip_prefix('#') {
            return self.adjustment.get(index.parse::<usize>().ok()?).copied();
        }
        let value = match value {
            "width" => self.extent[0],
            "height" => self.extent[1],
            "xcenter" => self.center[0],
            "ycenter" => self.center[1],
            "xlimo" => self.limo[0],
            "ylimo" => self.limo[1],
            "pixelwidth" => self.pixels[0],
            "pixelheight" => self.pixels[1],
            "pixellinewidth" => self.stroke_pixels,
            "emuwidth" => self.emus[0],
            "emuheight" => self.emus[1],
            "emuwidth2" => self.emus[0] / 2.0,
            "emuheight2" => self.emus[1] / 2.0,
            "hasfill" => return Some(i32::from(self.fill)),
            "hasstroke" => return Some(i32::from(self.stroke)),
            _ => return value.parse().ok(),
        };
        bounded(value.floor())
    }

    fn formula(&self, expression: &str) -> Option<i32> {
        if expression.len() > 256 {
            return None;
        }
        let mut tokens = expression.split_ascii_whitespace();
        let operation = tokens.next()?;
        let mut args = [0i64; 3];
        let mut count = 0;
        for value in tokens {
            *args.get_mut(count)? = i64::from(self.value(value)?);
            count += 1;
        }
        let [a, b, c] = args;
        let integral = match (operation, count) {
            ("val", 1) => a,
            ("sum", 3) => a + b - c,
            ("mid", 2) => (a + b) / 2,
            ("abs", 1) => a.abs(),
            ("min", 2) => a.min(b),
            ("max", 2) => a.max(b),
            ("if", 3) => {
                if a > 0 {
                    b
                } else {
                    c
                }
            }
            ("sumangle", 3) => a + (b - c) * ANGLE_SCALE,
            ("prod" | "product", 3) if c != 0 => {
                let n = i128::from(a) * i128::from(b) * i128::from(c.signum());
                let d = i128::from(c.abs());
                return ((2 * n + d).div_euclid(2 * d)).try_into().ok();
            }
            _ => {
                let (x, y, z) = (a as f64, b as f64, c as f64);
                let angle = (y / ANGLE_SCALE as f64).to_radians();
                let result = match (operation, count) {
                    ("mod", 3) => x.hypot(y).hypot(z),
                    ("atan2", 2) => y.atan2(x).to_degrees() * ANGLE_SCALE as f64,
                    ("sin", 2) => x * angle.sin(),
                    ("cos", 2) => x * angle.cos(),
                    ("tan", 2) => x * angle.tan(),
                    ("cosatan2", 3) => x * z.atan2(y).cos(),
                    ("sinatan2", 3) => x * z.atan2(y).sin(),
                    ("sqrt", 1) => x.sqrt(),
                    ("ellipse", 3) if b != 0 => z * (1.0 - (x / y).powi(2)).sqrt(),
                    _ => return None,
                };
                let nearest = result.round();
                return bounded(if (result - nearest).abs() < 1e-10 {
                    nearest
                } else {
                    result.floor()
                });
            }
        };
        integral.try_into().ok()
    }
}

fn bounded(value: f64) -> Option<i32> {
    (f64::from(i32::MIN)..=f64::from(i32::MAX))
        .contains(&value)
        .then_some(value as i32)
}
