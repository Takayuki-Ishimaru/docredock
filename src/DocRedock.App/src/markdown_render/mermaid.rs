mod advanced_plots;
mod blocks;
mod cynefin;
mod event_model;
mod flow;
mod gantt;
mod graph;
mod graph_layout;
mod hierarchies;
mod history;
mod infographics;
mod inline_label;
mod plots;
mod sequence;
mod structured;
mod styles;
mod venn;
mod wardley;

use std::borrow::Cow;

pub(super) struct Diagram {
    pub(super) svg: String,
    pub(super) width: u32,
    pub(super) height: u32,
}

fn escape(svg: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => svg.push_str("&amp;"),
            '<' => svg.push_str("&lt;"),
            '>' => svg.push_str("&gt;"),
            '"' => svg.push_str("&quot;"),
            '\'' => svg.push_str("&apos;"),
            _ => svg.push(character),
        }
    }
}

fn skip_comments(source: &str) -> &str {
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() && (!trimmed.starts_with("%%") || trimmed.starts_with("%%{")) {
            break;
        }
        offset += line.len();
    }
    source[offset..].trim_end()
}

fn quoted_scalar(value: &str) -> Result<&str, &'static str> {
    let value = value.trim();
    if let Some(quote) = value.chars().next().filter(|&c| c == '"' || c == '\'') {
        value[1..]
            .strip_suffix(quote)
            .ok_or("Unterminated Mermaid front matter value")
    } else {
        Ok(value)
    }
}

enum YamlPlacement<'a> {
    Inline(&'a str),
    Block(Vec<(&'a str, &'a str, bool)>),
}

fn front_matter(source: &str) -> Result<(&str, &str, Option<styles::Palette>), &'static str> {
    let Some(("---", tail)) = source
        .split_once('\n')
        .map(|(head, tail)| (head.trim_end(), tail))
    else {
        return Ok((source, "", None));
    };
    let mut offset = 0;
    let mut title = None;
    let mut config = false;
    let mut in_config = false;
    let mut config_indent = None;
    let mut variables_indent = None;
    let mut variables_seen = false;
    let mut variables = Vec::new();
    let mut flowchart_indent = None;
    let mut flowchart_seen = false;
    let mut flowchart = Vec::new();
    let mut grid_indent = None;
    let mut grid_seen = false;
    let mut grid = Vec::new();
    let mut grid_layout = false;
    let mut grid_placements = Vec::new();
    let mut placement_indent = None;
    let mut placement_field_indent = None;
    let mut placements_seen = false;
    let mut svg_labels = false;
    let mut theme = None;
    let mut look = None;
    for raw in tail.split_inclusive('\n') {
        offset += raw.len();
        let line = raw.trim();
        if line == "---" {
            let palette = if config {
                let mut palette = styles::Palette::new(theme.unwrap_or("default"))?;
                palette.neo = look == Some("neo");
                for (key, value) in variables {
                    palette.set(key, value)?;
                }
                for (key, value) in flowchart {
                    palette.flow.set(key, value)?;
                }
                if grid_layout {
                    palette.flow.enable_grid();
                } else if grid_seen {
                    return Err("Mermaid grid settings require layout: grid");
                }
                for (key, value) in grid {
                    palette.flow.set_grid(key, value)?;
                }
                for (key, value) in grid_placements {
                    match value {
                        YamlPlacement::Inline(value) => {
                            palette.flow.set_grid_placement(key, value)?
                        }
                        YamlPlacement::Block(fields) => {
                            palette.flow.set_grid_placement_fields(key, fields)?
                        }
                    }
                }
                Some(palette)
            } else {
                None
            };
            return Ok((skip_comments(&tail[offset..]), title.unwrap_or(""), palette));
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let indent = raw.bytes().take_while(|&b| b == b' ').count();
        if raw[indent..].starts_with('\t') {
            return Err("Mermaid front matter indentation requires spaces");
        }
        let (key, raw_value) = line.split_once(':').ok_or("Invalid Mermaid front matter")?;
        let value = quoted_scalar(raw_value)?;
        if indent == 0 {
            match key {
                "title" if title.is_none() && value.chars().count() <= 300 => title = Some(value),
                "config" if !config && value.is_empty() => config = true,
                _ => return Err("Unsupported Mermaid front matter"),
            }
            in_config = key == "config";
        } else if in_config {
            let config_indent = *config_indent.get_or_insert(indent);
            if indent == config_indent {
                variables_indent = None;
                flowchart_indent = None;
                grid_indent = None;
                placement_indent = None;
                match key {
                    "theme" if theme.is_none() => theme = Some(value),
                    "look" if look.is_none() && matches!(value, "neo" | "classic") => {
                        look = Some(value)
                    }
                    "themeVariables" if !variables_seen && value.is_empty() => {
                        variables_seen = true;
                        variables_indent = Some(None);
                    }
                    "flowchart" if !flowchart_seen && value.is_empty() => {
                        flowchart_seen = true;
                        flowchart_indent = Some(None);
                    }
                    "layout" if !grid_layout && value == "grid" => grid_layout = true,
                    "grid" if !grid_seen && value.is_empty() => {
                        grid_seen = true;
                        grid_indent = Some(None);
                    }
                    "htmlLabels" if !svg_labels && value == "false" => svg_labels = true,
                    _ => return Err("Unsupported Mermaid configuration"),
                }
            } else if indent > config_indent {
                let (width, entries) = if let Some(width) = variables_indent.as_mut() {
                    (width, &mut variables)
                } else if let Some(width) = flowchart_indent.as_mut() {
                    (width, &mut flowchart)
                } else if let Some(width) = grid_indent.as_mut() {
                    let width = *width.get_or_insert(indent);
                    if indent == width {
                        placement_indent = None;
                        if key == "placements" && value.is_empty() && !placements_seen {
                            placements_seen = true;
                            placement_indent = Some(None);
                        } else if key != "placements"
                            && (raw_value.trim() == value
                                || matches!(key, "horizontalAlign" | "verticalAlign"))
                            && !grid.iter().any(|&(prior, _)| prior == key)
                        {
                            grid.push((key, value));
                        } else {
                            return Err("Invalid Mermaid grid configuration");
                        }
                    } else if let Some(width) = placement_indent.as_mut().filter(|_| indent > width)
                    {
                        let width = *width.get_or_insert(indent);
                        if indent == width && raw_value.trim() == value {
                            placement_field_indent = None;
                            let placement = if value.is_empty() {
                                YamlPlacement::Block(Vec::new())
                            } else {
                                YamlPlacement::Inline(value)
                            };
                            grid_placements.push((quoted_scalar(key)?, placement));
                        } else if indent > width {
                            let Some((_, YamlPlacement::Block(fields))) =
                                grid_placements.last_mut()
                            else {
                                return Err("Unexpected Mermaid grid placement fields");
                            };
                            let width = *placement_field_indent.get_or_insert(indent);
                            if indent != width || fields.iter().any(|&(prior, _, _)| prior == key) {
                                return Err("Invalid Mermaid grid placement field");
                            }
                            fields.push((key, value, raw_value.trim() != value));
                        } else {
                            return Err("Invalid Mermaid grid placement map");
                        }
                    } else {
                        return Err("Invalid Mermaid grid configuration indentation");
                    }
                    continue;
                } else {
                    return Err("Unexpected nesting in Mermaid configuration");
                };
                let width = *width.get_or_insert(indent);
                if indent != width || entries.iter().any(|&(prior, _)| prior == key) {
                    return Err("Invalid nested Mermaid configuration");
                }
                entries.push((key, value));
            } else {
                return Err("Inconsistent Mermaid config indentation");
            }
        } else {
            return Err("Unsupported Mermaid front matter indentation");
        }
    }
    Err("Unterminated Mermaid front matter")
}

const BAD_DIRECTIVE: &str = "Unsupported Mermaid initialization directive";

#[derive(Default)]
struct InitObject(std::collections::BTreeMap<String, Box<serde_json::value::RawValue>>);

impl<'de> serde::Deserialize<'de> for InitObject {
    fn deserialize<D: serde::Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        struct UniqueKeys;

        impl<'de> serde::de::Visitor<'de> for UniqueKeys {
            type Value = InitObject;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object without duplicate keys")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<InitObject, A::Error> {
                let mut object = InitObject::default();
                while let Some((key, value)) = access.next_entry()? {
                    if object.0.insert(key, value).is_some() {
                        return Err(<A::Error as serde::de::Error>::custom("duplicate key"));
                    }
                }
                Ok(object)
            }
        }

        reader.deserialize_map(UniqueKeys)
    }
}

#[derive(serde::Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct InitOptions {
    theme: String,
    look: String,
    theme_variables: InitObject,
    flowchart: InitObject,
    html_labels: bool,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            theme: "default".into(),
            look: "classic".into(),
            theme_variables: InitObject::default(),
            flowchart: InitObject::default(),
            html_labels: false,
        }
    }
}

impl InitOptions {
    fn palette(self) -> Result<styles::Palette, &'static str> {
        if self.html_labels || !matches!(self.look.as_str(), "classic" | "neo") {
            return Err(BAD_DIRECTIVE);
        }
        let mut palette = styles::Palette::new(&self.theme)?;
        palette.neo = self.look == "neo";
        for (key, value) in self.theme_variables.0 {
            let color: String = serde_json::from_str(value.get()).map_err(|_| BAD_DIRECTIVE)?;
            palette.set(&key, &color)?;
        }
        for (key, value) in self.flowchart.0 {
            let scalar = match key.as_str() {
                "curve" => {
                    serde_json::from_str::<String>(value.get()).map_err(|_| BAD_DIRECTIVE)?
                }
                "stepNumbers" | "htmlLabels" => serde_json::from_str::<bool>(value.get())
                    .map_err(|_| BAD_DIRECTIVE)?
                    .to_string(),
                "rankSpacing" | "nodeSpacing" => serde_json::from_str::<u32>(value.get())
                    .map_err(|_| BAD_DIRECTIVE)?
                    .to_string(),
                _ => return Err(BAD_DIRECTIVE),
            };
            palette.flow.set(&key, &scalar)?;
        }
        Ok(palette)
    }
}

fn init_directive(source: &str) -> Result<(&str, Option<styles::Palette>), &'static str> {
    let Some(directive) = source.strip_prefix("%%{") else {
        return Ok((source, None));
    };
    let (name, payload) = directive.split_once(':').ok_or(BAD_DIRECTIVE)?;
    let payload = payload.trim_start();
    if !matches!(name.trim(), "init" | "initialize") || !payload.starts_with('{') {
        return Err(BAD_DIRECTIVE);
    }
    let mut json = serde_json::Deserializer::from_str(payload).into_iter::<InitOptions>();
    let options = json
        .next()
        .ok_or(BAD_DIRECTIVE)?
        .map_err(|_| BAD_DIRECTIVE)?;
    let rest = payload[json.byte_offset()..]
        .trim_start()
        .strip_prefix("}%%")
        .ok_or(BAD_DIRECTIVE)?
        .trim_start_matches([' ', '\t']);
    let rest = if rest.is_empty() {
        rest
    } else {
        rest.strip_prefix('\n').ok_or(BAD_DIRECTIVE)?
    };
    Ok((skip_comments(rest).trim(), Some(options.palette()?)))
}

fn titled(diagram: Diagram, title: &str) -> Result<Diagram, &'static str> {
    titled_with_palette(diagram, title, None)
}

fn titled_with_palette(
    diagram: Diagram,
    title: &str,
    palette: Option<&styles::Palette>,
) -> Result<Diagram, &'static str> {
    use std::fmt::Write;

    let lines = graph::wrap(title);
    if lines.is_empty() {
        return Ok(diagram);
    }
    let width = diagram.width.max(380);
    let header = 18 + 23 * lines.len() as u32;
    let height = diagram.height + header;
    let center = f64::from(width) / 2.0;
    if u64::from(width) * u64::from(height) > 16_000_000 {
        return Err("Mermaid titled canvas exceeds the drawing size limit");
    }
    let kind = diagram
        .svg
        .split_once('>')
        .and_then(|(tag, _)| tag.split_once(r#" data-mermaid-kind=""#))
        .and_then(|(_, value)| value.split_once('"'))
        .map(|(kind, _)| kind)
        .filter(|kind| styles::identifier(kind))
        .map_or_else(String::new, |kind| {
            format!(r#" data-mermaid-kind="{kind}""#)
        });
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img"{kind}><title>"#
    );
    escape(&mut svg, title);
    svg.push_str("</title>");
    if let Some(palette) = palette.filter(|palette| palette.background != "none") {
        write!(
            svg,
            r#"<rect width="{width}" height="{header}" fill="{}"/>"#,
            palette.background
        )
        .unwrap();
    }
    let foreground = palette.map_or("#1e293b", |palette| palette.text.as_str());
    for (index, line) in lines.into_iter().enumerate() {
        write!(svg, r#"<text x="{center}" y="{}" text-anchor="middle" font-family="sans-serif" font-size="16" fill="{foreground}">"#, 23 + 23 * index).unwrap();
        escape(&mut svg, line);
        svg.push_str("</text>");
    }
    write!(
        svg,
        r#"<g transform="translate({} {header})">"#,
        (width - diagram.width) / 2
    )
    .unwrap();
    svg.push_str(&diagram.svg);
    svg.push_str("</g></svg>");
    Ok(Diagram { svg, width, height })
}

pub(super) fn render(source: &str) -> Result<Diagram, &'static str> {
    if source.len() > 32 * 1024 {
        return Err("Mermaid source exceeds the diagram size limit");
    }
    if source.chars().any(|character| {
        matches!(character, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')
    }) {
        return Err("Invalid character in Mermaid source");
    }
    let normalized = if source.contains("\r\n") {
        Cow::Owned(source.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(source)
    };
    let (body, before_yaml) = init_directive(skip_comments(&normalized).trim())?;
    let (body, title, yaml) = front_matter(body)?;
    let (source, after_yaml) = init_directive(body.trim_start())?;
    if source
        .lines()
        .any(|line| line.trim_start().starts_with("%%{"))
    {
        inline_label::logical_lines(source)?;
    }
    let palette = match (yaml, before_yaml, after_yaml) {
        (Some(palette), None, None) | (None, Some(palette), None) | (None, None, Some(palette)) => {
            Some(palette)
        }
        (None, None, None) => None,
        _ => return Err(BAD_DIRECTIVE),
    };
    let header = source
        .split_ascii_whitespace()
        .next()
        .map(|word| word.trim_end_matches(';'));
    if matches!(
        header,
        Some(
            "flowchart"
                | "graph"
                | "swimlane-beta"
                | "swimlane"
                | "agentflow"
                | "agentflow-beta"
                | "usecase-beta"
                | "usecase"
        )
    ) {
        let palette = palette.unwrap_or_default();
        return titled_with_palette(flow::render(source, &palette)?, title, Some(&palette));
    }
    if palette.is_some() {
        return Err("Mermaid theme settings are unsupported for this diagram type");
    }
    match header {
        Some("block" | "block-beta") => blocks::render(source),
        Some("C4Context" | "C4Container" | "C4Component" | "C4Dynamic" | "C4Deployment") => {
            blocks::render_c4(source)
        }
        Some("architecture" | "architecture-beta") => blocks::render_architecture(source),
        Some("treeView" | "treeView-beta" | "ishikawa" | "ishikawa-beta") => {
            hierarchies::render(source)
        }
        Some("sequenceDiagram") => sequence::render(source),
        Some("zenuml") => sequence::render_zenuml(source),
        Some("eventmodeling") => event_model::render(source),
        Some("cynefin-beta" | "cynefin") => cynefin::render(source),
        Some("wardley-beta") => wardley::render(source),
        Some("gantt") => gantt::render(source),
        Some("pie" | "timeline" | "journey") => infographics::render(source),
        Some("xychart" | "xychart-beta" | "quadrantChart") => plots::render(source),
        Some("venn" | "venn-beta") => venn::render(source),
        Some("treemap" | "treemap-beta" | "radar" | "radar-beta") => advanced_plots::render(source),
        Some("gitGraph" | "gitgraph") => history::render(source),
        Some("packet" | "packet-beta" | "kanban" | "sankey" | "sankey-beta") => {
            structured::render(source)
        }
        Some(
            "stateDiagram" | "stateDiagram-v2" | "classDiagram" | "erDiagram" | "mindmap"
            | "requirementDiagram",
        ) => {
            return graph::render(source, title);
        }
        _ => Err("Unsupported Mermaid diagram type"),
    }
    .and_then(|diagram| titled(diagram, title))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_grid_retains_widths_boundaries_nodes_and_links() {
        let source = "block\ncolumns 3\na[\"入力 <Doc>\"] b:2\nspace\nblock:inner:2\n columns 2\n x y\nend\na -- \"works & saves\" --> x";
        let diagram = render(source).unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some("block")
        );
        let item = |id| {
            doc.descendants()
                .find(|node| node.attribute("data-block-id") == Some(id))
                .unwrap()
        };
        let numeric = |node: roxmltree::Node<'_, '_>, key| {
            node.attribute(key).unwrap().parse::<f64>().unwrap()
        };
        let a = item("a")
            .children()
            .find(|node| node.has_tag_name("rect"))
            .unwrap();
        let b = item("b")
            .children()
            .find(|node| node.has_tag_name("rect"))
            .unwrap();
        let inner = item("inner");
        let x = item("x")
            .children()
            .find(|node| node.has_tag_name("rect"))
            .unwrap();
        assert!(numeric(b, "width") > numeric(a, "width"));
        assert!(numeric(x, "x") > numeric(inner, "x") && numeric(x, "y") > numeric(inner, "y"));
        assert!(doc
            .descendants()
            .any(|node| node.attribute("data-from") == Some("a")
                && node.attribute("data-to") == Some("x")));
        assert!(
            diagram.svg.contains("入力 &lt;Doc&gt;") && diagram.svg.contains("works &amp; saves")
        );
        for bad in [
            "block\ncolumns 1\na:2",
            "block\na a",
            "block\na\na --> missing",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn architecture_ports_use_parent_bounds_and_align_siblings() {
        let diagram = render("architecture-beta\ngroup domain(cloud)[Production]\ngroup core(cloud)[Core] in domain\nservice api(server)[API] in core\nservice jobs(server)[Jobs] in core\nservice web(internet)[Public]\nalign column api jobs\napi{group}:R --> L:web").unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some("architecture")
        );
        let find = |id| {
            doc.descendants()
                .find(|node| node.attribute("data-block-id") == Some(id))
                .unwrap()
        };
        let item = |id| {
            find(id)
                .children()
                .find(|node| node.has_tag_name("rect"))
                .unwrap()
        };
        assert_eq!(item("api").attribute("x"), item("jobs").attribute("x"));
        assert_ne!(item("api").attribute("y"), item("jobs").attribute("y"));
        let core = find("core");
        let right = ["x", "width"]
            .into_iter()
            .map(|key| core.attribute(key).unwrap().parse::<f64>().unwrap())
            .sum::<f64>();
        let edge = doc
            .descendants()
            .find(|node| node.attribute("data-from") == Some("api"))
            .unwrap();
        let path = edge
            .children()
            .find(|node| node.has_tag_name("path"))
            .unwrap();
        let first_x = path
            .attribute("d")
            .unwrap()
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse::<f64>()
            .unwrap();
        assert!((right - first_x).abs() < 0.02);
        assert!(render("architecture-beta\ngroup a in b\ngroup b in a").is_err());
        assert!(render("architecture-beta\nservice api[API]\napi{group}:R --> L:api").is_err());
    }

    #[test]
    fn treemap_area_and_radar_axis_order_follow_the_source() {
        let tree = render("treemap-beta\n\"A <small>\": 1\n\"B\": 3\n\"Zero\": 0").unwrap();
        let doc = roxmltree::Document::parse(&tree.svg).unwrap();
        let area = |weight| {
            let node = doc
                .descendants()
                .find(|node| node.attribute("data-weight") == Some(weight))
                .unwrap();
            ["width", "height"]
                .into_iter()
                .map(|key| node.attribute(key).unwrap().parse::<f64>().unwrap())
                .product::<f64>()
        };
        assert!((area("3") / area("1") - 3.0).abs() < 0.02);
        assert!(tree.svg.contains("A &lt;small&gt;") && !tree.svg.contains("data-weight=\"0\""));
        assert!(tree.svg.contains(r#"data-kind="node-value">3"#));
        let nested = render("treemap-beta\n\"Content\"\n   \"Large\": 10\n   \"Other\"\n       \"Tiny\": 1\n   \"Zero\": 0").unwrap();
        assert!(nested.svg.contains("Large") && nested.svg.contains("Tiny"));
        for bad in [
            "treemap-beta\n\"A\" 4",
            "treemap-beta\n\"A\":",
            "treemap-beta\n\"Zero\": 0",
            "treemap-beta\n\"A\": NaN",
            "treemap-beta\n\"Large\": 1e20\n\"Small\": 1",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
        let radar = render("radar-beta\naxis a,b,c\ncurve first[\"A {bracket}\"]{c:9,a:1,b:5}, second{2,4,8}\nmin 1\nmax 9\nshowLegend false").unwrap();
        let doc = roxmltree::Document::parse(&radar.svg).unwrap();
        let data = doc
            .descendants()
            .find(|node| {
                node.attribute("data-kind") == Some("point")
                    && node.attribute("data-curve") == Some("first")
                    && node.attribute("data-axis") == Some("b")
            })
            .unwrap();
        assert_eq!(data.attribute("data-value"), Some("5"));
        assert!(
            radar.svg.contains("data-curve=\"second\"")
                && !radar.svg.contains("data-kind=\"legend-label\"")
        );
        let negative = render("radar-beta\naxis a,b,c\ncurve s{-3,-2,-1}\nmin -4").unwrap();
        let doc = roxmltree::Document::parse(&negative.svg).unwrap();
        let for_axis = |kind| {
            doc.descendants()
                .find(|node| {
                    node.attribute("data-kind") == Some(kind)
                        && node.attribute("data-axis") == Some("c")
                })
                .unwrap()
        };
        let point = for_axis("point");
        let axis = for_axis("axis");
        assert_eq!(point.attribute("cx"), axis.attribute("x2"));
        assert_eq!(point.attribute("cy"), axis.attribute("y2"));
        for bad in [
            "radar-beta\naxis a,b,c\ncurve x{1,2}",
            "radar-beta\naxis a,b,c\ncurve x{a:1,a:2,c:3}",
            "radar-beta\naxis a,b,c\ncurve x{1,2,3}\nmax 0",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn c4_stored_labels_nested_boundaries_and_layout_are_preserved() {
        let diagram = render("C4Deployment\ntitle Main hosting\nPerson(a, \"A & B\")\nNode(host, \"Main host\", \"Linux\", \"Managed cluster\") {\nContainer(app, \"API\", \"Rust\")\nContainerDb(db, \"Data\", \"SQLite\")\n}\nRel(a, app, \"Requests\", \"HTTPS\")\nUpdateLayoutConfig($c4ShapeInRow=\"1\", $c4BoundaryInRow=\"1\")").unwrap();
        assert!(diagram.svg.contains("c4-deployment") && diagram.svg.contains("Main hosting"));
        for label in ["A &amp; B", "Managed cluster", "Requests", "HTTPS"] {
            assert!(diagram.svg.contains(label), "{label}");
        }
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let y = |id| {
            doc.descendants()
                .find(|node| node.attribute("data-block-id") == Some(id))
                .unwrap()
                .children()
                .find(|node| node.has_tag_name("text"))
                .and_then(|node| node.attribute("y"))
                .map(|value| value.parse::<f64>().unwrap())
                .unwrap()
        };
        assert!(y("app") < y("db"));
        assert!(render("C4Context\nPerson(a, \"x\" \"y\")").is_err());
        assert!(render("C4Context\nPerson(a other, \"x\")").is_err());
        assert!(render("C4Context\nPerson(a, \"A\")\nRel(a, b, \"X\")").is_err());
        assert!(
            render("C4Context\nSystem(a, \"A\", \"Description\", \"unsupported sprite\")").is_err()
        );
        assert!(render(
            "C4Context\nSystem_Boundary(a, \"A\", \"unsupported tags\") {\nSystem(b, \"B\")\n}"
        )
        .is_err());
        let dynamic = render("C4Dynamic\nSystem(a, \"A\")\nSystem(b, \"B\")\nRelIndex(9, a, b, \"First\")\nRel(b, a, \"Second\")").unwrap();
        assert!(dynamic.svg.contains("1. First") && dynamic.svg.contains("2. Second"));
    }

    #[test]
    fn venn_sizes_and_intersections_keep_their_geometry() {
        let diagram = render("venn-beta\nset A[\"Alpha\"]:20\n  text A1[\"A & B\"]\nset B[\"Beta\"]:12\nunion A,B[\"Shared\"]:3").unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let positions: Vec<_> = doc
            .descendants()
            .filter(|node| node.has_tag_name("circle"))
            .map(|node| {
                let value = |key| node.attribute(key).unwrap().parse::<f64>().unwrap();
                (value("cx"), value("r"))
            })
            .collect();
        let [(x1, r1), (x2, r2)] = positions.as_slice() else {
            panic!("expected two circles");
        };
        assert!(((r1 / r2).powi(2) - 20.0 / 12.0).abs() < 1e-5);
        let separation = x2 - x1;
        assert!((r1 - r2).abs() < separation && separation < r1 + r2);
        let chord = (separation * separation + r1 * r1 - r2 * r2) / (2.0 * separation);
        let overlap = r1 * r1 * (chord / r1).acos() + r2 * r2 * ((separation - chord) / r2).acos()
            - separation * (r1 * r1 - chord * chord).sqrt();
        assert!((overlap / (std::f64::consts::PI * r1 * r1) - 3.0 / 20.0).abs() < 1e-5);
        assert!(diagram.svg.contains("A &amp; B"));
        let triple = render("venn-beta\nset A\nset B\nset C\nunion A,B,C[\"Shared\"]").unwrap();
        assert!(triple.svg.contains("data-region=\"7\""));
        assert!(render("venn-beta\nset A\nset B:2\nunion A,B:10").is_err());
        assert!(render("venn-beta unexpected-option\nset A").is_err());
        assert!(render("venn-beta\nset A\n  text N[\"Note\"]\nstyle N color:red\nset B\n  text N[\"Duplicate\"]").is_err());
        let notes =
            render("venn-beta\nset A\n  text N[\"Note\"]\nstyle N color:red,opacity:0.5").unwrap();
        assert!(notes.svg.contains(r#"opacity="0.5" fill="red">Note"#));
    }

    #[test]
    fn hierarchy_diagrams_keep_tree_and_cause_depth() {
        let tree = render("treeView\n  workspace/\n  ├── \"src\"/ icon(folder)\n  │   └── main.rs ## 入口 & 出口\n  └── README.md :::highlight").unwrap();
        let bone = render("ishikawa\nBuild latency\n Inputs\n   Large assets\n     Compression\n Workers\n   Queue").unwrap();
        for (diagram, kind, key, depths) in [
            (
                tree,
                "tree-view",
                "data-tree-depth",
                vec!["0", "1", "2", "1"],
            ),
            (
                bone,
                "ishikawa",
                "data-cause-depth",
                vec!["0", "1", "2", "0", "1"],
            ),
        ] {
            let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
            assert_eq!(
                doc.root_element().attribute("data-mermaid-kind"),
                Some(kind)
            );
            assert_eq!(
                doc.descendants()
                    .filter_map(|node| node.attribute(key))
                    .collect::<Vec<_>>(),
                depths
            );
        }
        assert!(render("treeView\nroot/\n│   └── orphan").is_err());
        assert!(render("ishikawa\nEffect without causes").is_err());
    }

    #[test]
    fn accepts_round_nodes_and_crlf_sequences_with_side_notes() {
        let flow =
            render("flowchart TB\nsubgraph Zone\nA([開始]) --> B((判断))\nend\nB --> C[終了]")
                .unwrap();
        let xml = roxmltree::Document::parse(&flow.svg).unwrap();
        assert_eq!(xml.root_element().tag_name().name(), "svg");
        assert!(flow.svg.contains("開始") && flow.svg.contains("判断"));
        let sequence = render("%% comment\r\nsequenceDiagram\r\nA->>B: Hello\r\nNote left of A: 左\r\nNote right of B: 右").unwrap();
        let xml = roxmltree::Document::parse(&sequence.svg).unwrap();
        assert_eq!(xml.root_element().tag_name().name(), "svg");
        assert!(sequence.svg.contains('左') && sequence.svg.contains('右'));
    }

    #[test]
    fn block_arrows_preserve_each_direction_span_and_style() {
        let diagram = render(concat!(
            "block-beta\ncolumns 2\nwest<[\"Move < west\"]>(left) east<[East]>(right)\n",
            "vertical<[Vertical]>(y) south<[South]>(down)\n",
            "all<[All]>(x, up, down):2\nstyle west fill:#f80\nwest --> all",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        for (id, directions, segments) in [
            ("west", "left", 5),
            ("east", "right", 5),
            ("vertical", "up down", 6),
            ("south", "down", 5),
            ("all", "left right up down", 8),
        ] {
            let group = xml
                .descendants()
                .find(|node| node.attribute("data-block-id") == Some(id))
                .unwrap();
            let frame = group
                .children()
                .find(|node| node.has_tag_name("path"))
                .unwrap();
            assert_eq!(frame.attribute("data-block-arrow"), Some(directions));
            let outline = frame.attribute("d").unwrap();
            assert_eq!(outline.matches(" L ").count(), segments);
            assert!(outline.ends_with(" Z"));
            if id == "west" {
                assert_eq!(frame.attribute("fill"), Some("#f80"));
                assert!(group
                    .children()
                    .any(|node| node.text() == Some("Move < west")));
            }
        }
        assert!(diagram.svg.contains(r#"data-from="west" data-to="all""#));
        assert!(render("block-beta\nbad<[x]>(x, left)").is_err());
        assert!(render("block-beta\nbad<[x]>(sideways)").is_err());
    }

    #[test]
    fn flowchart_renders_inert_markdown_label_styles_and_breaks() {
        let diagram = render(concat!(
            "flowchart TD\n",
            "A[\"`**Strong** *Soft*<br/>~~Old~~ `code` &amp;`\"] --> B",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let label = xml
            .descendants()
            .find(|node| node.attribute("data-node") == Some("A"))
            .unwrap();
        for (text, attr, value) in [
            ("Strong", "font-weight", "bold"),
            ("Soft", "font-style", "italic"),
            ("Old", "text-decoration", "line-through"),
            ("code", "font-family", "monospace"),
        ] {
            assert!(label.descendants().any(|node| node.has_tag_name("tspan")
                && node.text() == Some(text)
                && node.attribute(attr) == Some(value)));
        }
        assert!(label
            .descendants()
            .any(|node| node.has_tag_name("tspan") && node.text() == Some("&")));
        assert_eq!(
            label
                .children()
                .filter(|node| node.has_tag_name("text"))
                .count(),
            2
        );
        let tall =
            render("flowchart TD\nA[\"`one<br/>two<br/>three<br/>four<br/>five`\"] --> B").unwrap();
        let tall_xml = roxmltree::Document::parse(&tall.svg).unwrap();
        let tall_node = tall_xml
            .descendants()
            .find(|node| node.attribute("data-node") == Some("A"))
            .unwrap();
        let bounds = tall_node
            .children()
            .find(|node| node.has_tag_name("rect"))
            .unwrap();
        let y: f64 = bounds.attribute("y").unwrap().parse().unwrap();
        let height: f64 = bounds.attribute("height").unwrap().parse().unwrap();
        let labels: Vec<_> = tall_node
            .children()
            .filter(|node| node.has_tag_name("text"))
            .collect();
        assert_eq!(labels.len(), 5);
        assert!(labels[4].children().any(|node| node.text() == Some("five")));
        assert!(labels[4].attribute("y").unwrap().parse::<f64>().unwrap() < y + height);
        let literal = render("flowchart TD\na(\"`The **cat**\n in the hat`\") --> b").unwrap();
        let literal_xml = roxmltree::Document::parse(&literal.svg).unwrap();
        let literal_node = literal_xml
            .descendants()
            .find(|node| node.attribute("data-node") == Some("a"))
            .unwrap();
        assert_eq!(
            literal_node
                .children()
                .filter(|node| node.has_tag_name("text"))
                .count(),
            2
        );
        assert!(literal_node
            .descendants()
            .any(
                |node| node.attribute("font-weight") == Some("bold") && node.text() == Some("cat")
            ));
        let labeled_graph = render(concat!(
            "flowchart LR\nsubgraph box[\"`**Heading**\nsecond row`\"]\n",
            "a -->|\"`*Label*\nedge text`\"| b\nend",
        ))
        .unwrap();
        let labeled_xml = roxmltree::Document::parse(&labeled_graph.svg).unwrap();
        for (attribute, group, role, label) in [
            ("data-group", "box", "font-weight", "Heading"),
            ("data-from", "a", "font-style", "Label"),
        ] {
            let element = labeled_xml
                .descendants()
                .find(|node| node.attribute(attribute) == Some(group))
                .unwrap();
            assert_eq!(
                element
                    .children()
                    .filter(|node| node.has_tag_name("text"))
                    .count(),
                2
            );
            assert!(element
                .descendants()
                .any(|node| node.attribute(role).is_some() && node.text() == Some(label)));
        }
        assert!(render("flowchart TD\na(\"`Unclosed\n label\") --> b").is_err());
        assert!(render("flowchart TD\nA[\"`[x](https://example.invalid/)`\"]").is_err());
    }

    #[test]
    fn mindmap_preserves_multiline_markdown_and_regular_labels() {
        let rendered = render(concat!(
            "mindmap\n  root((\"`**Root** in",
            "\na second line\nUnicode 🤓`\"))\n",
            "    child[\"`*first* &amp; second`\"]\n    Normal\n    legacy[One<BR />Two]",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&rendered.svg).unwrap();
        let nodes: Vec<_> = xml
            .descendants()
            .filter(|node| node.attribute("data-mermaid-node").is_some())
            .collect();
        assert_eq!(nodes.len(), 4);
        assert_eq!(
            nodes[0]
                .children()
                .filter(|n| n.has_tag_name("text"))
                .count(),
            3
        );
        assert!(nodes[0]
            .descendants()
            .any(|n| n.attribute("font-weight") == Some("bold") && n.text() == Some("Root")));
        assert!(nodes[0].descendants().any(|n| n.text() == Some("🤓")));
        assert!(nodes[1]
            .descendants()
            .any(|n| n.attribute("font-style") == Some("italic") && n.text() == Some("first")));
        assert!(nodes[2].children().any(|n| n.text() == Some("Normal")));
        assert_eq!(
            nodes[3]
                .children()
                .filter(|n| n.has_tag_name("text"))
                .count(),
            2
        );
        assert!(nodes[3]
            .descendants()
            .any(|n| n.has_tag_name("tspan") && n.text() == Some("Two")));
        assert!(render("mindmap\nRoot[\"`<script>no</script>`\"]").is_err());
    }

    #[test]
    fn flowchart_decodes_text_entities_as_inert_svg() {
        let diagram = render(concat!(
            "flowchart LR\nA[\"Quote #quot; & heart #9829;\"] -->|\"#lt;img#gt;\"| B\n",
            "B@{label: \"Space #169; #unknown; #65535;\"}",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        for label in ["Quote \" & heart ♥", "<img>", "Space © #unknown; #65535;"] {
            assert!(
                xml.descendants().any(|node| node.text() == Some(label)),
                "{label}"
            );
        }
        assert!(!xml.descendants().any(|node| node.has_tag_name("img")));
    }

    #[test]
    fn flowchart_joins_junction_edges_and_loops_to_the_drawn_circle() {
        let diagram = render("flowchart LR\nEntry --> J@{shape: junction}\nJ --> J").unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let dot = xml
            .descendants()
            .find(|node| node.has_tag_name("circle"))
            .unwrap();
        let coordinate = |name| dot.attribute(name).unwrap().parse::<f64>().unwrap();
        let (x, y, radius) = (coordinate("cx"), coordinate("cy"), coordinate("r"));
        for (from, last) in [("Entry", true), ("J", false)] {
            let path = xml
                .descendants()
                .find(|node| {
                    node.attribute("data-from") == Some(from)
                        && node.attribute("data-to") == Some("J")
                })
                .unwrap()
                .children()
                .find(|node| node.has_tag_name("path"))
                .unwrap()
                .attribute("d")
                .unwrap();
            let point = if last {
                path.split_whitespace().last().unwrap()
            } else {
                path.split_whitespace().next().unwrap()
            };
            let (px, py) = point[1..].split_once(',').unwrap();
            assert!(
                ((x - px.parse::<f64>().unwrap()).hypot(y - py.parse::<f64>().unwrap()) - radius)
                    .abs()
                    < 0.2
            );
        }
    }

    #[test]
    fn all_expanded_flowchart_shapes_render_and_keep_semantic_aliases() {
        for (shape, canonical) in [
            ("bang", "bang"),
            ("browser", "browser"),
            ("bucket", "bucket"),
            ("cloud", "cloud"),
            ("collate", "hourglass"),
            ("com-link", "bolt"),
            ("comment", "brace"),
            ("brace-r", "brace-r"),
            ("braces", "braces"),
            ("console", "console"),
            ("data-store", "datastore"),
            ("delay", "delay"),
            ("das", "h-cyl"),
            ("disk", "lin-cyl"),
            ("display", "curv-trap"),
            ("div-proc", "div-rect"),
            ("directory", "folder"),
            ("join", "fork"),
            ("internal-storage", "win-pane"),
            ("junction", "f-circ"),
            ("shaded-process", "lin-rect"),
            ("loop-limit", "notch-pent"),
            ("manual-file", "flip-tri"),
            ("manual-input", "sl-rect"),
            ("stacked-document", "docs"),
            ("procs", "st-rect"),
            ("odd", "odd"),
            ("flag", "flag"),
            ("person", "person"),
            ("start", "sm-circ"),
            ("stop", "fr-circ"),
            ("stored-data", "bow-rect"),
            ("summary", "cross-circ"),
            ("tagged-document", "tag-doc"),
            ("tagged-process", "tag-rect"),
            ("text", "text"),
        ] {
            let diagram = render(&format!(
                "flowchart LR\nLeft ----> A@{{shape: {shape}, label: \"Visible\"}}\nA --> Right"
            ))
            .unwrap();
            let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
            let node = xml
                .descendants()
                .find(|n| n.attribute("data-node") == Some("A"))
                .unwrap();
            let geometry = node
                .children()
                .find(|n| n.attribute("data-shape") == Some(canonical))
                .unwrap();
            assert_eq!(
                geometry.children().any(|child| child.is_element()),
                canonical != "text"
            );
            assert!(node
                .children()
                .any(|child| child.has_tag_name("text") && child.text() == Some("Visible")));
        }
    }

    #[test]
    fn flowchart_uses_configured_curves_and_spacing_with_edge_override() {
        let d = render(concat!(
            "---\nconfig:\n  htmlLabels: false\n  theme: forest\n  flowchart:\n",
            "    curve: bumpY\n    rankSpacing: 140\n    nodeSpacing: 80\n",
            "  themeVariables:\n    primaryColor: '#ace'\n---\n",
            "flowchart LR\nA --> B\nA natural@--> C\nB finish@--> D\n",
            "natural@{curve: natural}\nfinish@{curve: stepAfter}\nfinish@{curve: step}",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&d.svg).unwrap();
        let rect = |id| {
            xml.descendants()
                .find(|n| n.attribute("data-node") == Some(id))
                .unwrap()
                .children()
                .find(|n| n.has_tag_name("rect"))
                .unwrap()
        };
        let pos = |id, attr| rect(id).attribute(attr).unwrap().parse::<u32>().unwrap();
        assert_eq!(pos("B", "x") - pos("A", "x"), 280);
        assert_eq!(pos("C", "y") - pos("B", "y"), 138);
        assert_eq!(rect("A").attribute("fill"), Some("#ace"));
        assert!(xml
            .descendants()
            .any(|node| node.attribute("data-to") == Some("C")
                && node.attribute("data-curve") == Some("natural")));
        assert!(xml
            .descendants()
            .any(|n| n.attribute("data-to") == Some("B")
                && n.attribute("data-curve") == Some("bumpY")));
        assert!(xml
            .descendants()
            .any(|n| n.attribute("data-to") == Some("D")
                && n.attribute("data-curve") == Some("step")));
        assert!(render(
            "---\nconfig:\n  flowchart:\n    rankSpacing: -1\n---\nflowchart LR\nA --> B"
        )
        .is_err());
        assert!(render("---\nconfig:\n  htmlLabels: true\n---\nflowchart LR\nA --> B").is_err());
    }

    #[test]
    fn flow_collapses_nested_groups_and_retains_external_link_styles() {
        let rendered = render(concat!(
            "flowchart LR\nsubgraph parent [Outside box]\n",
            "subgraph inner [Collapsed stage]\nsecret --> first\n",
            "subgraph nested [Nested]\ninnerA --> innerB\nend\n",
            "first --> innerA\nnested@{view: collapsed}\nend\n",
            "inner@{view: collapsed}\nend\nparent@{view: expanded}\n",
            "Begin --> innerB\ninner --> Done\n",
            "linkStyle 4 stroke:red\nstyle inner fill:#bee",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&rendered.svg).unwrap();
        for id in ["secret", "first", "nested", "innerA", "innerB"] {
            assert!(xml
                .descendants()
                .all(|node| node.attribute("data-node") != Some(id)
                    && node.attribute("data-group") != Some(id)));
        }
        assert!(xml
            .descendants()
            .any(|node| node.attribute("data-group") == Some("parent")));
        let inner = xml
            .descendants()
            .find(|node| node.attribute("data-node") == Some("inner"))
            .unwrap();
        assert!(inner
            .children()
            .any(|node| node.attribute("fill") == Some("#bee")));
        assert!(inner
            .children()
            .any(|node| node.text() == Some("Collapsed stage")));
        let links: Vec<_> = xml
            .descendants()
            .filter(|node| node.attribute("data-from").is_some())
            .collect();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].attribute("data-from"), Some("Begin"));
        assert_eq!(links[0].attribute("data-to"), Some("inner"));
        assert_eq!(links[1].attribute("data-from"), Some("inner"));
        assert_eq!(links[1].attribute("data-to"), Some("Done"));
        assert!(links[1]
            .children()
            .any(|node| node.attribute("stroke") == Some("red")));
        assert!(
            render("flowchart\nsubgraph Empty [Empty group]\nend\nEmpty@{view: collapsed}").is_ok()
        );
        assert!(render("flowchart\nA@{view: collapsed}").is_err());
    }

    #[test]
    fn flow_links_preserve_minimum_rank_and_both_terminators() {
        let d = render(concat!(
            "flowchart LR\nA --> B\n",
            "A ----> |\"value | with { punctuation\"| C; A -...-> D\n",
            "A == Label ===> E\nB o--o Circle\nB x--x Cross\n",
            "F ~~~~ G\nC <---> H",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&d.svg).unwrap();
        let pos = |id| {
            xml.descendants()
                .find(|n| n.attribute("data-node") == Some(id))
                .unwrap()
                .children()
                .find(|n| n.has_tag_name("rect"))
                .unwrap()
                .attribute("x")
                .unwrap()
                .parse::<u32>()
                .unwrap()
        };
        let normal = pos("B") - pos("A");
        assert_eq!(pos("C") - pos("A"), 3 * normal);
        assert_eq!(pos("D") - pos("A"), 3 * normal);
        assert_eq!(pos("E") - pos("A"), 2 * normal);
        assert_eq!(pos("G") - pos("F"), 2 * normal);
        assert!(xml
            .descendants()
            .any(|n| n.text() == Some("value | with { punctuation")));
        let edge = |to| {
            xml.descendants()
                .find(|n| n.attribute("data-to") == Some(to))
                .unwrap()
        };
        assert_eq!(
            edge("Circle")
                .children()
                .filter(|n| n.has_tag_name("circle"))
                .count(),
            2
        );
        assert_eq!(
            edge("Cross")
                .children()
                .filter(|n| n.attribute("transform").is_some())
                .count(),
            2
        );
        assert_eq!(
            edge("H")
                .children()
                .filter(|n| n.attribute("transform").is_some())
                .count(),
            2
        );
        assert!(xml
            .descendants()
            .all(|n| n.attribute("data-to") != Some("G")));
        assert!(render("flowchart\nA-->B").is_ok());
        assert!(render(&format!("flowchart TD\nA {}> B", "-".repeat(34))).is_err());
    }

    #[test]
    fn flowchart_renders_metadata_shapes_grouped_and_decorated_edges() {
        let diagram = render(concat!(
            "flowchart LR\naccTitle: Queue & jobs\naccDescr {\nSubject <object>\n}\n",
            "A@{shape: card, label: \"data, jobs\"}\nC(((Queue)))\n",
            "A & B --> C & D\nC curve1@-->|Unpaired { brace| E --> G\n",
            "curve1@{curve: step}\nstyle curve1 stroke:red\nD ~~~ F",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let root = xml.root_element();
        assert_eq!(
            root.children()
                .find(|node| node.has_tag_name("title"))
                .unwrap()
                .text(),
            Some("Queue & jobs")
        );
        assert_eq!(
            root.children()
                .find(|node| node.has_tag_name("desc"))
                .unwrap()
                .text(),
            Some("Subject <object>")
        );
        assert_eq!(
            xml.descendants()
                .filter(|node| node.attribute("data-from").is_some())
                .count(),
            6
        );
        let edge = xml
            .descendants()
            .find(|node| node.attribute("data-edge-id") == Some("curve1"))
            .unwrap();
        assert_eq!(edge.attribute("data-curve"), Some("step"));
        let path = edge
            .children()
            .find(|node| node.has_tag_name("path"))
            .unwrap();
        assert_eq!(path.attribute("stroke"), Some("red"));
        assert_eq!(path.attribute("d").unwrap().matches(" L").count(), 3);
        assert!(edge
            .children()
            .any(|node| node.text() == Some("Unpaired { brace")));
        assert_eq!(
            xml.descendants()
                .find(|node| node.attribute("data-node") == Some("C"))
                .unwrap()
                .children()
                .filter(|node| node.has_tag_name("circle"))
                .count(),
            2
        );
        assert!(xml
            .descendants()
            .any(|node| node.attribute("data-node") == Some("F")));
        assert!(xml
            .descendants()
            .any(|node| node.text() == Some("data, jobs")));
        assert!(render("flowchart LR\nA e@--> B\nB e@--> C").is_err());
        assert!(render("flowchart LR\nA --> B\nmissing@{curve: step}").is_err());
    }

    #[test]
    fn sequence_preserves_fragments_activations_lifetimes_and_exact_arrow_styles() {
        let diagram = render(concat!(
            "sequenceDiagram\naccTitle: Queue test\naccDescr {\nThreads & roles\n}\n",
            "autonumber 5 0.5\nbox #eef Backend\nactor C as Client\n",
            "participant A-xRay@{type: control, alias: \"API, worker\"}\nend\n",
            "loop Poll every day\nC->>+A-xRay: Start<br/>next line\nC->>+A-xRay: Nested\n",
            "alt Ready\nA-xRay-->>-C: Response\nelse Waiting\nA-xRay-->>-C: Pending\nend\nend\n",
            "critical Commit\nC<<->>A-xRay: Exchange\noption Abort\nC--xA-xRay: Failure\nend\n",
            "par First\nC->A-xRay: Plain\nand Second\nA-xRay()->>()C: Center\nend\n",
            "rect rgba(255,240,0,0.3)\ncreate participant S@{type: database}\nA-xRay->>S: Create\n",
            "Note over S: Read<br/>write\nA-xRay-)S: Async\ndestroy S\nS-->>A-xRay: Close\nend",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            xml.root_element().attribute("data-mermaid-kind"),
            Some("sequence")
        );
        let message = |text: &str| {
            xml.descendants()
                .find(|node| {
                    node.attribute("data-message").is_some()
                        && node
                            .descendants()
                            .any(|child| child.text().is_some_and(|label| label.ends_with(text)))
                })
                .unwrap()
        };
        let plain = message("Plain")
            .children()
            .find(|n| n.has_tag_name("line"))
            .unwrap();
        assert!(
            plain.attribute("marker-start").is_none() && plain.attribute("marker-end").is_none()
        );
        let exchange = message("Exchange")
            .children()
            .find(|n| n.has_tag_name("line"))
            .unwrap();
        assert!(
            exchange.attribute("marker-start").is_some()
                && exchange.attribute("marker-end").is_some()
        );
        assert_eq!(
            message("Failure")
                .children()
                .find(|n| n.has_tag_name("line"))
                .unwrap()
                .attribute("marker-end"),
            Some("url(#head-cross)")
        );
        for semantic in [
            "data-fragment=\"loop\"",
            "data-fragment=\"alt\"",
            "data-fragment=\"critical\"",
            "data-fragment=\"par\"",
            "data-fragment=\"rect\"",
            "data-sequence-divider=\"true\"",
            "data-activation-depth=\"1\"",
            "data-message=\"create\"",
            "data-message=\"destroy\"",
            "data-destruction=\"true\"",
            "data-participant-box=\"true\"",
            "data-role=\"control\"",
            "data-central=\"from\"",
            "data-central=\"to\"",
            "5.5: Nested",
            "<desc>Threads &amp; roles</desc>",
            "fill=\"#fff0004d\"",
            "<tspan",
        ] {
            assert!(diagram.svg.contains(semantic), "{semantic}");
        }
        for bad in [
            "sequenceDiagram\nparticipant A\nand no block",
            "sequenceDiagram\nA->>B: Message\ndeactivate A",
            "sequenceDiagram\ncreate actor A\nC->>B: Wrong creation",
            "sequenceDiagram\nA->>B: Hello\ndestroy B\nB->>A: exit\nA->>B: too late",
            "sequenceDiagram\nrect url(https://example.invalid)\nA->>B: Message\nend",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reports_unsupported_and_malformed_sources() {
        for source in [
            "flowchart TB\nA[あ",
            "graph TD\nA[\u{fffe}]",
            "sequenceDiagram\nNote at A: unsupported",
            "%%{init: arbitrary}%%\nflowchart LR\nA --> B",
            "unknownMermaidDiagram\nExample",
        ] {
            assert!(render(source).is_err(), "{source}");
        }
    }

    #[test]
    fn relational_diagrams_preserve_nodes_members_and_unicode_text() {
        for (source, kind, expected) in [
            (
                "stateDiagram-v2\ndirection LR\n[*] --> S\nstate \"処理中 <state>\" as S\nS --> S: retry\nS --> [*]: finish",
                "state",
                ["処理中", "retry", "finish"],
            ),
            (
                "classDiagram\nclass Car[\"電気自動車\"] {\n<<service>>\n+String model\n+charge(amount) bool\n}\nCar \"1\" o-- \"*\" Part : uses",
                "class",
                ["電気自動車", "charge(amount)", "uses"],
            ),
            (
                "erDiagram\nCUSTOMER ||--o{ ORDER : \"places\"\nCUSTOMER {\nstring id PK\n}\nORDER {\nint key PK\n}",
                "entity-relationship",
                ["CUSTOMER", "string id PK", "places"],
            ),
            (
                "mindmap\n  root((企画))\n    A[設計]\n      最初\n    B(実装)",
                "mindmap",
                ["企画", "最初", "実装"],
            ),
        ] {
            let rendered = render(source).expect(source);
            let xml = roxmltree::Document::parse(&rendered.svg).unwrap();
            assert_eq!(xml.root_element().attribute("data-mermaid-kind"), Some(kind));
            assert!(!rendered.svg.contains("<state>"));
            for label in expected {
                assert!(rendered.svg.contains(label), "{label}");
            }
            assert!(xml.descendants().all(|node| node.attribute("href").is_none()));
        }
    }

    #[test]
    fn infographic_diagrams_preserve_values_and_text() {
        let diagrams = [
            ("pie showData title 投票\n\"Alpha\" : 9\n\"B & C\" : 1", "B &amp; C"),
            ("timeline\nsection Early\n2024 : Start : Plan\n : Build", "Build"),
            ("journey\nsection First day\nOpen : 5 : User, Team", "data-score=\"5\""),
            ("gantt\ntitle Release\ndateFormat YYYY-MM-DD\nStart :done, first, 2024-02-28, 2d\nSend :after first, 2d", "2024-02-28"),
        ];
        for (source, expected) in diagrams {
            let rendered = render(source).expect(source);
            assert!(rendered.svg.contains(expected), "{expected}");
            let doc = roxmltree::Document::parse(&rendered.svg).unwrap();
            assert_eq!(doc.root_element().tag_name().name(), "svg");
        }
    }

    #[test]
    fn composite_state_and_side_notes_render_with_a_safe_front_matter_title() {
        let rendered = render(
            "---\ntitle: State <Overview>\n---\nstateDiagram-v2\n[*] --> Working\nstate Working {\n [*] --> Running\n Running --> [*]\n}\nnote right of Working : Side note\nWorking --> [*]"
        ).unwrap();
        assert!(rendered.svg.contains("State &lt;Overview&gt;"));
        assert!(rendered.svg.contains("Running"));
        assert!(rendered.svg.contains("Side note"));
        let doc = roxmltree::Document::parse(&rendered.svg).unwrap();
        assert_eq!(
            doc.descendants()
                .filter(|node| node.has_tag_name("svg"))
                .count(),
            2
        );
        assert!(render("---\nconfig: bad\n---\nflowchart LR\nA --> B").is_err());
        assert!(render("stateDiagram-v2\nstate Broken {\nA --> B").is_err());
    }

    #[test]
    fn gantt_keeps_exclusive_dates_and_resolves_working_days_and_dependencies() {
        let rendered = render(
            "gantt\nexcludes weekends\nFirst :crit, done, a, 2024-03-01, 2d\nSecond :b, 2024-03-04, 2024-03-06\nThird :c, after a b, 24h\nEarlier :d, 2024-02-28, until a b\nNext :1d",
        ).unwrap();
        let doc = roxmltree::Document::parse(&rendered.svg).unwrap();
        let date = |key, boundary| {
            doc.descendants()
                .find(|node| node.attribute("data-task") == Some(key))
                .unwrap()
                .attribute(boundary)
                .unwrap()
                .parse::<i64>()
                .unwrap()
        };
        assert_eq!(date("a", "data-end-day") - date("a", "data-start-day"), 4);
        assert_eq!(date("b", "data-end-day"), date("c", "data-start-day"));
        assert_eq!(date("a", "data-start-day"), date("d", "data-end-day"));
        assert!(rendered.svg.contains("data-excluded=\"true\""));
        assert!(rendered.svg.contains("class=\"task done critical\""));
        assert!(render("gantt\nUnanchored :1d").is_err());
        assert!(render("gantt\nSelf :self, after self, 1d").is_err());
    }

    #[test]
    fn gantt_distinguishes_the_scheduled_end_and_bar_end_over_excluded_days() {
        let diagram = render(concat!(
            "gantt\nexcludes weekends\nFriday :a, 2024-03-01, 1d\nSequential :1d\n",
            "Next :b, after a, 1d\nFixed :f, 2024-03-01, 2024-03-02\n",
            "After Fixed :h, after f, 1d\nAnchor :anchor, 2024-03-02, 0d\n",
            "Until :u, 2024-03-01, until anchor",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let tasks: Vec<_> = doc
            .descendants()
            .filter(|node| node.attribute("data-start-day").is_some())
            .collect();
        let scheduled: Vec<_> = tasks
            .iter()
            .map(|node| {
                (
                    node.attribute("data-task").unwrap_or(""),
                    node.attribute("data-start-day").unwrap(),
                    node.attribute("data-end-day").unwrap(),
                    node.attribute("data-render-end-day").unwrap(),
                )
            })
            .collect();
        assert_eq!(
            scheduled,
            [
                ("a", "19783", "19786", "19784"),
                ("", "19786", "19787", "19787"),
                ("b", "19786", "19787", "19787"),
                ("f", "19783", "19784", "19784"),
                ("h", "19784", "19786", "19785"),
                ("anchor", "19784", "19784", "19784"),
                ("u", "19783", "19786", "19784"),
            ]
        );
        let width = |index: usize| {
            tasks[index]
                .first_element_child()
                .unwrap()
                .attribute("width")
                .unwrap()
        };
        assert_eq!(width(0), width(2));
    }

    #[test]
    fn gantt_calendar_respects_the_iso_manual_end_bypass_and_inclusions() {
        let diagram = render(concat!(
            "gantt\nexcludes weekends\ninclusiveEndDates\ndateFormat YYYY-DD-MM\n",
            "Manual :m, 2024-01-03, 2024-01-03",
        ))
        .unwrap();
        assert!(diagram.svg.contains(
            "data-task=\"m\" data-start-day=\"19783\" data-end-day=\"19784\" data-render-end-day=\"19784\""
        ));
        for (inclusion, expected) in [("", "19786"), ("includes 02-03-2024\n", "19784")] {
            let source = format!(
                "gantt\ndateFormat DD-MM-YYYY\nexcludes weekends\n{inclusion}Custom :c, 01-03-2024, 02-03-2024"
            );
            let diagram = render(&source).unwrap();
            assert!(diagram.svg.contains(&format!(
                "data-task=\"c\" data-start-day=\"19783\" data-end-day=\"{expected}\" data-render-end-day=\"19784\""
            )));
        }
        assert!(render(concat!(
            "gantt\nexcludes monday, tuesday, wednesday, thursday, friday, saturday, sunday\n",
            "Impossible :a, 2024-03-01, 1d",
        ))
        .is_err());
    }

    #[test]
    fn gantt_applies_custom_dates_to_tasks_and_both_calendar_date_forms() {
        let diagram = render(concat!(
            "gantt\nexcludes weekends, 01-03-2024, 2024-03-04\nincludes 02-03-2024\n",
            "axisFormat %a %d/%m %%<&\ntickInterval 1week\nweekday saturday\n",
            "First :a, 29-02-2024, 3d\nSecond :b, after a, 08-03-2024\n",
            "dateFormat DD-MM-YYYY",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let task = |id| {
            doc.descendants()
                .find(|node| node.attribute("data-task") == Some(id))
                .unwrap()
        };
        assert_eq!(task("a").attribute("data-start-day"), Some("19782"));
        assert_eq!(task("a").attribute("data-end-day"), Some("19788"));
        assert_eq!(task("b").attribute("data-start-day"), Some("19788"));
        assert_eq!(task("b").attribute("data-end-day"), Some("19790"));
        let grid: Vec<_> = doc
            .descendants()
            .filter_map(|node| node.attribute("data-tick-day"))
            .collect();
        assert_eq!(grid, ["19784"]);
        assert!(doc
            .descendants()
            .any(|node| node.text() == Some("Sat 02/03 %<&")));
        assert!(diagram.svg.contains("%&lt;&amp;"));
    }

    #[test]
    fn gantt_accepts_compact_and_named_dates_and_bounds_custom_ticks() {
        for (source, needle) in [
            (
                "gantt\ndateFormat D/MMM/YY\naxisFormat %Y-Q%q\ntickInterval 2day\nA :a, 9/feb/24, 14/Feb/24",
                "2024-Q1",
            ),
            (
                "gantt\ndateFormat YYYYMMDD\naxisFormat %B\ntickInterval 2month\nA :a, 20240301, 20240701",
                "May",
            ),
        ] {
            let diagram = render(source).unwrap();
            let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
            assert_eq!(
                doc.descendants()
                    .filter(|node| node.attribute("data-tick-day").is_some())
                    .count(),
                3,
            );
            assert!(doc.descendants().any(|node| node.text() == Some(needle)));
        }
        for invalid in [
            "gantt\ndateFormat DD-MM-YYYY\nA :29-02-2023, 1d",
            "gantt\ndateFormat YYYY-MM-MM\nA :2024-02-02, 1d",
            "gantt\naxisFormat %Y%\nA :2024-02-02, 1d",
            "gantt\nweekday whatever\nA :2024-02-02, 1d",
            "gantt\ntickInterval 0day\nA :2024-02-02, 1d",
            "gantt\ntickInterval 1day\nA :2024-02-02, 241d",
        ] {
            assert!(render(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn gantt_renders_clock_only_tasks_milestones_and_subdaily_ticks() {
        let diagram = render(concat!(
            "gantt\ndateFormat HH:mm\naxisFormat %H:%M\ntickInterval 5minute\n",
            "Initial milestone :milestone, first, 17:49, 2m\n",
            "Task A :a, after first, 10m\n",
            "Task B :5m\n",
            "Final milestone :milestone, last, 18:08, 4m",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let tasks: Vec<_> = doc
            .descendants()
            .filter(|node| node.attribute("data-start-ms").is_some())
            .collect();
        let time = |index: usize, attr| {
            tasks[index]
                .attribute(attr)
                .unwrap()
                .parse::<i64>()
                .unwrap()
        };
        assert_eq!(time(0, "data-start-ms"), (17 * 60 + 49) * 60_000);
        assert_eq!(time(0, "data-end-ms") - time(0, "data-start-ms"), 120_000);
        assert_eq!(time(1, "data-start-ms"), time(0, "data-end-ms"));
        assert_eq!(time(2, "data-start-ms"), time(1, "data-end-ms"));
        let ticks: Vec<_> = doc
            .descendants()
            .filter_map(|node| node.attribute("data-tick-ms"))
            .map(|value| value.parse::<i64>().unwrap() / 60_000)
            .collect();
        assert_eq!(ticks, [1070, 1075, 1080, 1085, 1090]);
        assert!(doc.descendants().any(|node| node.text() == Some("17:50")));
        assert!(doc.descendants().any(|node| node.text() == Some("18:12")));
        assert_eq!(
            tasks[0].first_element_child().unwrap().tag_name().name(),
            "polygon"
        );
        let milestone_x: f64 = tasks[0]
            .first_element_child()
            .unwrap()
            .attribute("points")
            .unwrap()
            .split_once(',')
            .unwrap()
            .0
            .parse()
            .unwrap();
        let task_x: f64 = tasks[1]
            .first_element_child()
            .unwrap()
            .attribute("x")
            .unwrap()
            .parse()
            .unwrap();
        assert!(milestone_x > 170.0 && milestone_x < task_x);
    }

    #[test]
    fn gantt_keeps_the_local_clock_when_the_working_calendar_moves_an_end() {
        let diagram = render(concat!(
            "gantt\ndateFormat YYYY-MM-DD[T]HH:mm:ss.SSS\nexcludes weekends\n",
            "axisFormat %Y-%m-%d %H:%M:%S.%L\ntickInterval 1day\n",
            "Build :a, 2024-03-01T10:30:00.250, 1d\n",
            "Review :b, after a, 90.5m\n",
            "Prepare :c, 2024-03-04T09:00:00.500, until b",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let time = |id, attr| {
            doc.descendants()
                .find(|node| node.attribute("data-task") == Some(id))
                .unwrap()
                .attribute(attr)
                .unwrap()
                .parse::<i64>()
                .unwrap()
        };
        let start = 19783 * 86_400_000 + (10 * 60 + 30) * 60_000 + 250;
        assert_eq!(time("a", "data-start-ms"), start);
        assert_eq!(time("a", "data-render-end-ms"), start + 86_400_000);
        assert_eq!(time("a", "data-end-ms"), start + 3 * 86_400_000);
        assert_eq!(time("b", "data-start-ms"), time("a", "data-end-ms"));
        assert_eq!(
            time("b", "data-end-ms") - time("b", "data-start-ms"),
            5_430_000
        );
        assert_eq!(time("c", "data-end-ms"), time("b", "data-start-ms"));
        assert!(diagram.svg.contains("2024-03-04 12:00:30.250"));
        assert!(diagram.svg.contains("data-excluded=\"true\""));
    }

    #[test]
    fn gantt_normalizes_explicit_offsets_to_utc_and_preserves_millisecond_precision() {
        let diagram = render(concat!(
            "gantt\ndateFormat YYYY-MM-DD[T]HH:mm:ss.SSSZ\n",
            "axisFormat %Y-%m-%d %X.%L %Z\ntickInterval 250millisecond\n",
            "Offset :a, 2024-02-29T23:00:00.125-02:00, 2024-03-01T01:00:00.625Z\n",
            "Next :b, after a, 250ms",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert!(diagram.svg.contains("2024-03-01 01:00:00.125 +0000"));
        assert!(diagram.svg.contains("2024-03-01 01:00:00.875 +0000"));
        let ticks: Vec<_> = doc
            .descendants()
            .filter_map(|node| node.attribute("data-tick-ms"))
            .map(|value| value.parse::<i64>().unwrap() % 1_000)
            .collect();
        assert_eq!(ticks, [250, 500, 750]);
    }

    #[test]
    fn gantt_supports_twelve_hour_labels_and_resets_clock_intervals_at_each_hour() {
        let diagram = render(concat!(
            "gantt\ndateFormat hh:mm A\naxisFormat %I:%M %p\ntickInterval 13minute\n",
            "Task :a, 11:50 AM, 12:15 PM",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let ticks: Vec<_> = doc
            .descendants()
            .filter_map(|node| node.attribute("data-tick-ms"))
            .map(|value| value.parse::<i64>().unwrap() / 60_000)
            .collect();
        assert_eq!(ticks, [11 * 60 + 52, 12 * 60, 12 * 60 + 13]);
        assert!(diagram.svg.contains("11:50 AM"));
        assert!(diagram.svg.contains("12:15 PM"));
        let dated = render("gantt\nShort :a, 2024-03-01, 1.5h\nNext :b, after a, 30m").unwrap();
        assert!(dated.svg.contains("data-start-ms="));
        assert!(dated.svg.contains("2024-03-01 02:00"));
    }

    #[test]
    fn gantt_parses_unix_seconds_and_milliseconds_across_multiple_utc_days() {
        for (format, first, boundary, end) in [
            ("X", "-0.125", "86400", "+172800.375"),
            ("x", "-125", "86400000", "+172800375"),
        ] {
            let source = format!(
                "gantt\ndateFormat {format}\nFirst :a, {first}, {boundary}\nLast :b, after a, {end}"
            );
            let diagram = render(&source).unwrap();
            assert_eq!(render(&source).unwrap().svg, diagram.svg);
            let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
            let task = |id| {
                doc.descendants()
                    .find(|node| node.attribute("data-task") == Some(id))
                    .unwrap()
            };
            assert_eq!(task("a").attribute("data-start-ms"), Some("-125"));
            assert_eq!(task("a").attribute("data-start-day"), Some("-1"));
            assert_eq!(task("a").attribute("data-end-ms"), Some("86400000"));
            assert_eq!(task("b").attribute("data-start-ms"), Some("86400000"));
            assert_eq!(task("b").attribute("data-end-ms"), Some("172800375"));
            let ticks: Vec<_> = doc
                .descendants()
                .filter_map(|node| node.attribute("data-tick-ms"))
                .collect();
            assert_eq!(
                ticks,
                ["0", "43200000", "86400000", "129600000", "172800000"]
            );
            assert!(diagram.svg.contains("1969-12-31 23:59:59.875"));
            assert!(diagram.svg.contains("1970-01-03 00:00:00.375"));
        }
    }

    #[test]
    fn gantt_formats_and_aligns_pre_epoch_ticks_without_truncating_toward_zero() {
        let diagram = render(concat!(
            "gantt\ndateFormat X\naxisFormat %Q|%s|%f|%Z\ntickInterval 250millisecond\n",
            "Before :a, -1.125, -0.125\nAcross :b, after a, 0.125",
        ))
        .unwrap();
        assert!(diagram.svg.contains("-1125|-2|875000|+0000"));
        assert!(diagram.svg.contains("125|0|125000|+0000"));
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let ticks: Vec<_> = doc
            .descendants()
            .filter_map(|node| node.attribute("data-tick-ms"))
            .collect();
        assert_eq!(ticks, ["-1000", "-750", "-500", "-250", "0"]);
    }

    #[test]
    fn gantt_axis_formats_iso_weeks_and_preserves_d3_padding_in_svg() {
        let diagram = render(concat!(
            "gantt\ndateFormat YYYY-MM-DD[T]HH:mm:ss.SSS\ntickInterval 1day\n",
            "axisFormat %G-W%V-%u|%g|%Y-%-m-%_d|%e|%0e|%-H:%_M:%S.%-L|%-f|%_f|%0f|%%\n",
            "Across :a, 2021-01-01T05:06:07.005, 2021-01-04T05:06:07.000",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let labels: Vec<_> = doc
            .descendants()
            .filter(|node| node.has_tag_name(("http://www.w3.org/2000/svg", "text")))
            .filter(|node| matches!(node.attribute("font-size"), Some("10" | "11")))
            .collect();
        assert_eq!(labels.len(), 5);
        assert!(labels.iter().all(|node| {
            node.attribute(("http://www.w3.org/XML/1998/namespace", "space")) == Some("preserve")
        }));
        let text: Vec<_> = labels.iter().filter_map(|node| node.text()).collect();
        assert_eq!(
            text,
            [
                "2020-W53-6|20|2021-1- 2| 2|02|0: 0:00.0|0000|  0000|000000|%",
                "2020-W53-7|20|2021-1- 3| 3|03|0: 0:00.0|0000|  0000|000000|%",
                "2021-W01-1|21|2021-1- 4| 4|04|0: 0:00.0|0000|  0000|000000|%",
                "2020-W53-5|20|2021-1- 1| 1|01|5: 6:07.5|5000|  5000|005000|%",
                "2021-W01-1|21|2021-1- 4| 4|04|5: 6:07.0|0000|  0000|000000|%",
            ]
        );
        for format in ["%_", "%-", "%0", "%_z", "%_0d"] {
            let source = format!("gantt\naxisFormat {format}\nA :2021-01-01, 1d");
            assert!(matches!(
                render(&source),
                Err("Unsupported Gantt axisFormat")
            ));
        }
    }

    #[test]
    fn gantt_calendar_durations_clamp_month_days_and_keep_clock_time() {
        let diagram = render(concat!(
            "gantt\ndateFormat YYYY-MM-DD[T]HH:mm\n",
            "Clamp :a, 2024-01-31T09:15, 1M\n",
            "Year :b, after a, 1.75y\n",
            "Month :c, after b, 1.9M",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        for (id, start, end) in [
            ("a", "1706692500000", "1709198100000"),
            ("b", "1709198100000", "1740734100000"),
            ("c", "1740734100000", "1743153300000"),
        ] {
            let task = doc
                .descendants()
                .find(|node| node.attribute("data-task") == Some(id))
                .unwrap();
            assert_eq!(task.attribute("data-start-ms"), Some(start));
            assert_eq!(task.attribute("data-end-ms"), Some(end));
        }
        let with_exclusion = render(concat!(
            "gantt\ndateFormat YYYY-MM-DD[T]HH:mm\nexcludes 2024-02-02\n",
            "Clamp :a, 2024-01-31T09:15, 1M",
        ))
        .unwrap();
        assert!(with_exclusion.svg.contains("data-end-ms=\"1709284500000\""));
        assert!(matches!(
            render("gantt\nA :2024-01-01, 100y"),
            Err("Gantt task spans too many days")
        ));
        assert!(matches!(
            render("gantt\nA :9999-12-31, 1M"),
            Err("Gantt task end is outside the valid date range")
        ));
    }

    #[test]
    fn gantt_declines_unsupported_unix_timestamp_syntax() {
        for (format, start) in [
            ("x", "0.25"),
            ("X", "0.0001"),
            ("X", "1e2"),
            ("X", "9223372036854775807"),
            ("x", "9223372036854775807"),
        ] {
            let source = format!("gantt\ndateFormat {format}\nA :{start}, 1ms");
            assert!(matches!(
                render(&source),
                Err("Gantt start needs a date or time matching dateFormat or after")
            ));
        }
        assert!(matches!(
            render("gantt\ndateFormat X Z\nA :0, 1ms"),
            Err("Unsupported Gantt dateFormat")
        ));
    }

    #[test]
    fn gantt_rejects_invalid_times_offsets_and_excessive_subdaily_ticks() {
        for invalid in [
            "gantt\ndateFormat HH:mm\nA :24:00, 1m",
            "gantt\ndateFormat hh:mm A\nA :00:00 PM, 1m",
            "gantt\ndateFormat HH:mm\nA :10:60, 1m",
            "gantt\ndateFormat HH:mm:ss\nA :01:00:60, 1m",
            "gantt\ndateFormat YYYY-MM-DDTHH:mmZ\nA :2024-02-29T05:45+04:99, 1m",
            "gantt\ndateFormat HH:mm\ntickInterval 1millisecond\nA :17:49, 1d",
            "gantt\ndateFormat HH:mm\nA :18:01, 17:59",
            "gantt\ndateFormat HH:mm\nexcludes weekends\nA :17:49, 1m",
        ] {
            assert!(render(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn gantt_named_zone_skips_spring_clock_ticks_and_keeps_elapsed_hours() {
        let diagram = render(concat!(
            "gantt\ntimezone America/New_York\ndateFormat YYYY-MM-DD[T]HH:mm\n",
            "axisFormat %H:%M|%Z|%Q\ntickInterval 1hour\n",
            "Spring :a, 2024-03-10T00:30, 3h",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-timezone"),
            Some("America/New_York")
        );
        let task = doc
            .descendants()
            .find(|n| n.attribute("data-task") == Some("a"))
            .unwrap();
        assert_eq!(task.attribute("data-start-ms"), Some("1710048600000"));
        assert_eq!(task.attribute("data-end-ms"), Some("1710059400000"));
        let labels: Vec<_> = doc
            .descendants()
            .filter(|n| n.attribute("font-size") == Some("10"))
            .filter_map(|n| n.text())
            .collect();
        assert_eq!(
            labels,
            [
                "01:00|-0500|1710050400000",
                "03:00|-0400|1710054000000",
                "04:00|-0400|1710057600000",
            ]
        );
    }

    #[test]
    fn gantt_named_zone_repeats_fall_ticks_and_honors_explicit_offsets() {
        let diagram = render(concat!(
            "gantt\ntimezone America/New_York\ndateFormat YYYY-MM-DD[T]HH:mmZ\n",
            "tickInterval 1hour\n",
            "Fall :a, 2024-11-03T00:30-04:00, 2024-11-03T02:30-05:00\n",
            "Earlier :b, 2024-11-03T01:30-04:00, 1ms\n",
            "Later :c, 2024-11-03T01:30-05:00, 1ms",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let ticks: Vec<_> = doc
            .descendants()
            .filter_map(|n| n.attribute("data-tick-ms"))
            .collect();
        assert_eq!(ticks, ["1730610000000", "1730613600000", "1730617200000"]);
        let labels: Vec<_> = doc
            .descendants()
            .filter(|n| n.attribute("font-size") == Some("10"))
            .filter_map(|n| n.text())
            .collect();
        assert_eq!(labels, ["01:00 -0400", "01:00 -0500", "02:00 -0500"]);
        for (id, instant) in [("b", "1730611800000"), ("c", "1730615400000")] {
            let task = doc
                .descendants()
                .find(|n| n.attribute("data-task") == Some(id))
                .unwrap();
            assert_eq!(task.attribute("data-start-ms"), Some(instant));
        }
    }

    #[test]
    fn gantt_named_zone_rejects_unqualified_gaps_folds_and_unknown_zones() {
        for (task, error) in [
            (
                "Gap :2024-03-10T02:30, 1h",
                "Gantt local time does not exist in its timezone; supply a numeric UTC offset",
            ),
            (
                "Gap end :2024-03-10T00:30, 2024-03-10T02:30",
                "Gantt local time does not exist in its timezone; supply a numeric UTC offset",
            ),
            (
                "Fold :2024-11-03T01:30, 1h",
                "Gantt local time is ambiguous in its timezone; supply a numeric UTC offset",
            ),
        ] {
            let source =
                format!("gantt\ntimezone America/New_York\ndateFormat YYYY-MM-DD[T]HH:mm\n{task}");
            assert_eq!(render(&source).err(), Some(error));
        }
        for (source, expected) in [
            (
                "gantt\ntimezone Mars/Olympus\nA :2024-03-10, 1d",
                "Gantt timezone needs an IANA time zone name",
            ),
            (
                "gantt\ntimezone /etc/localtime\nA :2024-03-10, 1d",
                "Gantt timezone needs an IANA time zone name",
            ),
            (
                "gantt\ntimezone America/New_York\ntimezone UTC\nA :2024-03-10, 1d",
                "Duplicate Gantt timezone directive",
            ),
            (
                "gantt\ntimezone America/New_York\ndateFormat HH:mm\nA :01:30, 1h",
                "Gantt timezone requires dates or Unix timestamps",
            ),
        ] {
            assert_eq!(render(source).err(), Some(expected));
        }
    }

    #[test]
    fn gantt_named_zone_keeps_calendar_durations_and_working_days_local() {
        let diagram = render(concat!(
            "gantt\ntimezone America/New_York\ndateFormat YYYY-MM-DD[T]HH:mm\n",
            "Day :a, 2024-03-09T12:00, 1d\n",
            "Elapsed :b, 2024-03-09T12:00, 24h\n",
            "Month :c, 2024-03-09T12:00, 1M\n",
            "Generated gap :d, 2024-03-09T02:30, 1d",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        for (id, end) in [
            ("a", "1710086400000"),
            ("b", "1710090000000"),
            ("c", "1712678400000"),
            ("d", "1710055800000"),
        ] {
            let task = doc
                .descendants()
                .find(|n| n.attribute("data-task") == Some(id))
                .unwrap();
            assert_eq!(task.attribute("data-end-ms"), Some(end));
        }
        let workdays = render(concat!(
            "gantt\ntimezone America/New_York\ndateFormat YYYY-MM-DD[T]HH:mm\n",
            "excludes weekends\ntickInterval 1day\n",
            "Friday :a, 2024-03-08T12:00, 1d",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&workdays.svg).unwrap();
        let task = doc
            .descendants()
            .find(|n| n.attribute("data-task") == Some("a"))
            .unwrap();
        assert_eq!(task.attribute("data-end-ms"), Some("1710172800000"));
        assert_eq!(task.attribute("data-render-end-ms"), Some("1710003600000"));
        let midnight_ticks: Vec<_> = doc
            .descendants()
            .filter_map(|n| n.attribute("data-tick-ms"))
            .collect();
        assert_eq!(
            midnight_ticks,
            ["1709960400000", "1710046800000", "1710129600000"]
        );
        let shaded: Vec<_> = doc
            .descendants()
            .filter(|n| n.attribute("data-excluded") == Some("true"))
            .map(|n| (n.attribute("x").unwrap(), n.attribute("width").unwrap()))
            .collect();
        assert_eq!(shaded, [("245.4", "163.3"), ("408.7", "131.9")]);
    }

    #[test]
    fn gantt_named_zone_projects_unix_instants_and_accepts_dateline_changes() {
        let epoch = render(concat!(
            "gantt\ntimezone America/New_York\ndateFormat x\n",
            "axisFormat %Y-%m-%d %H:%M %Z|%Q\nTask :a, 0, 1h",
        ))
        .unwrap();
        assert!(epoch.svg.contains("1969-12-31 19:00 -0500|0"));
        assert!(epoch.svg.contains("data-start-day=\"-1\""));
        let dateline = render(concat!(
            "gantt\ntimezone Pacific/Apia\ndateFormat YYYY-MM-DD[T]HH:mm\n",
            "excludes 2011-12-30\nTask :a, 2011-12-29T12:00, 2d",
        ))
        .unwrap();
        assert!(dateline
            .svg
            .contains("data-start-ms=\"1325196000000\" data-end-ms=\"1325282400000\""));
        assert!(!dateline.svg.contains("data-excluded=\"true\""));
    }

    #[test]
    fn gantt_named_zone_places_day_tick_at_first_real_time_when_midnight_is_skipped() {
        let diagram = render(concat!(
            "gantt\ntimezone America/Sao_Paulo\ntickInterval 1day\n",
            "axisFormat %Y-%m-%d %H:%M %Z\nTask :a, 2018-11-03, 2018-11-05",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let labels: Vec<_> = doc
            .descendants()
            .filter(|n| n.attribute("font-size") == Some("10"))
            .filter_map(|n| n.text())
            .collect();
        assert_eq!(
            labels,
            [
                "2018-11-03 00:00 -0300",
                "2018-11-04 01:00 -0200",
                "2018-11-05 00:00 -0200",
            ]
        );
    }

    #[test]
    fn gantt_named_zone_uses_first_calendar_occurrence_of_havana_midnight() {
        let labels = |interval: &str, start: &str, end: &str| {
            let source = format!(
                "gantt\ntimezone America/Havana\ndateFormat YYYY-MM-DD[T]HH:mmZ\n\
                 axisFormat %Y-%m-%d %H:%M %Z|%Q\ntickInterval {interval}\nTask :a, {start}, {end}"
            );
            let diagram = render(&source).unwrap();
            let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
            doc.descendants()
                .filter(|n| n.attribute("font-size") == Some("10"))
                .filter_map(|n| n.text().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        let before = "2024-11-02T23:30-04:00";
        let clipped = "2024-11-03T00:15-04:00";
        let end = "2024-11-04T01:00-05:00";
        assert_eq!(
            labels("1day", before, end),
            [
                "2024-11-03 00:00 -0400|1730606400000",
                "2024-11-04 00:00 -0500|1730696400000"
            ]
        );
        assert_eq!(
            labels("1day", clipped, end),
            ["2024-11-04 00:00 -0500|1730696400000"]
        );
        assert_eq!(
            labels("1week", before, end),
            ["2024-11-03 00:00 -0400|1730606400000"]
        );
        assert!(labels("1week", clipped, end).is_empty());
        let month_end = "2015-11-02T01:00-05:00";
        assert_eq!(
            labels("1month", "2015-10-31T23:30-04:00", month_end),
            ["2015-11-01 00:00 -0400|1446350400000"]
        );
        assert!(labels("1month", "2015-11-01T00:15-04:00", month_end).is_empty());
        assert_eq!(
            labels("1hour", before, "2024-11-03T00:30-05:00"),
            [
                "2024-11-03 00:00 -0400|1730606400000",
                "2024-11-03 00:00 -0500|1730610000000"
            ]
        );
    }

    #[test]
    fn gantt_uses_january_first_for_year_only_timeline_tasks() {
        let diagram = render(concat!(
            "gantt\ndateFormat YYYY\naxisFormat %Y-%m-%d\ntickInterval 12month\n",
            "section Timeline\nFirst :a, 1900, 1930\n",
            "Middle :b, 1913, 1935\nMarker :milestone, m, 1918, 1s",
        ))
        .unwrap();
        assert!(diagram.svg.contains("1900-01-01"));
        assert!(diagram.svg.contains("1935-01-01"));
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        let marker = doc
            .descendants()
            .find(|node| node.attribute("data-task") == Some("m"))
            .unwrap();
        let timestamp = |name| marker.attribute(name).unwrap().parse::<i64>().unwrap();
        assert_eq!(timestamp("data-start-ms"), -1_640_995_200_000);
        assert_eq!(timestamp("data-end-ms") - timestamp("data-start-ms"), 1000);

        let clock = render(concat!(
            "gantt\ndateFormat YY-M[T]HH:mm\naxisFormat %Y-%m-%d %H:%M\n",
            "Clock :a, 24-2T13:15, 24-3T13:15",
        ))
        .unwrap();
        assert!(clock.svg.contains("2024-02-01 13:15"));
        assert!(clock.svg.contains("2024-03-01 13:15"));
    }

    #[test]
    fn gantt_parses_quarters_ordinals_and_leap_year_days() {
        for (format, start, end, first_day, last_day, first_label, last_label) in [
            (
                "YYYY-Q-Do",
                "2024-2-21st",
                "2024-3-1st",
                "19834",
                "19905",
                "2024-04-21",
                "2024-07-01",
            ),
            (
                "YYYY-DDD",
                "2024-60",
                "2025-1",
                "19782",
                "20089",
                "2024-02-29",
                "2025-01-01",
            ),
            (
                "DDDD-YYYY",
                "366-2024",
                "001-2025",
                "20088",
                "20089",
                "2024-12-31",
                "2025-01-01",
            ),
        ] {
            let source = format!(
                "gantt\ndateFormat {format}\naxisFormat %Y-%m-%d\nPeriod :a, {start}, {end}"
            );
            let diagram = render(&source).unwrap();
            let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
            let task = doc
                .descendants()
                .find(|node| node.attribute("data-task") == Some("a"))
                .unwrap();
            assert_eq!(task.attribute("data-start-day"), Some(first_day));
            assert_eq!(task.attribute("data-end-day"), Some(last_day));
            assert!(diagram.svg.contains(first_label), "{source}");
            assert!(diagram.svg.contains(last_label), "{source}");
        }
    }

    #[test]
    fn gantt_rejects_ambiguous_calendar_formats_and_invalid_ordinals() {
        for format in ["MM-DD", "YYYY-YY", "YYYY-Q-MM", "YYYY-DDD-DD", "YYYY-"] {
            let source = format!("gantt\ndateFormat {format}\nA :2024, 1d");
            assert!(
                matches!(render(&source), Err("Unsupported Gantt dateFormat")),
                "{format}"
            );
        }
        for (format, start) in [
            ("YYYY-Q", "2024-0"),
            ("YYYY-Q", "2024-5"),
            ("YYYY-Q-Do", "2024-2-11st"),
            ("YYYY-DDD", "2024-0"),
            ("YYYY-DDD", "2023-366"),
            ("DDDD-YYYY", "1-2024"),
        ] {
            let source = format!("gantt\ndateFormat {format}\nA :{start}, 1d");
            assert!(
                matches!(
                    render(&source),
                    Err("Gantt start needs a date or time matching dateFormat or after")
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn requirement_links_reference_declared_panels() {
        let source = "requirementDiagram\nrequirement safety {\n id: 42\n text: <Critical>\n risk: high\n}\nelement device {\n type: monitor\n}\ndevice - satisfies -> safety";
        let rendered = render(source).unwrap();
        let doc = roxmltree::Document::parse(&rendered.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some("requirement")
        );
        assert!(rendered.svg.contains("&lt;Critical&gt;"));
        assert!(rendered.svg.contains("satisfies"));
        assert!(render("requirementDiagram\nunknown - satisfies -> missing").is_err());
    }

    #[test]
    fn structured_diagrams_keep_packet_bits_metadata_and_flow_weights() {
        let diagrams = [
            (
                "packet-beta\n0-7: \"Header\"\n8-35: \"Across rows\"\n+8: \"Trailer\"",
                "packet",
                "data-end=\"43\"",
            ),
            (
                "kanban\n  Todo\n    [検証]\n    test[Work]@{ticket: T-100, assigned: 'Kim, Lee', priority: High}\n  [Done]",
                "kanban",
                "Kim, Lee",
            ),
            (
                "sankey-beta\n\"Sales, Japan\",Online,120\nOnline,Final,120",
                "sankey",
                "data-weight=\"120\"",
            ),
        ];
        for (source, kind, expected) in diagrams {
            let diagram = render(source).unwrap();
            let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
            assert_eq!(
                doc.root_element().attribute("data-mermaid-kind"),
                Some(kind)
            );
            assert!(diagram.svg.contains(expected));
            assert!(u64::from(diagram.width) * u64::from(diagram.height) <= 16_000_000);
        }
        assert!(render("sankey\nA,B,3\nB,A,1").is_err());
        assert!(render("kanban\n  todo[Todo]\n    todo[Task]").is_err());
    }

    #[test]
    fn xy_lines_clip_segments_at_the_correct_intersection_and_keep_precise_values() {
        let clipped = render("xychart;\nx-axis [A, B]\ny-axis 0 --> 10\nline [-10, 20]").unwrap();
        let xml = roxmltree::Document::parse(&clipped.svg).unwrap();
        let path = xml
            .descendants()
            .find(|node| node.attribute("data-kind") == Some("line"))
            .unwrap();
        assert_eq!(
            path.attribute("d").unwrap().trim(),
            "M346.67,420 L453.33,60"
        );
        assert!(xml
            .descendants()
            .all(|node| node.attribute("data-kind") != Some("point")));
        let precise = render("quadrantChart\nSmall: [0.002, 0.996]").unwrap();
        assert!(precise.svg.contains("data-x=\"0.002\" data-y=\"0.996\""));
        assert!(render("xychart\nbar [1e-325, 0]").is_err());
        assert!(render("xychart\nbar [1e-323, 0]").is_err());
        assert!(render("xychart\nbar [-1e308, 1e308]").is_err());
    }

    #[test]
    fn xy_uses_full_axis_titles_and_tick_precision() {
        let titled = render("xychart horizontal\nx-axis \"MĢnth [2025]\" [Jan, \"Feb end\"]\ny-axis \"Units\" 0.001 --> 0.004\nbar [0.002, 0.003]").unwrap();
        let doc = roxmltree::Document::parse(&titled.svg).unwrap();
        let text = |kind| {
            doc.descendants()
                .filter(move |node| node.attribute("data-kind") == Some(kind))
                .filter_map(|node| node.text())
                .collect::<Vec<_>>()
        };
        assert_eq!(text("category"), ["Jan", "Feb end"]);
        assert_eq!(text("axis-title"), ["Units", "MĢnth [2025]"]);
        assert_eq!(
            text("value-tick"),
            ["0.001", "0.00175", "0.0025", "0.00325", "0.004"]
        );
        let numeric = render("xychart\nx-axis 0.001 --> 0.004\nline [2, 4, 5, 8]").unwrap();
        let doc = roxmltree::Document::parse(&numeric.svg).unwrap();
        let categories = doc
            .descendants()
            .filter(|node| node.attribute("data-kind") == Some("category"))
            .filter_map(|node| node.text())
            .collect::<Vec<_>>();
        assert_eq!(categories, ["0.001", "0.002", "0.003", "0.004"]);
        assert!(render("xychart\nx-axis [A, B] unexpected\nline [1, 2]").is_err());
        assert!(render("xychart\ny-axis [A, B]\nline [1, 2]").is_err());
    }

    #[test]
    fn sankey_ribbons_are_scale_invariant_and_keep_numeric_values() {
        let low = render("sankey\nA,B,0.00001").unwrap();
        let large = render("sankey\nA,B,120").unwrap();
        let low = roxmltree::Document::parse(&low.svg).unwrap();
        let large = roxmltree::Document::parse(&large.svg).unwrap();
        let small_path = low
            .descendants()
            .find(|node| node.attribute("data-weight").is_some())
            .unwrap();
        let large_path = large
            .descendants()
            .find(|node| node.attribute("data-weight").is_some())
            .unwrap();
        assert_eq!(small_path.attribute("data-weight"), Some("0.00001"));
        assert_eq!(small_path.attribute("d"), large_path.attribute("d"));
        assert!(low
            .descendants()
            .any(|node| node.has_tag_name("title") && node.text() == Some("A weight 0.00001")));
    }

    #[test]
    fn git_graph_retains_fork_parents_merge_and_commit_ids() {
        let source = "gitGraph LR:\ncommit id: \"base\"\nbranch dev\ncommit id: \"change\"\ncheckout main\ncommit id: \"main-work\"\nmerge dev id: \"merge\" tag: \"v1\"";
        let diagram = render(source).unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let branch = xml
            .descendants()
            .find(|node| node.attribute("data-commit") == Some("change"))
            .unwrap();
        let merge = xml
            .descendants()
            .find(|node| node.attribute("data-commit") == Some("merge"))
            .unwrap();
        assert_eq!(branch.attribute("data-parent"), Some("base"));
        assert_eq!(merge.attribute("data-parent"), Some("main-work"));
        assert_eq!(merge.attribute("data-kind"), Some("merge"));
        assert!(diagram.svg.contains(">v1</text>"));
        assert!(render("gitGraph\ncommit id: \"x\" id: \"y\"").is_err());
    }

    #[test]
    fn git_graph_preserves_empty_branches_with_sparse_order_values() {
        let diagram = render(
            "gitGraph\ncommit id: \"base\"\nbranch release order: 1000\ncheckout main\ncommit id: \"next\"",
        ).unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let lanes: Vec<_> = xml
            .descendants()
            .filter_map(|node| {
                node.attribute("data-git-lane")
                    .map(|lane| (lane, node.text()))
            })
            .collect();
        assert_eq!(lanes, [("0", Some("main")), ("1", Some("release"))]);
        assert_eq!(
            xml.descendants()
                .filter(|node| node.attribute("data-commit").is_some())
                .count(),
            2
        );
        assert!(diagram.height < 300);
    }

    #[test]
    fn horizontal_layout_preserves_node_width_and_link_labels() {
        let flow = render("flowchart LR\nA[/Input/] -- accepted --> B[(Storage)]").unwrap();
        let xml = roxmltree::Document::parse(&flow.svg).unwrap();
        let groups: Vec<_> = xml
            .descendants()
            .filter(|child| child.attribute("data-node").is_some())
            .collect();
        assert_eq!(groups.len(), 2);
        let input = groups[0]
            .children()
            .find(|child| child.has_tag_name("text"))
            .unwrap();
        let storage = groups[1]
            .children()
            .find(|child| child.has_tag_name("text"))
            .unwrap();
        let input_x = input.attribute("x").unwrap().parse::<f64>().unwrap();
        let storage_x = storage.attribute("x").unwrap().parse::<f64>().unwrap();
        assert!(storage_x - input_x > 140.0);
        assert_eq!(input.attribute("y"), storage.attribute("y"));
        assert!(xml
            .descendants()
            .any(|node| node.has_tag_name("text") && node.text() == Some("accepted")));
    }

    #[test]
    fn event_model_keeps_declaration_order_reset_links_and_payload() {
        let diagram = render(concat!(
            "eventmodeling\ntf 08 ui CartUI\ntimeframe 03 command AddItem { count: 2 }\n",
            "resetframe 01 event Inventory.ItemAdded\n",
            "rf 05 rmo CartItems [[details]] ->> 01\n",
            "data details { title: \"<button>& }\" }\n",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some("eventmodeling")
        );
        assert_eq!(
            doc.descendants()
                .filter_map(|node| node.attribute("data-frame"))
                .collect::<Vec<_>>(),
            ["08", "03", "01", "05"]
        );
        let edges = doc
            .descendants()
            .filter_map(|node| {
                Some((
                    node.attribute("data-from")?,
                    node.attribute("data-to")?,
                    node.attribute("data-explicit")?,
                ))
            })
            .collect::<Vec<_>>();
        assert_eq!(edges, [("08", "03", "false"), ("01", "05", "true")]);
        assert!(
            diagram.svg.contains("Inventory · Events")
                && diagram.svg.contains("&lt;button&gt;&amp;")
        );
        for bad in [
            "eventmodeling\ntf 01 ui UI\nrf 01 evt Event",
            "eventmodeling\nrf 1 rmo Read ->> 2",
            "eventmodeling\ntf 01 cmd Cmd [[missing]]",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
        let layers =
            render("eventmodeling\ntf 01 ui Shopper\ntf 1 cmd Buy\ntf 02 rmo Items").unwrap();
        assert!(layers.svg.contains(r#"data-from="01" data-to="1""#));
        assert!(layers.svg.contains(r#"data-from="01" data-to="02""#));
        assert!(!layers.svg.contains(r#"data-from="1" data-to="02""#));
    }

    #[test]
    fn zenuml_preserves_nested_calls_replies_activation_and_creation() {
        let diagram = render(concat!(
            "zenuml\ntitle Store workflow\n@Actor Client as Customer\n@Database Database\n",
            "Client->API.fetch() {\n// Author comment & condition\nif(found) {\n Database.lookup(\"urn:sku\")\n return item\n",
            "} else {\n new Cache(seed)\n @reply\n API->Client: not & found\n}\n}",
        ))
        .unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some("zenuml")
        );
        for semantic in [
            r#"data-participant="Client" data-role="actor""#,
            r#"data-participant="Database" data-role="database""#,
            r#"data-message="sync" data-from="API" data-to="Database""#,
            r#"data-message="create" data-from="API" data-to="Cache""#,
            r#"data-message="return" data-from="API" data-to="Client""#,
            r#"data-fragment="if""#,
            r#"data-fragment="else""#,
            "data-activation=",
            "not &amp; found",
            "Author comment &amp; condition",
        ] {
            assert!(diagram.svg.contains(semantic), "{semantic}");
        }
        assert!(render("zenuml\nreturn nowhere").is_err());
        assert!(render("zenuml\nA->B: done\nnew B").is_err());
        assert!(render("zenuml\nA.call() {\nB->C: unclosed").is_err());
    }

    #[test]
    fn flow_styles_are_cascaded_and_external_paint_is_refused() {
        let diagram = render(concat!(
            "flowchart LR\nA[Start]:::chosen --> B[Finish]\n",
            "classDef default fill:#eef,stroke:gray\n",
            "classDef chosen fill:rgb(0, 128, 255),stroke-width:3px\n",
            "class B chosen\nstyle B fill:#ffc400,color:black\n",
            "linkStyle 0 stroke:orange,stroke-dasharray:3\\,5",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let fill = |id| {
            xml.descendants()
                .find(|node| node.attribute("data-node") == Some(id))
                .unwrap()
                .children()
                .find(|node| node.has_tag_name("rect"))
                .unwrap()
        };
        assert_eq!(fill("A").attribute("fill"), Some("#0080ff"));
        assert_eq!(fill("A").attribute("stroke-width"), Some("3"));
        assert_eq!(fill("B").attribute("fill"), Some("#ffc400"));
        assert!(xml
            .descendants()
            .any(|node| node.attribute("stroke") == Some("orange")
                && node.attribute("stroke-dasharray") == Some("3 5")));
        for bad in [
            "flowchart LR\nA-->B\nstyle A fill:url(https://example.invalid/)",
            "flowchart LR\nA-->B\nstyle A stroke:\"data-color\"",
            "flowchart LR\nA-->B\nclass A misspelled",
            "flowchart LR\nA-->B\nlinkStyle 1 stroke:red",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn safe_themes_c4_colors_and_treemap_classes_preserve_style_intent() {
        let themed = render(concat!(
            "---\nconfig:\n  theme: forest\n  look: neo\n  themeVariables:\n",
            "    primaryColor: '#add'\n    lineColor: '#234'\n---\nflowchart TD\nA --> B",
        ))
        .unwrap();
        assert!(themed.svg.contains(r##"rx="9" ry="9" fill="#add""##));
        assert!(themed.svg.contains("stroke=\"#234\""));
        let dark =
            render("---\ntitle: Night workflow\nconfig:\n  theme: dark\n---\nflowchart TB\nA-->B")
                .unwrap();
        let doc = roxmltree::Document::parse(&dark.svg).unwrap();
        let header = doc.root_element();
        assert!(header
            .children()
            .any(|n| n.has_tag_name("rect") && n.attribute("fill") == Some("#151d2a")));
        assert!(header
            .children()
            .any(|n| n.text() == Some("Night workflow") && n.attribute("fill") == Some("#e1edf9")));
        assert!(render(
            "---\nconfig:\n  theme: forest\n    primaryColor: red\n---\nflowchart LR\nA"
        )
        .is_err());
        let ctx = render(concat!(
            "C4Context\nPerson(user, \"Visitor\")\nSystem(store, \"Store\")\n",
            "Rel_R(user, store, \"Accesses\")\nRel_Back(store, user, \"Acknowledges\")\n",
            "UpdateElementStyle(user, $bgColor=\"#abcdef\", $fontColor=\"navy\", $borderColor=\"#345\")\n",
            "UpdateRelStyle(user, store, $textColor=\"red\", $lineColor=\"purple\", $offsetY=\"-12\")\n",
            "UpdateRelStyle(store, user, $lineColor=\"green\")",
        )).unwrap();
        for style in [
            "fill=\"#abcdef\"",
            "fill=\"navy\"",
            "stroke=\"#345\"",
            "stroke=\"purple\"",
            "fill=\"red\">Accesses",
        ] {
            assert!(ctx.svg.contains(style), "{style}");
        }
        let c4 = roxmltree::Document::parse(&ctx.svg).unwrap();
        let back = c4
            .descendants()
            .find(|n| {
                n.attribute("data-from") == Some("store") && n.attribute("data-to") == Some("user")
            })
            .unwrap();
        assert!(back
            .children()
            .any(|n| n.has_tag_name("path") && n.attribute("stroke") == Some("green")));
        assert!(render(
            "C4Context\nPerson(p,\"A\")\nUpdateElementStyle(p,$bgColor=\"red,opacity:0\")"
        )
        .is_err());
        let tree = render("treemap-beta\n\"A\":2:::important\n\"B\":3\nclassDef important fill:red,stroke:#333,color:navy,opacity:0.5;").unwrap();
        assert!(tree.svg.contains(r#"<g opacity="0.5"><rect"#));
        assert!(tree.svg.contains("fill=\"red\" stroke=\"#333\""));
        assert!(tree.svg.contains("fill=\"navy\" data-kind=\"node-label\""));
        assert!(render("treemap-beta\n\"A\":2:::misspelled").is_err());
    }

    #[test]
    fn cynefin_preserves_known_domains_cliff_overflow_and_quoted_arrows() {
        let d = render(concat!(
            "cynefin-beta\ntitle Incidents\nclear\n\"Input --> output\"\n",
            "confusion\n\"A\"\n\"B\"\n\"C\"\n\"Extra\"\nclear --> chaotic : \"Complacency & recovery\"\n",
        )).unwrap();
        let xml = roxmltree::Document::parse(&d.svg).unwrap();
        assert_eq!(
            xml.root_element().attribute("data-mermaid-kind"),
            Some("cynefin")
        );
        assert_eq!(
            xml.descendants()
                .filter(|node| node.attribute("data-domain").is_some())
                .count(),
            5
        );
        assert!(d.svg.contains("Input --&gt; output") && d.svg.contains("+1 more"));
        assert!(d.svg.contains("data-from=\"clear\" data-to=\"chaotic\""));
        assert!(d.svg.contains("Complacency &amp; recovery"));
    }

    #[test]
    fn wardley_overlays_use_projected_coordinates_and_explicit_legend() {
        let source = concat!(
            "wardley-beta\ncomponent Store [0.45, 0.35]\n",
            "annotation 9,[0.65, 0.6] \"Discuss & review\"\n",
            "annotation 2, [0.25, 0.4] \"Start here\"\n",
            "Store -.- (0.7, 0.25)\n",
            "accelerator \"Demand\" [0.6, 0.4]\n",
            "deaccelerator \"Inertia\" [0.3, 0.6]",
        );
        let diagram = render(source).unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let marker = xml
            .descendants()
            .find(|node| node.attribute("data-annotation") == Some("9"))
            .unwrap();
        let circle = marker
            .children()
            .find(|node| node.has_tag_name("circle"))
            .unwrap();
        assert_eq!(circle.attribute("cx"), Some("586"));
        assert_eq!(circle.attribute("cy"), Some("238"));
        let trend = xml
            .descendants()
            .find(|node| node.attribute("data-trend") == Some("Store"))
            .unwrap();
        assert_eq!(trend.attribute("x2"), Some("672"));
        assert_eq!(trend.attribute("y2"), Some("430"));
        for (name, direction) in [("accelerator", true), ("deaccelerator", false)] {
            let arrow = xml
                .descendants()
                .find(|node| node.attribute("data-force") == Some(name))
                .unwrap()
                .children()
                .find(|node| node.has_tag_name("line"))
                .unwrap();
            let x = |attribute| arrow.attribute(attribute).unwrap().parse::<f64>().unwrap();
            assert_eq!(x("x1") < x("x2"), direction);
        }
        assert!(!diagram.svg.contains("data-annotation-legend"));
        let legend = render(&format!("{source}\nannotations [0.1, 0.8]")).unwrap();
        assert!(legend.svg.contains("data-annotation-legend"));
        assert!(
            legend.svg.find("2. Start here").unwrap()
                < legend.svg.find("9. Discuss &amp; review").unwrap()
        );
    }

    #[test]
    fn wardley_coordinates_dependencies_and_pipeline_stages_render_valid_xml() {
        let diagram = render(concat!(
            "wardley-beta\nsize [1100, 800]\ntitle Strategy & cost\n",
            "evolution Genesis@0.25 -> Custom@0.5 -> Product@0.75 -> Commodity@1\n",
            "anchor End User [0.9,0.12]\ncomponent Core API [0.55,0.6] (build) label [-5,2]\n",
            "pipeline Core API {\ncomponent \"Old <cache>\" [0.4] (inertia)\ncomponent Cloud [0.8] (buy)\n}\n",
            "End User --> Core API\nCore API +'Reads & writes'> Cloud\nCloud +< \"Old <cache>\"\n",
            "Core API -.-> \"Old <cache>\"\nevolve Core API 0.85\nnote \"Move carefully\" [0.4,0.15]",
        )).unwrap();
        let doc = roxmltree::Document::parse(&diagram.svg).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some("wardley")
        );
        assert_eq!(diagram.width, 1100);
        let find = |label| {
            doc.descendants()
                .find(|node| node.attribute("data-to") == Some(label))
                .unwrap()
        };
        assert_eq!(find("Core API").attribute("data-from"), Some("End User"));
        assert!(find("Core API").attribute("marker-end").is_none());
        assert!(find("Cloud").attribute("marker-end").is_some());
        let reverse = doc
            .descendants()
            .find(|node| node.attribute("data-from") == Some("Cloud"))
            .unwrap();
        assert!(
            reverse.attribute("marker-start").is_some()
                && reverse.attribute("marker-end").is_none()
        );
        assert!(diagram
            .svg
            .contains("data-visibility=\"0.55\" data-evolution=\"0.4\" data-strategy=\"inertia\""));
        assert!(
            diagram.svg.contains("Old &lt;cache&gt;") && diagram.svg.contains("Reads &amp; writes")
        );
        for bad in [
            "wardley-beta\ncomponent A [0.1,0.2]\nA -> Unknown",
            "wardley-beta\ncomponent A [0.2,NaN]",
        ] {
            assert!(render(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn flowchart_grid_positions_sparse_tracks_and_stacks_in_source_order() {
        let source = concat!(
            "---\nconfig:\n  layout: grid\n  grid:\n",
            "    columnGap: 12\n    rowGap: 13\n    cellGap: 7\n",
            "    placements:\n      A: { row: 1, column: 3 }\n",
            "      B: { row: 1000000, column: 3 }\n      Absent: {}\n---\n",
            "flowchart RL\nA@{ row: -10 }\n",
            "B\nC@{ row: -10 }\n",
            "D@{ row: -10, column: 3 }\nA --> D --> B",
        );
        let diagram = render(source).unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let point = |id| {
            let rect = xml
                .descendants()
                .find(|n| n.attribute("data-node") == Some(id))
                .unwrap()
                .children()
                .find(|n| n.has_tag_name("rect"))
                .unwrap();
            ["x", "y"].map(|axis| rect.attribute(axis).unwrap().parse::<u32>().unwrap())
        };
        let [ax, ay] = point("A");
        let [cx, cy] = point("C");
        assert_eq!(ax - cx, 140 + 12);
        assert!(ay < cy);
        assert_eq!(point("D"), [ax, ay + 58 + 7]);
        assert_eq!(point("B"), [ax, ay + 58 * 2 + 7 + 13]);
        assert_eq!(
            diagram.svg,
            render(&source.replace("flowchart RL", "flowchart TB"))
                .unwrap()
                .svg
        );
        let block = source.replace(
            "A: { row: 1, column: 3 }",
            "A:\n        row: 1\n        column: 3",
        );
        assert_eq!(diagram.svg, render(&block).unwrap().svg);
        assert!(render(&block.replace("column: 3\n      B:", "row: 3\n      B:")).is_err());
    }

    #[test]
    fn grid_flow_groups_have_local_tracks_and_reject_invalid_placements() {
        let diagram = render(concat!(
            "---\nconfig:\n  layout: grid\n---\n",
            "agentflow TB\nA@{row: 1.0, column: 1}\n",
            "flow G[Outer]@{row: 1, column: 2}\n",
            "  flow H[Inner]@{row: 1, column: 2}\n",
            "    B[Work]@{shape: task, row: -2, column: -3}\n  end\n",
            "  C@{row: 1, column: 1}\nend\nA --> B",
        ))
        .unwrap();
        let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
        let rect = |key, id| {
            let rect = xml
                .descendants()
                .find(|n| n.attribute(key) == Some(id))
                .unwrap()
                .children()
                .find(|n| n.has_tag_name("rect"))
                .unwrap();
            ["x", "y", "width", "height"]
                .map(|key| rect.attribute(key).unwrap().parse::<u32>().unwrap())
        };
        let [ax, _, aw, _] = rect("data-node", "A");
        let [gx, gy, gw, gh] = rect("data-group", "G");
        let [hx, hy, hw, hh] = rect("data-group", "H");
        let [bx, by, bw, bh] = rect("data-node", "B");
        assert!(ax + aw < gx);
        assert!(gx < hx && gy < hy && hx + hw < gx + gw && hy + hh < gy + gh);
        assert!(hx < bx && hy < by && bx + bw < hx + hw && by + bh < hy + hh);
        for input in [
            "flowchart TB\nA@{row: '1'}",
            "flowchart TB\nA@{row: 0.5}",
            "flowchart TB\nA@{column: 9007199254740992}",
            "flowchart TB\nA@{row: 1, column: 1, verticalAlign: top}\nB@{row: 1, column: 1}",
            "mindmap\n  Root",
        ] {
            let source = format!("---\nconfig:\n  layout: grid\n---\n{input}");
            assert!(render(&source).is_err(), "{input}");
        }
    }

    #[test]
    fn swimlanes_agentflow_and_use_cases_share_layout_with_distinct_semantics() {
        let swim = render(concat!(
            "swimlane-beta LR\nsubgraph sales [Sales]\nrequest[Request]\n",
            "subgraph review [Nested review]\nfix[Fix]\nend\nend\n",
            "subgraph store [Store]\nready{Ready?}\nend\nrequest --> fix --> ready",
        ))
        .unwrap();
        let agent = render(concat!(
            "agentflow TB\nbrief[Brief]@{ shape: input }\nflow worker[Worker]\n",
            "task[Analyse]@{ shape: task }\nref[Guide]@{ shape: refdoc }\n",
            "task -.- ref\nend\nbrief --> worker\ntask --x brief",
        ))
        .unwrap();
        let cases = render(concat!(
            "usecase-beta\ndirection LR\nCustomer --> Login\n",
            "actor Customer(\"Online & visitor\")@{ type: hollow, business: true } <<Member>>\n",
            "systemBoundary \"Online portal\"\nLogin(\"Sign in\")\nReset(\"Reset password\")\nend\n",
            "Login ..> : include Reset\nnote for Login \"Requires credentials\"\n",
            "Online_portal@{ type: package }\nstyle Login fill:#ade",
        )).unwrap();
        for (diagram, kind, expected) in [
            (
                swim,
                "swimlane",
                vec![
                    "data-lane=\"sales\"",
                    "data-lane=\"store\"",
                    "data-group=\"review\"",
                    "data-from=\"fix\"",
                ],
            ),
            (
                agent,
                "agentflow",
                vec![
                    "data-group=\"worker\"",
                    "data-link-kind=\"reference\"",
                    "data-link-kind=\"failure\"",
                    "data-to=\"worker\"",
                ],
            ),
            (
                cases,
                "usecase",
                vec![
                    "data-group=\"Online_portal\"",
                    "«Member»",
                    "«include»",
                    "data-link-kind=\"note\"",
                    "Online &amp; visitor",
                    "fill=\"#ade\"",
                ],
            ),
        ] {
            let xml = roxmltree::Document::parse(&diagram.svg).unwrap();
            assert_eq!(
                xml.root_element().attribute("data-mermaid-kind"),
                Some(kind)
            );
            for value in expected {
                assert!(diagram.svg.contains(value), "{value}");
            }
        }
        assert!(render("usecase-beta\nactor User\nLogin\nUser ..> : extend Login").is_err());
    }

    const INIT_EDGES: &str = "flowchart LR\nA --> B\nB --> C\n";

    #[test]
    fn mermaid_init_directive_marker_in_multiline_label_is_inert() {
        let source = "flowchart LR\nA[\"`Example on the next line\n%%{literal}`\"] --> B\n";
        for source in [source.to_owned(), format!("%%{{init: {{}}}}%%\n{source}")] {
            let diagram = render(&source).unwrap();
            assert!(diagram.svg.contains("%%{literal}"), "{}", diagram.svg);
        }
    }

    #[test]
    fn mermaid_init_directive_reads_multiline_json_and_step_numbers() {
        let source = "%%{init: {\n  \"theme\": \"forest\",\n  \"themeVariables\": {\n    \"primaryColor\": \"#0a0\"\n  },\n  \"flowchart\": {\n    \"stepNumbers\": true,\n    \"rankSpacing\": 60\n  }\n}}%%\n";
        let diagram = render(&format!("{source}{INIT_EDGES}")).unwrap();
        assert_eq!(
            diagram.svg.matches(r#"class="step-number""#).count(),
            2,
            "{}",
            diagram.svg
        );
        assert!(diagram.svg.contains(r##"fill="#0a0""##), "{}", diagram.svg);
        assert!(
            diagram.svg.contains(r##"stroke="#4e704d""##),
            "{}",
            diagram.svg
        );
        assert!(!diagram.svg.contains("%%{"), "{}", diagram.svg);
        let plain = render(INIT_EDGES).unwrap();
        assert!(!plain.svg.contains("step-number"));
        assert!(plain.svg.contains(r##"fill="#f5f7fa""##));
    }

    #[test]
    fn mermaid_init_directive_accepts_initialize_look_and_yaml_title() {
        let directive = "%% a note\n  %%{ initialize : {\"look\": \"neo\", \"htmlLabels\": false, \"themeVariables\": {\"lineColor\": \"#123456\"}}\n  }%%\n";
        let title = "---\ntitle: Kept\n---\n";
        for source in [
            format!("{directive}{title}{INIT_EDGES}"),
            format!("{title}{directive}{INIT_EDGES}"),
        ] {
            let diagram = render(&source).unwrap();
            assert!(
                diagram.svg.contains("<title>Kept</title>"),
                "{}",
                diagram.svg
            );
            assert!(
                diagram.svg.contains(r##"stroke="#123456""##),
                "{}",
                diagram.svg
            );
        }
    }

    #[test]
    fn mermaid_init_directive_refuses_unsafe_unknown_and_misplaced_payloads() {
        for payload in [
            r#"{"securityLevel": "loose"}"#,
            r#"{"themeCSS": ".node{fill:url(#x)}"}"#,
            r#"{"themeVariables": {"callback": "alert(1)"}}"#,
            r#"{"flowchart": {"stepNumbers": "yes"}}"#,
            r#"{"flowchart": {"stepNumbers": "true"}}"#,
            r#"{"flowchart": {"stepNumbers": false, "stepNumbers": true}}"#,
            r#"{"flowchart": {"rankSpacing": "12"}}"#,
            r#"{"flowchart": {"rankSpacing": 99999}}"#,
            r#"{"htmlLabels": true}"#,
            r#"{"theme": "dark", "theme": "forest"}"#,
            r#"{"theme": ["forest"]}"#,
            r#"{"theme": "nope"}"#,
            r##"{"themeVariables": "#0a0"}"##,
            r#"{"theme": "forest""#,
            r#"[{"theme": "forest"}]"#,
            r#"{"theme": "forest"} {"theme": "dark"}"#,
        ] {
            let source = format!("%%{{init: {payload}}}%%\n{INIT_EDGES}");
            assert!(render(&source).is_err(), "{payload}");
        }
        assert!(render(&format!("%%{{init: {{\"theme\": \"forest\"}}}}%%\n%%{{init: {{\"theme\": \"dark\"}}}}%%\n{INIT_EDGES}")).is_err());
        assert!(render(&format!("%%{{init: {{\"theme\": \"forest\"}}}}%%\n{INIT_EDGES}C %%{{init: {{\"theme\": \"dark\"}}}}%%--> D")).is_err());
        assert!(render(&format!("%%{{init: {{\"theme\": \"forest\"}}}}%%\n---\nconfig:\n  theme: dark\n---\n{INIT_EDGES}")).is_err());
        assert!(render(&format!("---\nconfig:\n  theme: dark\n---\n%%{{init: {{\"theme\": \"forest\"}}}}%%\n{INIT_EDGES}")).is_err());
        assert!(render(&format!(
            "%%{{init: {{\"theme\": \"forest\"}}}}%%\nsequenceDiagram\nA->>B: hi"
        ))
        .is_err());
        assert!(render(&format!(
            "flowchart LR\nA %%{{init: {{\"theme\": \"forest\"}}}}%%--> B"
        ))
        .is_err());
        assert!(render(&format!(
            "%%{{initiate: {{\"theme\": \"forest\"}}}}%%\n{INIT_EDGES}"
        ))
        .is_err());
        assert!(render(&format!(
            "%%{{init {{\"theme\": \"forest\"}}}}%%\n{INIT_EDGES}"
        ))
        .is_err());
    }
}
