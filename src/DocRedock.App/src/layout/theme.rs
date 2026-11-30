use std::collections::HashMap;

use roxmltree::Document;

use super::{child, drawing, is_element, Paint, Xml, DRAWING_NS, PRESENTATION_NS};
use crate::model::BoxError;

const SLOTS: &[&str] = &[
    "dk1", "lt1", "dk2", "lt2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    "hlink", "folHlink",
];
const DEFAULT_COLORS: &[&str] = &[
    "000000", "FFFFFF", "44546A", "E7E6E6", "4472C4", "ED7D31", "A5A5A5", "FFC000", "5B9BD5",
    "70AD47", "0563C1", "954F72",
];
const COLOR_ROLES: &[(&str, &str)] = &[
    ("bg1", "lt1"),
    ("tx1", "dk1"),
    ("bg2", "lt2"),
    ("tx2", "dk2"),
    ("accent1", "accent1"),
    ("accent2", "accent2"),
    ("accent3", "accent3"),
    ("accent4", "accent4"),
    ("accent5", "accent5"),
    ("accent6", "accent6"),
    ("hlink", "hlink"),
    ("folHlink", "folHlink"),
];

#[derive(Default)]
struct Fonts {
    latin: Option<String>,
    east_asian: Option<String>,
    complex: Option<String>,
    scripts: HashMap<String, String>,
}

#[derive(Default)]
pub(crate) struct WordThemeFonts {
    major: Fonts,
    minor: Fonts,
}

impl WordThemeFonts {
    pub(crate) fn read(root: Xml<'_, '_>) -> Result<Self, BoxError> {
        if !is_element(root, DRAWING_NS, "theme") {
            return Err("The selected Word part is not a DrawingML theme.".into());
        }
        let elements =
            drawing(root, "themeElements").ok_or("The Word theme has no theme elements.")?;
        let Some(scheme) = drawing(elements, "fontScheme") else {
            return Ok(Self::default());
        };
        Ok(Self {
            major: drawing(scheme, "majorFont").map_or_else(Fonts::default, read_fonts),
            minor: drawing(scheme, "minorFont").map_or_else(Fonts::default, read_fonts),
        })
    }

    pub(crate) fn get(&self, major: bool, slot: &str, script: &str) -> Option<&str> {
        let fonts = if major { &self.major } else { &self.minor };
        match slot {
            "Ascii" | "HAnsi" => fonts
                .scripts
                .get(script)
                .or(fonts.latin.as_ref())
                .map(String::as_str),
            "EastAsia" => fonts
                .scripts
                .get(script)
                .or(fonts.east_asian.as_ref())
                .map(String::as_str),
            "Bidi" => fonts
                .scripts
                .get(script)
                .or(fonts.complex.as_ref())
                .map(String::as_str),
            _ => None,
        }
    }
}

pub(super) struct Theme {
    colors: Vec<[f64; 3]>,
    roles: Vec<usize>,
    major: Fonts,
    minor: Fonts,
}

#[derive(Clone, Copy, Default)]
pub(super) struct StyleMatrix<'a, 'input>(Option<Xml<'a, 'input>>);

impl<'a, 'input> StyleMatrix<'a, 'input> {
    fn entry(self, list: &str, index: usize) -> Result<Option<Xml<'a, 'input>>, ()> {
        if index == 0 {
            return Ok(None);
        }
        self.0
            .and_then(|scheme| drawing(scheme, list))
            .and_then(|list| {
                list.children()
                    .filter(|node| {
                        node.tag_name()
                            .namespace()
                            .is_some_and(|ns| DRAWING_NS.contains(&ns))
                    })
                    .nth(index - 1)
            })
            .map(Some)
            .ok_or(())
    }

    pub(super) fn fill(self, reference: Xml<'_, '_>) -> Result<Option<Xml<'a, 'input>>, ()> {
        match style_index(reference)? {
            1000 => Ok(None),
            index @ 1001.. => self.entry("bgFillStyleLst", index - 1000),
            index => self.entry("fillStyleLst", index),
        }
    }

    pub(super) fn line(self, reference: Xml<'_, '_>) -> Result<Option<Xml<'a, 'input>>, ()> {
        self.entry("lnStyleLst", style_index(reference)?)
    }

    pub(super) fn effect(self, reference: Xml<'_, '_>) -> Result<Option<Xml<'a, 'input>>, ()> {
        self.entry("effectStyleLst", style_index(reference)?)
    }
}

fn style_index(reference: Xml<'_, '_>) -> Result<usize, ()> {
    reference
        .attribute("idx")
        .and_then(|value| value.parse().ok())
        .ok_or(())
}

#[derive(Clone, Copy)]
pub(super) struct Color {
    channels: [f64; 3],
    alpha: f64,
}

impl Color {
    pub(super) fn paint(self) -> Paint {
        let [r, g, b] = self
            .channels
            .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        Paint::Solid {
            rgb: format!("{r:02X}{g:02X}{b:02X}"),
            alpha: self.alpha,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            colors: DEFAULT_COLORS
                .iter()
                .map(|value| rgb(value).unwrap())
                .collect(),
            roles: COLOR_ROLES
                .iter()
                .map(|(_, value)| slot(value).unwrap())
                .collect(),
            major: Fonts::default(),
            minor: Fonts::default(),
        }
    }
}

impl Theme {
    pub(super) fn load<'a, 'input>(
        themes: &'a [Document<'input>],
        master: Option<Xml<'_, '_>>,
        layout: Option<Xml<'_, '_>>,
        slide: Xml<'_, '_>,
    ) -> Result<(Self, StyleMatrix<'a, 'input>), BoxError> {
        let mut theme_model = Self::default();
        let mut matrix = StyleMatrix::default();
        for doc in themes {
            let root = doc.root_element();
            let elements = if is_element(root, DRAWING_NS, "theme") {
                drawing(root, "themeElements").ok_or("The theme has no theme elements.")?
            } else if is_element(root, DRAWING_NS, "themeOverride") {
                root
            } else {
                return Err("The selected part is not a DrawingML theme.".into());
            };
            if let Some(scheme) = drawing(elements, "clrScheme") {
                for (index, name) in SLOTS.iter().enumerate() {
                    if let Some(value) = drawing(scheme, name)
                        .and_then(|entry| entry.children().find_map(literal_color))
                    {
                        theme_model.colors[index] = value;
                    }
                }
            }
            if let Some(fonts) = drawing(elements, "fontScheme") {
                if let Some(major) = drawing(fonts, "majorFont") {
                    theme_model.major = read_fonts(major);
                }
                if let Some(minor) = drawing(fonts, "minorFont") {
                    theme_model.minor = read_fonts(minor);
                }
            }
            if let Some(scheme) = drawing(elements, "fmtScheme") {
                matrix = StyleMatrix(Some(scheme));
            }
        }
        if let Some(map) = master.and_then(|node| child(node, PRESENTATION_NS, "clrMap")) {
            apply_roles(&mut theme_model.roles, map);
        }
        let master_roles = theme_model.roles.clone();
        for node in layout.into_iter().chain([slide]) {
            if let Some(override_) = child(node, PRESENTATION_NS, "clrMapOvr") {
                if drawing(override_, "masterClrMapping").is_some() {
                    theme_model.roles.clone_from(&master_roles);
                } else if let Some(map) = drawing(override_, "overrideClrMapping") {
                    apply_roles(&mut theme_model.roles, map);
                }
            }
        }
        Ok((theme_model, matrix))
    }

    pub(super) fn color(&self, node: Xml<'_, '_>) -> Option<Paint> {
        self.color_with_placeholder(
            node,
            Some(Color {
                channels: self.colors[slot("accent1")?],
                alpha: 1.0,
            }),
        )
        .map(Color::paint)
    }

    pub(super) fn placeholder(&self, reference: Xml<'_, '_>) -> Option<Color> {
        reference
            .children()
            .find_map(|node| self.color_with_placeholder(node, None))
    }

    pub(super) fn color_with_placeholder(
        &self,
        node: Xml<'_, '_>,
        placeholder: Option<Color>,
    ) -> Option<Color> {
        if !node
            .tag_name()
            .namespace()
            .is_some_and(|ns| DRAWING_NS.contains(&ns))
        {
            return None;
        }
        let mut alpha = 1.0;
        let mut channels = match node.tag_name().name() {
            "schemeClr" => {
                let value = node.attribute("val")?;
                if value == "phClr" {
                    let placeholder = placeholder?;
                    alpha = placeholder.alpha;
                    placeholder.channels
                } else if let Some(index) = COLOR_ROLES.iter().position(|(name, _)| *name == value)
                {
                    self.colors[self.roles[index]]
                } else {
                    self.colors[slot(value)?]
                }
            }
            _ => literal_color(node)?,
        };
        for modifier in node.children().filter(|node| node.is_element()) {
            if !modifier
                .tag_name()
                .namespace()
                .is_some_and(|ns| DRAWING_NS.contains(&ns))
            {
                continue;
            }
            let value = modifier
                .attribute("val")
                .and_then(percentage)
                .unwrap_or_default();
            match modifier.tag_name().name() {
                "alpha" => alpha = value,
                "alphaMod" => alpha *= value,
                "alphaOff" => alpha += value,
                "shade" => channels = channels.map(|channel| (channel * value).clamp(0.0, 1.0)),
                "tint" => {
                    channels =
                        channels.map(|channel| (channel * value + 1.0 - value).clamp(0.0, 1.0))
                }
                "lumMod" | "lumOff" | "lum" | "satMod" | "satOff" | "sat" => {
                    let (hue, sat, lum) = to_hsl(channels);
                    let (sat, lum) = match modifier.tag_name().name() {
                        "lumMod" => (sat, lum * value),
                        "lumOff" => (sat, lum + value),
                        "lum" => (sat, value),
                        "satMod" => (sat * value, lum),
                        "satOff" => (sat + value, lum),
                        _ => (value, lum),
                    };
                    channels = from_hsl(hue, sat.clamp(0.0, 1.0), lum.clamp(0.0, 1.0));
                }
                _ => (),
            }
            alpha = alpha.clamp(0.0, 1.0);
        }
        Some(Color { channels, alpha })
    }

    pub(super) fn solid_at(&self, node: Xml<'_, '_>) -> Option<Paint> {
        drawing(node, "solidFill")?
            .children()
            .find_map(|child| self.color(child))
    }

    pub(super) fn accent(&self, index: usize) -> Paint {
        let [r, g, b] = self.colors[4 + index % 6].map(|v| (v * 255.0).round() as u8);
        Paint::solid(&format!("{r:02X}{g:02X}{b:02X}"))
    }

    pub(super) fn font(
        &self,
        typeface: Option<&str>,
        major: bool,
        script: &str,
        language: Option<&str>,
    ) -> Option<String> {
        let (font, script) = match typeface {
            Some(value) if !value.starts_with('+') => return valid_font(value),
            Some(value) => {
                let (prefix, suffix) = value.split_once('-')?;
                let font = match prefix {
                    "+mj" => &self.major,
                    "+mn" => &self.minor,
                    _ => return None,
                };
                (font, suffix)
            }
            None => (if major { &self.major } else { &self.minor }, script),
        };
        let chosen = match script {
            "ea" => font.east_asian.as_ref().or_else(|| {
                let script = match language.and_then(|lang| lang.split('-').next()) {
                    Some("zh")
                        if language.is_some_and(|lang| {
                            lang.contains("TW") || lang.contains("HK") || lang.contains("Hant")
                        }) =>
                    {
                        "Hant"
                    }
                    Some("zh") => "Hans",
                    Some("ko") => "Hang",
                    _ => "Jpan",
                };
                font.scripts.get(script)
            }),
            "cs" => font.complex.as_ref().or_else(|| {
                let script = match language.and_then(|lang| lang.split('-').next()) {
                    Some("he") => "Hebr",
                    Some("hi" | "mr") => "Deva",
                    Some("th") => "Thai",
                    _ => "Arab",
                };
                font.scripts.get(script)
            }),
            "lt" => font.latin.as_ref(),
            _ => None,
        };
        chosen.cloned()
    }
}

fn apply_roles(roles: &mut [usize], map: Xml<'_, '_>) {
    for (index, (name, _)) in COLOR_ROLES.iter().enumerate() {
        if let Some(target) = map.attribute(*name).and_then(slot) {
            roles[index] = target;
        }
    }
}

fn slot(name: &str) -> Option<usize> {
    SLOTS.iter().position(|candidate| *candidate == name)
}

fn read_fonts(node: Xml<'_, '_>) -> Fonts {
    let read = |kind| {
        drawing(node, kind)
            .and_then(|node| node.attribute("typeface"))
            .and_then(valid_font)
    };
    let scripts = node
        .children()
        .filter(|&item| is_element(item, DRAWING_NS, "font"))
        .filter_map(|item| {
            Some((
                item.attribute("script")?.to_owned(),
                valid_font(item.attribute("typeface")?)?,
            ))
        })
        .collect();
    Fonts {
        latin: read("latin"),
        east_asian: read("ea"),
        complex: read("cs"),
        scripts,
    }
}

fn valid_font(value: &str) -> Option<String> {
    (!value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

fn literal_color(node: Xml<'_, '_>) -> Option<[f64; 3]> {
    if !node
        .tag_name()
        .namespace()
        .is_some_and(|ns| DRAWING_NS.contains(&ns))
    {
        return None;
    }
    match node.tag_name().name() {
        "srgbClr" => rgb(node.attribute("val")?),
        "sysClr" => rgb(node.attribute("lastClr")?),
        "scrgbClr" => {
            let channel = |attr| {
                let v = percentage(node.attribute(attr)?)?.clamp(0.0, 1.0);
                Some(if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1.0 / 2.4) - 0.055
                })
            };
            Some([channel("r")?, channel("g")?, channel("b")?])
        }
        "hslClr" => {
            let hue = node.attribute("hue")?.parse::<f64>().ok()?;
            let sat = percentage(node.attribute("sat")?)?.clamp(0.0, 1.0);
            let lum = percentage(node.attribute("lum")?)?.clamp(0.0, 1.0);
            hue.is_finite()
                .then(|| from_hsl((hue / 21_600_000.0).rem_euclid(1.0), sat, lum))
        }
        _ => None,
    }
}

pub(super) fn percentage(value: &str) -> Option<f64> {
    let (number, scale) = value
        .strip_suffix('%')
        .map_or((value, 100_000.0), |number| (number, 100.0));
    let value = number.parse::<f64>().ok()? / scale;
    value.is_finite().then_some(value)
}

fn rgb(value: &str) -> Option<[f64; 3]> {
    if value.len() != 6 || !value.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let channel =
        |index| f64::from(u8::from_str_radix(&value[index..index + 2], 16).unwrap()) / 255.0;
    Some([channel(0), channel(2), channel(4)])
}

fn to_hsl([r, g, b]: [f64; 3]) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lum = (max + min) / 2.0;
    let delta = max - min;
    if delta <= f64::EPSILON {
        return (0.0, 0.0, lum);
    }
    let sat = delta / (1.0 - (2.0 * lum - 1.0).abs());
    let hue = if max == r {
        (g - b) / delta
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    ((hue / 6.0).rem_euclid(1.0), sat, lum)
}

fn from_hsl(hue: f64, sat: f64, lum: f64) -> [f64; 3] {
    let color = (1.0 - (2.0 * lum - 1.0).abs()) * sat;
    let hue = hue * 6.0;
    let x = color * (1.0 - (hue.rem_euclid(2.0) - 1.0).abs());
    let rgb = match hue.floor() as u8 {
        0 => [color, x, 0.0],
        1 => [x, color, 0.0],
        2 => [0.0, color, x],
        3 => [0.0, x, color],
        4 => [x, 0.0, color],
        _ => [color, 0.0, x],
    };
    rgb.map(|channel| (channel + lum - color / 2.0).clamp(0.0, 1.0))
}
