use super::*;

const MAX_ARGS: usize = 8;
const MAX_LABEL: usize = 240;
const MAX_ALIAS: usize = 120;

const ELEMENTS: &[(&str, usize, Shape)] = &[
    ("Person", 3, Shape::Person),
    ("Person_Ext", 3, Shape::Person),
    ("System", 3, Shape::Box),
    ("System_Ext", 3, Shape::Cloud),
    ("SystemDb", 3, Shape::Cylinder),
    ("SystemDb_Ext", 3, Shape::Cylinder),
    ("SystemQueue", 3, Shape::Hexagon),
    ("SystemQueue_Ext", 3, Shape::Hexagon),
    ("Container", 4, Shape::Box),
    ("Container_Ext", 4, Shape::Cloud),
    ("ContainerDb", 4, Shape::Cylinder),
    ("ContainerDb_Ext", 4, Shape::Cylinder),
    ("ContainerQueue", 4, Shape::Hexagon),
    ("ContainerQueue_Ext", 4, Shape::Hexagon),
    ("Component", 4, Shape::Box),
    ("Component_Ext", 4, Shape::Cloud),
    ("ComponentDb", 4, Shape::Cylinder),
    ("ComponentDb_Ext", 4, Shape::Cylinder),
    ("ComponentQueue", 4, Shape::Hexagon),
    ("ComponentQueue_Ext", 4, Shape::Hexagon),
];

const BOUNDARIES: &[&str] = &[
    "Boundary",
    "Enterprise_Boundary",
    "System_Boundary",
    "Container_Boundary",
    "Deployment_Node",
    "Node",
];

const RELATIONS: &[(&str, bool, bool)] = &[
    ("Rel", false, false),
    ("Rel_Neighbor", false, false),
    ("Rel_Ex", false, false),
    ("Rel_U", false, false),
    ("Rel_D", false, false),
    ("Rel_L", false, false),
    ("Rel_R", false, false),
    ("Rel_Up", false, false),
    ("Rel_Down", false, false),
    ("Rel_Left", false, false),
    ("Rel_Right", false, false),
    ("Rel_Back", true, false),
    ("Rel_Back_Ex", true, false),
    ("BiRel", false, true),
];

struct Config {
    shapes: usize,
    boundaries: usize,
}

fn alias<'a>(source: &'a str) -> Result<&'a str> {
    let source = source.trim();
    if source.is_empty()
        || source.starts_with('-')
        || source.chars().count() > MAX_ALIAS
        || !source
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    {
        return Err("Invalid Mermaid C4 alias");
    }
    Ok(source)
}

fn quoted<'a>(source: &'a str) -> Result<(Cow<'a, str>, &'a str)> {
    let source = source.trim_start();
    let Some(body) = source.strip_prefix('"') else {
        return Err("Mermaid C4 argument must be quoted");
    };
    let mut decoded = String::new();
    let mut chars = body.char_indices();
    while let Some((index, character)) = chars.next() {
        match character {
            '"' => {
                return Ok((Cow::Owned(decoded), &body[index + 1..]));
            }
            '\\' => match chars.next() {
                Some((_, value @ ('\\' | '"'))) => decoded.push(value),
                _ => return Err("Invalid Mermaid C4 escape"),
            },
            _ => decoded.push(character),
        }
        if decoded.chars().count() > MAX_LABEL {
            return Err("Mermaid C4 label exceeds size limit");
        }
    }
    Err("Unterminated Mermaid C4 quotation")
}

// Positional arguments are bare aliases or quoted strings; `$name="value"`
// named arguments are only meaningful for UpdateLayoutConfig.
fn arguments<'a>(
    source: &'a str,
    closing: char,
) -> Result<(Vec<Cow<'a, str>>, Vec<(&'a str, Cow<'a, str>)>, &'a str)> {
    let Some(rest) = source.trim_start().strip_prefix('(') else {
        return Err("Mermaid C4 directive requires arguments");
    };
    let mut args = Vec::new();
    let mut named = Vec::new();
    let mut rest = rest.trim_start();
    loop {
        if let Some(tail) = rest.strip_prefix(closing) {
            return Ok((args, named, tail));
        }
        if args.len() + named.len() == MAX_ARGS {
            return Err("Too many Mermaid C4 arguments");
        }
        if let Some(body) = rest.strip_prefix('$') {
            let end = body
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(body.len());
            let (key, tail) = body.split_at(end);
            if end == 0 || alias(key).is_err() {
                return Err("Invalid Mermaid C4 named argument");
            }
            let Some(tail) = tail.strip_prefix('=') else {
                return Err("Mermaid C4 named argument requires a value");
            };
            let (value, tail) = quoted(tail)?;
            named.push((key, value));
            rest = tail.trim_start();
        } else if rest.starts_with('"') {
            let (value, tail) = quoted(rest)?;
            args.push(value);
            rest = tail.trim_start();
        } else {
            let end = rest
                .find(|c: char| c == ',' || c == closing)
                .ok_or("Unterminated Mermaid C4 arguments")?;
            if rest[..end].contains('"') {
                return Err("Invalid Mermaid C4 argument");
            }
            args.push(Cow::Borrowed(alias(&rest[..end])?));
            rest = rest[end..].trim_start();
        }
        if let Some(tail) = rest.strip_prefix(',') {
            rest = tail.trim_start();
            if rest.starts_with(closing) {
                return Err("Trailing comma in Mermaid C4 arguments");
            }
        } else if !rest.starts_with(closing) {
            return Err("Missing comma in Mermaid C4 arguments");
        }
    }
}

fn joined(args: &[Cow<'_, str>]) -> Result<String> {
    let mut title = args
        .iter()
        .map(|value| value.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    title = title.replace("<br/>", "\n").replace("<br />", "\n");
    if title.is_empty() || title.chars().count() > MAX_LABEL * 3 {
        return Err("Invalid Mermaid C4 label length");
    }
    Ok(title)
}

fn apply_config(
    config: &mut Config,
    args: &[Cow<'_, str>],
    named: &[(&str, Cow<'_, str>)],
) -> Result<()> {
    if args.len() > 2
        || args.is_empty() && named.is_empty()
        || !args.is_empty() && !named.is_empty()
    {
        return Err("Invalid Mermaid C4 layout configuration");
    }
    let positions = ["c4ShapeInRow", "c4BoundaryInRow"].into_iter().zip(args);
    for (key, value) in positions.chain(named.iter().map(|(key, value)| (*key, value))) {
        let count = value
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|value| (1..=8).contains(value))
            .ok_or("Invalid Mermaid C4 layout configuration")?;
        match key {
            "c4ShapeInRow" => config.shapes = count,
            "c4BoundaryInRow" => config.boundaries = count,
            _ => return Err("Unsupported Mermaid C4 layout configuration"),
        }
    }
    Ok(())
}

fn parse<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    model: &mut Model<'a>,
    depth: usize,
    numbered: bool,
) -> Result<Grid<'a>> {
    if depth > 5 {
        return Err("Mermaid C4 nesting exceeds limit");
    }
    let mut grid = Grid::default();
    let mut closed = depth == 0;
    while let Some(line) = lines.next() {
        let line = line.trim().trim_end_matches(';').trim_end();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if line == "}" {
            if depth == 0 {
                return Err("Unexpected Mermaid C4 end");
            }
            closed = true;
            break;
        }
        let index = line.find('(').ok_or("Unsupported Mermaid C4 directive")?;
        let (keyword, rest) = line.split_at(index);
        let keyword = keyword.trim_end();
        if let Some(index) = ELEMENTS.iter().position(|&(name, _, _)| name == keyword) {
            let (_, max, shape) = ELEMENTS[index];
            let (args, named, tail) = arguments(rest, ')')?;
            if !named.is_empty() || !tail.trim().is_empty() || !(2..=max).contains(&args.len()) {
                return Err("Invalid Mermaid C4 element arguments");
            }
            let Cow::Borrowed(id) = args[0] else {
                return Err("Mermaid C4 element alias must be bare");
            };
            let block = Block {
                id: Some(id),
                title: joined(&args[1..])?.into(),
                shape,
                arrows: 0,
                span: 1,
                inside: None,
                space: false,
            };
            model.add(&block)?;
            grid.entries.push(block);
            continue;
        }
        if BOUNDARIES.contains(&keyword) {
            let (args, named, tail) = arguments(rest, ')')?;
            let max = match keyword {
                "Deployment_Node" | "Node" => 4,
                "Boundary" => 3,
                _ => 2,
            };
            if !named.is_empty() || !(2..=max).contains(&args.len()) || tail.trim() != "{" {
                return Err("Invalid Mermaid C4 boundary");
            }
            let Cow::Borrowed(id) = args[0] else {
                return Err("Mermaid C4 boundary alias must be bare");
            };
            let mut block = Block {
                id: Some(id),
                title: joined(&args[1..])?.into(),
                shape: Shape::Box,
                arrows: 0,
                span: 1,
                inside: None,
                space: false,
            };
            model.add(&block)?;
            let inside = parse(lines, model, depth + 1, numbered)?;
            block.inside = Some(inside);
            grid.entries.push(block);
            continue;
        }
        let indexed = keyword == "RelIndex";
        if let Some(&(_, reversed, bidirectional)) = RELATIONS
            .iter()
            .find(|&&(name, _, _)| name == keyword || indexed && name == "Rel")
        {
            let (args, named, tail) = arguments(rest, ')')?;
            let args = if indexed {
                let (index, rest) = args
                    .split_first()
                    .ok_or("Missing Mermaid C4 relation index")?;
                if index.parse::<u32>().is_err() || rest.len() != 3 {
                    return Err("Invalid Mermaid C4 indexed relation");
                }
                rest
            } else {
                args.as_slice()
            };
            if !named.is_empty() || !(3..=5).contains(&args.len()) || !tail.trim().is_empty() {
                return Err("Invalid Mermaid C4 relation arguments");
            }
            let (from, to) = match (&args[0], &args[1]) {
                (Cow::Borrowed(from), Cow::Borrowed(to)) => (*from, *to),
                _ => return Err("Mermaid C4 relation endpoint must be bare"),
            };
            if model.links.len() == MAX_EDGES {
                return Err("Too many Mermaid C4 links");
            }
            let label = joined(&args[2..])?;
            let label = if numbered || indexed {
                format!("{}. {label}", model.links.len() + 1)
            } else {
                label
            };
            let sides = match keyword {
                "Rel_U" | "Rel_Up" => Some([Side::Top, Side::Bottom]),
                "Rel_D" | "Rel_Down" => Some([Side::Bottom, Side::Top]),
                "Rel_L" | "Rel_Left" => Some([Side::Left, Side::Right]),
                "Rel_R" | "Rel_Right" => Some([Side::Right, Side::Left]),
                _ => None,
            };
            model.links.push(Link {
                from,
                to,
                title: label.into(),
                left: bidirectional || reversed,
                right: !reversed,
                dashed: false,
                ports: sides.map(|sides| {
                    sides.map(|side| Pin {
                        side,
                        boundary: None,
                    })
                }),
            });
            continue;
        }
        return Err("Unsupported Mermaid C4 directive");
    }
    if !closed {
        return Err("Unterminated Mermaid C4 boundary");
    }
    Ok(grid)
}

fn lay_out(grid: &mut Grid<'_>, config: &Config) -> Result<()> {
    let shapes = grid.entries.iter().any(|block| block.inside.is_none());
    let boundaries = grid.entries.iter().any(|block| block.inside.is_some());
    let shape_count = if shapes { config.shapes } else { 1 };
    let boundary_count = if boundaries { config.boundaries } else { 1 };
    let columns = (1..=MAX_COLUMNS)
        .find(|cols| cols % shape_count == 0 && cols % boundary_count == 0)
        .ok_or("Mermaid C4 row configuration exceeds limit")?;
    grid.columns = Some(columns);
    for block in &mut grid.entries {
        if let Some(nested) = &mut block.inside {
            block.span = columns / boundary_count;
            lay_out(nested, config)?;
        } else {
            block.span = columns / shape_count;
        }
    }
    Ok(())
}

fn apply_styles(model: &mut Model<'_>, source: &str) -> Result<()> {
    let (directive, raw) = source
        .split_once('(')
        .ok_or("Missing Mermaid C4 style arguments")?;
    let relation = matches!(directive.trim_end(), "UpdateRelStyle" | "updateRelStyle");
    let (args, named, tail) = arguments(&source[source.len() - raw.len() - 1..], ')')?;
    let offset = usize::from(relation) + 1;
    let properties: &[&str] = if relation {
        &["textColor", "lineColor", "offsetX", "offsetY"]
    } else {
        &["bgColor", "fontColor", "borderColor"]
    };
    if !tail.trim().is_empty()
        || args.len() < offset
        || args.len() > offset + properties.len()
        || (args.len() > offset && !named.is_empty())
    {
        return Err("Invalid Mermaid C4 style arguments");
    }
    let target = alias(&args[0])?;
    let mut style = Style::default();
    let mut coordinates = [None, None];
    let assignments = properties
        .iter()
        .copied()
        .zip(&args[offset..])
        .chain(named.iter().map(|(name, value)| (*name, value)));
    for (name, value) in assignments {
        if value.is_empty() {
            continue;
        }
        match name {
            "bgColor" if !relation => style.set_color("fill", value)?,
            "fontColor" if !relation => style.set_color("color", value)?,
            "borderColor" if !relation => style.set_color("stroke", value)?,
            "textColor" if relation => style.set_color("color", value)?,
            "lineColor" if relation => style.set_color("stroke", value)?,
            "offsetX" | "offsetY" if relation => {
                let value: f64 = value
                    .parse()
                    .map_err(|_| "Invalid Mermaid C4 label offset")?;
                if !(-160.0..=160.0).contains(&value) {
                    return Err("Mermaid C4 label offset exceeds limit");
                }
                coordinates[usize::from(name == "offsetY")] = Some(value);
            }
            _ => return Err("Unsupported Mermaid C4 style property"),
        }
    }
    if relation {
        let endpoint = alias(&args[1])?;
        let mut found = false;
        for (index, link) in model.links.iter().enumerate() {
            if link.from == target && link.to == endpoint {
                found = true;
                model.styles.style_edge(index, &style);
                let shift = model.link_offsets.entry(index).or_default();
                shift.0 = coordinates[0].unwrap_or(shift.0);
                shift.1 = coordinates[1].unwrap_or(shift.1);
            }
        }
        if !found {
            return Err("Unknown Mermaid C4 styled relationship");
        }
    } else {
        model.styles.style_target(target, &style);
    }
    Ok(())
}

pub(super) fn render(source: &str) -> Result<Diagram> {
    let mut lines = source.lines();
    let header = lines.next().unwrap_or("").trim().trim_end_matches(';');
    let kind = match header {
        "C4Context" => "c4-context",
        "C4Container" => "c4-container",
        "C4Component" => "c4-component",
        "C4Dynamic" => "c4-dynamic",
        "C4Deployment" => "c4-deployment",
        _ => return Err("Invalid Mermaid C4 header"),
    };
    let mut title: Option<&str> = None;
    let mut body: Vec<&str> = Vec::new();
    let mut updates = Vec::new();
    let mut config = Config {
        shapes: 4,
        boundaries: 2,
    };
    for line in lines {
        let trimmed = line.trim();
        let directive = trimmed
            .split_once('(')
            .map(|(directive, _)| directive.trim_end());
        if matches!(
            directive,
            Some("UpdateElementStyle" | "updateElementStyle" | "UpdateRelStyle" | "updateRelStyle")
        ) {
            updates.push(trimmed.trim_end_matches(';'));
            continue;
        }
        if let Some(rest) = trimmed
            .trim_end_matches(';')
            .strip_prefix("UpdateLayoutConfig")
        {
            let (args, named, tail) = arguments(rest, ')')?;
            if !tail.trim().is_empty() {
                return Err("Unexpected Mermaid C4 layout configuration tail");
            }
            apply_config(&mut config, &args, &named)?;
            continue;
        }
        match trimmed.strip_prefix("title") {
            Some(rest)
                if title.is_none()
                    && (rest.is_empty() || rest.starts_with(char::is_whitespace)) =>
            {
                let value = rest.trim();
                if value.is_empty() || value.chars().count() > MAX_LABEL {
                    return Err("Invalid Mermaid C4 title");
                }
                title = Some(value);
            }
            _ => body.push(line),
        }
    }
    let mut model = Model::default();
    let mut body_iter = body.iter().copied();
    let mut grid = parse(&mut body_iter, &mut model, 0, header == "C4Dynamic")?;
    if grid.entries.is_empty() {
        return Err("Empty Mermaid C4 diagram");
    }
    lay_out(&mut grid, &config)?;
    for update in updates {
        apply_styles(&mut model, update)?;
    }
    let diagram = draw(&grid, &model, kind)?;
    match title {
        Some(title) => super::super::titled(diagram, title),
        None => Ok(diagram),
    }
}
