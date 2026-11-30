use std::ops::Range;

use super::text_metrics::{Cluster, MeasuredText, Slot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CharacterGrid {
    Spacing(i32),
    Slots(u32),
}

impl CharacterGrid {
    pub(super) fn read(kind: Option<&str>, raw: Option<&str>, normal: u32) -> Option<Self> {
        // The signed difference from Normal's character pitch is in 1/4096 pt.
        let delta = i64::from(raw.unwrap_or("0").parse::<i32>().ok()?) * 20;
        let delta = if delta >= 0 {
            delta + 2048
        } else {
            delta - 2048
        } / 4096;
        match kind {
            Some("linesAndChars") if (-31680..=31680).contains(&delta) => {
                Some(Self::Spacing(delta as i32))
            }
            Some("snapToChars") => {
                let pitch = i64::from(normal) + delta;
                (1..=31680)
                    .contains(&pitch)
                    .then_some(Self::Slots(pitch as u32))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GridClass {
    Natural,
    EastAsia,
    Latin,
    Complex,
}

impl GridClass {
    pub(super) fn read(slot: Slot, snap: bool) -> Self {
        if !snap {
            return Self::Natural;
        }
        match slot {
            Slot::EastAsia => Self::EastAsia,
            Slot::Complex => Self::Complex,
            Slot::Ascii | Slot::HighAnsi => Self::Latin,
        }
    }

    pub(super) fn alignment(self) -> &'static str {
        if self == Self::Complex {
            "left"
        } else {
            "center"
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct GridCursor {
    class: GridClass,
    natural: u32,
}

impl Default for GridCursor {
    fn default() -> Self {
        Self {
            class: GridClass::Natural,
            natural: 0,
        }
    }
}

impl GridCursor {
    pub(super) fn advance(&mut self, class: GridClass, width: u32, pitch: u32) -> u32 {
        if self.class != class {
            self.class = class;
            self.natural = 0;
        }
        match class {
            GridClass::Natural => width,
            GridClass::EastAsia => {
                if width == 0 {
                    0
                } else {
                    pitch
                }
            }
            GridClass::Latin | GridClass::Complex => {
                let old = self.natural.div_ceil(pitch);
                self.natural = self.natural.saturating_add(width);
                self.natural
                    .div_ceil(pitch)
                    .saturating_sub(old)
                    .saturating_mul(pitch)
            }
        }
    }
}

pub(super) struct Span {
    pub(super) end: usize,
    pub(super) language: Option<String>,
    pub(super) css: String,
}

#[derive(Default)]
pub(super) struct PendingText {
    pub(super) text: String,
    pub(super) clusters: Vec<Cluster>,
    pub(super) classes: Vec<GridClass>,
    pub(super) spans: Vec<Span>,
    pub(super) output_bytes: usize,
}

impl PendingText {
    pub(super) fn append(
        &mut self,
        text: &str,
        mut clusters: Vec<Cluster>,
        classes: Vec<GridClass>,
        spans: Vec<Span>,
    ) {
        for cluster in &mut clusters {
            cluster.offset += self.text.len() as u32;
        }
        self.spans.extend(spans.into_iter().map(|mut span| {
            span.end += self.text.len();
            span
        }));
        self.text.push_str(text);
        self.classes.extend(classes);
        self.clusters.append(&mut clusters);
    }
}

pub(super) fn word_width(
    text: &MeasuredText<'_>,
    classes: &[GridClass],
    clusters: Range<usize>,
    pitch: u32,
    mut cursor: GridCursor,
) -> u32 {
    let end = clusters
        .clone()
        .rev()
        .find(|&index| !matches!(text.cluster(index), " " | "\t" | "\n"))
        .map_or(clusters.start, |index| index + 1);
    (clusters.start..end).fold(0u32, |width, index| {
        width.saturating_add(cursor.advance(classes[index], text.clusters[index].width, pitch))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_size_and_signed_spacing_calculate_the_pitch() {
        assert_eq!(
            CharacterGrid::read(Some("snapToChars"), Some("40960"), 220),
            Some(CharacterGrid::Slots(420))
        );
        assert_eq!(
            CharacterGrid::read(Some("snapToChars"), Some("-4096"), 220),
            Some(CharacterGrid::Slots(200))
        );
        assert_eq!(
            CharacterGrid::read(Some("linesAndChars"), Some("-4096"), 220),
            Some(CharacterGrid::Spacing(-20))
        );
        assert_eq!(
            CharacterGrid::read(Some("snapToChars"), Some("-45056"), 220),
            None
        );
        assert_eq!(CharacterGrid::read(Some("lines"), Some("40960"), 220), None);
    }

    #[test]
    fn contiguous_western_or_complex_clusters_round_as_a_group() {
        let mut cursor = GridCursor::default();
        let same_run = [170, 170, 180].map(|width| cursor.advance(GridClass::Latin, width, 420));
        assert_eq!(same_run, [420, 0, 420]);
        assert_eq!(cursor.advance(GridClass::EastAsia, 230, 420), 420);
        assert_eq!(cursor.advance(GridClass::Complex, 80, 420), 420);
        assert_eq!(cursor.advance(GridClass::Natural, 50, 420), 50);
    }
}
