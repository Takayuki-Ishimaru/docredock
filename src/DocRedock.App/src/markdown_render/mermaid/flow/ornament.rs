// Geometry-only renderer for Mermaid's expanded built-in node shapes (v11.3.0+).
// Labels are painted by the caller; every shape is a bounded <g> snippet with a
// data-shape marker and no text, links or external references.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ornament {
    Bang,
    Browser,
    Bucket,
    Cloud,
    Hourglass,
    Bolt,
    Brace,
    BraceR,
    Braces,
    Console,
    Datastore,
    Delay,
    HCyl,
    LinCyl,
    CurvTrap,
    DivRect,
    Folder,
    Fork,
    WinPane,
    FCirc,
    LinRect,
    NotchPent,
    FlipTri,
    SlRect,
    Docs,
    StRect,
    Odd,
    Flag,
    Person,
    SmCirc,
    FrCirc,
    BowRect,
    CrossCirc,
    TagDoc,
    TagRect,
    Text,
}

impl Ornament {
    fn circle_radius(self, height: f64) -> Option<f64> {
        match self {
            Self::FCirc => Some((height / 6.0).min(6.0)),
            Self::SmCirc => Some((height / 5.0).min(10.0)),
            Self::FrCirc | Self::CrossCirc => Some(height / 2.0),
            _ => None,
        }
    }

    pub(super) fn border_scale(
        self,
        dx: f64,
        dy: f64,
        half_width: f64,
        half_height: f64,
    ) -> Option<f64> {
        if self == Self::Fork {
            return Some((half_width / dx.abs()).min((half_height / 4.0) / dy.abs()));
        }
        self.circle_radius(2.0 * half_height)
            .map(|radius| radius / dx.hypot(dy))
    }

    fn name(self) -> &'static str {
        use Ornament::*;
        match self {
            Bang => "bang",
            Browser => "browser",
            Bucket => "bucket",
            Cloud => "cloud",
            Hourglass => "hourglass",
            Bolt => "bolt",
            Brace => "brace",
            BraceR => "brace-r",
            Braces => "braces",
            Console => "console",
            Datastore => "datastore",
            Delay => "delay",
            HCyl => "h-cyl",
            LinCyl => "lin-cyl",
            CurvTrap => "curv-trap",
            DivRect => "div-rect",
            Folder => "folder",
            Fork => "fork",
            WinPane => "win-pane",
            FCirc => "f-circ",
            LinRect => "lin-rect",
            NotchPent => "notch-pent",
            FlipTri => "flip-tri",
            SlRect => "sl-rect",
            Docs => "docs",
            StRect => "st-rect",
            Odd => "odd",
            Flag => "flag",
            Person => "person",
            SmCirc => "sm-circ",
            FrCirc => "fr-circ",
            BowRect => "bow-rect",
            CrossCirc => "cross-circ",
            TagDoc => "tag-doc",
            TagRect => "tag-rect",
            Text => "text",
        }
    }

    pub(super) fn parse(raw: &str) -> Option<Self> {
        use Ornament::*;
        match raw {
            "bang" => Some(Bang),
            "browser" => Some(Browser),
            "bucket" => Some(Bucket),
            "cloud" => Some(Cloud),
            "collate" | "hourglass" => Some(Hourglass),
            "bolt" | "com-link" | "lightning-bolt" => Some(Bolt),
            "brace" | "brace-l" | "comment" => Some(Brace),
            "brace-r" => Some(BraceR),
            "braces" => Some(Braces),
            "console" => Some(Console),
            "datastore" | "data-store" => Some(Datastore),
            "delay" | "half-rounded-rectangle" => Some(Delay),
            "h-cyl" | "das" | "horizontal-cylinder" => Some(HCyl),
            "lin-cyl" | "disk" | "lined-cylinder" => Some(LinCyl),
            "curv-trap" | "curved-trapezoid" | "display" => Some(CurvTrap),
            "div-rect" | "div-proc" | "divided-process" | "divided-rectangle" => Some(DivRect),
            "folder" | "directory" => Some(Folder),
            "fork" | "join" => Some(Fork),
            "win-pane" | "internal-storage" | "window-pane" => Some(WinPane),
            "f-circ" | "filled-circle" | "junction" => Some(FCirc),
            "lin-rect" | "lin-proc" | "lined-process" | "lined-rectangle" | "shaded-process" => {
                Some(LinRect)
            }
            "notch-pent" | "loop-limit" | "notched-pentagon" => Some(NotchPent),
            "flip-tri" | "flipped-triangle" | "manual-file" => Some(FlipTri),
            "sl-rect" | "manual-input" | "sloped-rectangle" => Some(SlRect),
            "docs" | "documents" | "st-doc" | "stacked-document" => Some(Docs),
            "st-rect" | "processes" | "procs" | "stacked-rectangle" => Some(StRect),
            "odd" => Some(Odd),
            "flag" | "paper-tape" => Some(Flag),
            "person" => Some(Person),
            "sm-circ" | "small-circle" | "start" => Some(SmCirc),
            "fr-circ" | "framed-circle" | "stop" => Some(FrCirc),
            "bow-rect" | "bow-tie-rectangle" | "stored-data" => Some(BowRect),
            "cross-circ" | "crossed-circle" | "summary" => Some(CrossCirc),
            "tag-doc" | "tagged-document" => Some(TagDoc),
            "tag-rect" | "tag-proc" | "tagged-process" | "tagged-rectangle" => Some(TagRect),
            "text" => Some(Text),
            _ => None,
        }
    }

    pub(super) fn svg(self, frame: [f64; 4], paint: &str, stroke: &str) -> String {
        let [x, y, w, h] = frame;
        let cx = x + w / 2.0;
        let cy = y + h / 2.0;
        let right = x + w;
        let bottom = y + h;
        let mut g = format!(r#"<g data-shape="{}">"#, esc(self.name()));
        match self {
            Ornament::Bang => {
                let mut d = String::new();
                for i in 0..12 {
                    let angle = std::f64::consts::PI / 6.0 * i as f64 - std::f64::consts::FRAC_PI_2;
                    let (rx, ry) = if i % 2 == 0 { (w / 2.0, h / 2.0) } else { (w / 3.2, h / 3.2) };
                    if i == 0 {
                        d.push('M');
                    } else {
                        d.push('L');
                    }
                    d.push_str(&fmt(cx + rx * angle.cos()));
                    d.push(' ');
                    d.push_str(&fmt(cy + ry * angle.sin()));
                }
                d.push('Z');
                g.push_str(&format!(r#"<path d="{d}" {paint}/>"#));
            }
            Ornament::Browser => {
                g.push_str(&format!(
                    r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="4" {paint}/><path d="M {x} {} H {right}" stroke="{stroke}"/><circle cx="{}" cy="{}" r="2" fill="{stroke}" stroke="none"/><circle cx="{}" cy="{}" r="2" fill="{stroke}" stroke="none"/>"#,
                    fmt(y + h / 4.0),
                    fmt(x + 8.0),
                    fmt(y + h / 8.0),
                    fmt(x + 16.0),
                    fmt(y + h / 8.0)
                ));
            }
            Ornament::Bucket => {
                let rx = w / 2.0;
                let ry = (h / 6.0).max(3.0);
                g.push_str(&format!(
                    r#"<path d="M {} {} L {} {bottom} H {} L {} {}" {paint}/><ellipse cx="{cx}" cy="{}" rx="{rx}" ry="{ry}" {paint}/>"#,
                    fmt(x),
                    fmt(y + ry),
                    fmt(cx - w / 6.0),
                    fmt(cx + w / 6.0),
                    fmt(right),
                    fmt(y + ry),
                    fmt(y + ry)
                ));
            }
            Ornament::Cloud => {
                let (rx, ry) = (w / 6.0, h / 4.0);
                g.push_str(&format!(
                    r#"<path d="M {} {bottom} H {} A {rx} {ry} 0 0 0 {} {cy} A {rx} {ry} 0 0 0 {cx} {} A {rx} {ry} 0 0 0 {} {cy} A {rx} {ry} 0 0 0 {} {bottom} Z" {paint}/>"#,
                    fmt(x + rx),
                    fmt(right - rx),
                    fmt(right - rx),
                    fmt(y + ry),
                    fmt(x + rx),
                    fmt(x + rx)
                ));
            }
            Ornament::Hourglass => g.push_str(&format!(
                r#"<path d="M {x} {y} H {right} L {cx} {cy} Z M {x} {bottom} H {right} L {cx} {cy} Z" {paint}/>"#
            )),
            Ornament::Bolt => g.push_str(&format!(
                r#"<path d="M {} {y} L {} {} L {} {} L {} {bottom} L {} {} L {} {} Z" {paint}/>"#,
                fmt(cx + w / 6.0),
                fmt(x + w * 0.22),
                fmt(y + h * 0.46),
                fmt(cx + w * 0.06),
                fmt(y + h * 0.46),
                fmt(cx - w / 6.0),
                fmt(right - w * 0.22),
                fmt(y + h * 0.54),
                fmt(cx - w * 0.06),
                fmt(y + h * 0.54)
            )),
            Ornament::Brace | Ornament::BraceR | Ornament::Braces => {
                let inset = (w * 0.1).min(14.0);
                for mirrored in [false, true] {
                    if (mirrored && self == Ornament::Brace)
                        || (!mirrored && self == Ornament::BraceR)
                    {
                        continue;
                    }
                    let side = |amount: f64| if mirrored { right - amount } else { x + amount };
                    let outer = side(0.0);
                    let inner = side(inset);
                    let middle = side(inset / 2.0);
                    let upper = y + h * 0.23;
                    let lower = bottom - h * 0.23;
                    g.push_str(&format!(
                        r#"<path d="M {inner} {y} Q {middle} {y} {middle} {upper} T {outer} {cy} Q {middle} {cy} {middle} {lower} T {inner} {bottom}" fill="none" stroke="{stroke}"/>"#,
                    ));
                }
            }
            Ornament::Console => g.push_str(&format!(
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="3" {paint}/><path d="M {} {} l {} {} M {} {} h {} M {} {} h {}" fill="none" stroke="{stroke}"/>"#,
                fmt(x + w * 0.12),
                fmt(y + h * 0.42),
                fmt(w * 0.14),
                fmt(h * 0.18),
                fmt(x + w * 0.12),
                fmt(y + h * 0.72),
                fmt(w * 0.2),
                fmt(x + w * 0.4),
                fmt(y + h * 0.72),
                fmt(w * 0.12)
            )),
            Ornament::Datastore => g.push_str(&format!(
                r#"<path d="M {right} {y} H {x} V {bottom} H {right}" fill="none" stroke="{stroke}"/>"#
            )),
            Ornament::Delay => {
                let r = h / 2.0;
                g.push_str(&format!(
                    r#"<path d="M {x} {y} H {} A {r} {r} 0 0 1 {} {bottom} H {x} Z" {paint}/>"#,
                    fmt(right - r),
                    fmt(right - r)
                ));
            }
            Ornament::HCyl => {
                let ry = h / 2.0;
                let rx = (w / 7.0).max(3.0);
                g.push_str(&format!(
                    r#"<path d="M {} {y} H {} A {rx} {ry} 0 0 1 {} {bottom} H {} A {rx} {ry} 0 0 1 {} {y} Z" {paint}/><path d="M {} {y} A {rx} {ry} 0 0 0 {} {bottom}" fill="none" stroke="{stroke}"/>"#,
                    fmt(x + rx),
                    fmt(x + rx),
                    fmt(right - rx),
                    fmt(right - rx),
                    fmt(x + rx),
                    fmt(right - rx),
                    fmt(right - rx)
                ));
            }
            Ornament::LinCyl => {
                let ry = (h / 8.0).max(3.0);
                let rx = fmt(w / 2.0);
                let band = fmt(cy);
                let (top, bot) = (fmt(y + ry), fmt(bottom - ry));
                g.push_str(&format!(
                    r#"<path d="M {x} {top} V {bot} A {rx} {ry} 0 0 0 {right} {bot} V {top} A {rx} {ry} 0 0 0 {x} {top} Z" {paint}/><path d="M {x} {top} A {rx} {ry} 0 0 0 {right} {top}" fill="none" stroke="{stroke}"/><path d="M {x} {band} A {rx} {ry} 0 0 0 {right} {band}" fill="none" stroke="{stroke}"/>"#
                ));
            }
            Ornament::CurvTrap => {
                let left = x + w * 0.14;
                let end = right - w * 0.14;
                g.push_str(&format!(
                    r#"<path d="M {left} {y} H {end} C {right} {y} {right} {bottom} {end} {bottom} H {left} Q {x} {cy} {left} {y} Z" {paint}/>"#
                ));
            }
            Ornament::DivRect => g.push_str(&format!(
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" {paint}/><path d="M {x} {} H {right}" stroke="{stroke}"/>"#,
                fmt(bottom - h / 4.0)
            )),
            Ornament::Folder => g.push_str(&format!(
                r#"<path d="M {x} {} V {bottom} H {right} V {} H {} L {} {} H {} Z" {paint}/>"#,
                fmt(y + h * 0.22),
                fmt(y + h * 0.22),
                fmt(x + w * 0.42),
                fmt(x + w * 0.32),
                fmt(y),
                fmt(x + w * 0.1)
            )),
            Ornament::Fork => g.push_str(&format!(
                r#"<rect x="{x}" y="{}" width="{w}" height="{}" fill="{stroke}" stroke="none"/>"#,
                fmt(cy - h / 8.0),
                fmt(h / 4.0)
            )),
            Ornament::WinPane => g.push_str(&format!(
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" {paint}/><path d="M {x} {} H {} V {bottom}" fill="none" stroke="{stroke}"/>"#,
                fmt(y + h / 3.0),
                fmt(x + w / 3.0)
            )),
            Ornament::FCirc => g.push_str(&format!(
                r#"<circle cx="{cx}" cy="{cy}" r="{}" fill="{stroke}" stroke="none"/>"#,
                fmt(self.circle_radius(h).unwrap())
            )),
            Ornament::LinRect => g.push_str(&format!(
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" {paint}/><path d="M {} {y} V {bottom}" stroke="{stroke}"/>"#,
                fmt(x + w / 10.0)
            )),
            Ornament::NotchPent => g.push_str(&format!(
                r#"<path d="M {} {y} H {} L {right} {} V {bottom} H {x} V {} Z" {paint}/>"#,
                fmt(x + w * 0.18),
                fmt(right - w * 0.18),
                fmt(y + h * 0.3),
                fmt(y + h * 0.3)
            )),
            Ornament::FlipTri => g.push_str(&format!(
                r#"<path d="M {x} {y} H {right} L {cx} {bottom} Z" {paint}/>"#
            )),
            Ornament::SlRect => g.push_str(&format!(
                r#"<path d="M {} {y} H {right} V {bottom} H {x} V {} Z" {paint}/>"#,
                fmt(x + w * 0.18),
                fmt(y + h * 0.25)
            )),
            Ornament::Docs => {
                let wave = |ox: f64, oy: f64| -> String {
                    let (l, r, t, b) = (x + ox, right - w * 0.12 + ox, y + h * 0.12 + oy, bottom + oy);
                    format!(
                        r#"<path d="M {l} {t} H {r} V {} C {} {} {} {} {l} {b} Z" {paint}/>"#,
                        fmt(b - h * 0.16),
                        fmt(r - w * 0.22),
                        fmt(b + h * 0.1),
                        fmt(l + w * 0.22),
                        fmt(b - h * 0.22)
                    )
                };
                g.push_str(&wave(w * 0.12, -h * 0.12));
                g.push_str(&wave(w * 0.06, -h * 0.06));
                g.push_str(&wave(0.0, 0.0));
            }
            Ornament::StRect => {
                let offset = (w.min(h) * 0.08).min(8.0);
                for depth in (0..3).rev() {
                    let left = x + depth as f64 * offset;
                    let top = y + (2 - depth) as f64 * offset;
                    g.push_str(&format!(
                        r#"<rect x="{left}" y="{top}" width="{}" height="{}" {paint}/>"#,
                        fmt(w - 2.0 * offset),
                        fmt(h - 2.0 * offset)
                    ));
                }
            }
            Ornament::Odd => g.push_str(&format!(
                r#"<path d="M {x} {y} H {right} V {bottom} H {x} L {} {cy} Z" {paint}/>"#,
                fmt(x + w * 0.16)
            )),
            Ornament::Flag => g.push_str(&format!(
                r#"<path d="M {x} {} C {} {} {} {} {right} {} V {} C {} {} {} {} {x} {} Z" {paint}/>"#,
                fmt(y + h * 0.12),
                fmt(x + w * 0.3),
                fmt(y - h * 0.08),
                fmt(x + w * 0.7),
                fmt(y + h * 0.3),
                fmt(y + h * 0.12),
                fmt(bottom - h * 0.12),
                fmt(x + w * 0.7),
                fmt(bottom + h * 0.08),
                fmt(x + w * 0.3),
                fmt(bottom - h * 0.3),
                fmt(bottom - h * 0.12)
            )),
            Ornament::Person => g.push_str(&format!(
                r#"<circle cx="{cx}" cy="{}" r="{}" {paint}/><path d="M {} {bottom} V {} C {} {} {} {} {} {bottom} Z" {paint}/>"#,
                fmt(y + h * 0.2),
                fmt(h * 0.18),
                fmt(x + w * 0.2),
                fmt(y + h * 0.46),
                fmt(x + w * 0.2),
                fmt(y + h * 0.4),
                fmt(right - w * 0.2),
                fmt(y + h * 0.4),
                fmt(right - w * 0.2)
            )),
            Ornament::SmCirc => g.push_str(&format!(
                r#"<circle cx="{cx}" cy="{cy}" r="{}" fill="none" stroke="{stroke}"/>"#,
                fmt(self.circle_radius(h).unwrap())
            )),
            Ornament::FrCirc => g.push_str(&format!(
                r#"<circle cx="{cx}" cy="{cy}" r="{}" fill="none" stroke="{stroke}"/><circle cx="{cx}" cy="{cy}" r="{}" fill="{stroke}" stroke="none"/>"#,
                fmt(self.circle_radius(h).unwrap()),
                fmt(h / 6.0)
            )),
            Ornament::BowRect => g.push_str(&format!(
                r#"<path d="M {x} {y} H {right} Q {} {cy} {right} {bottom} H {x} Q {} {cy} {x} {y} Z" {paint}/>"#,
                fmt(x + w * 0.88),
                fmt(x + w * 0.12)
            )),
            Ornament::CrossCirc => g.push_str(&format!(
                r#"<circle cx="{cx}" cy="{cy}" r="{}" fill="none" stroke="{stroke}"/><path d="M {} {cy} H {} M {cx} {} V {bottom}" stroke="{stroke}"/>"#,
                fmt(self.circle_radius(h).unwrap()),
                fmt(cx - h / 2.0),
                fmt(cx + h / 2.0),
                fmt(y)
            )),
            Ornament::TagDoc => g.push_str(&format!(
                r#"<path d="M {x} {y} H {right} V {} C {} {} {} {} {x} {bottom} Z" {paint}/><rect x="{}" y="{}" width="{}" height="{}" {paint}/>"#,
                fmt(bottom - h * 0.16),
                fmt(right - w * 0.22),
                fmt(bottom + h * 0.1),
                fmt(x + w * 0.22),
                fmt(bottom - h * 0.22),
                fmt(right - w * 0.1),
                fmt(y - h * 0.14),
                fmt(w * 0.1),
                fmt(h * 0.28)
            )),
            Ornament::TagRect => g.push_str(&format!(
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" {paint}/><rect x="{}" y="{}" width="{}" height="{}" {paint}/>"#,
                fmt(right - w * 0.1),
                fmt(y - h * 0.14),
                fmt(w * 0.1),
                fmt(h * 0.28)
            )),
            Ornament::Text => {}
        }
        g.push_str("</g>");
        g
    }
}

fn fmt(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let r = (v * 10.0).round() / 10.0;
    if r == r.trunc() {
        format!("{}", r as i64)
    } else {
        format!("{:.1}", r)
    }
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}
