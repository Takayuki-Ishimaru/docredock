use super::*;

struct Item<'a> {
    id: &'a str,
    title: Cow<'a, str>,
    shape: Shape,
    parent: Option<&'a str>,
    group: bool,
}

struct RawLink<'a> {
    from: &'a str,
    to: &'a str,
    start: Side,
    end: Side,
    from_group: bool,
    to_group: bool,
    left: bool,
    right: bool,
}

struct Alignment<'a> {
    across: bool,
    members: Vec<&'a str>,
}

fn name(text: &str) -> Result<&str> {
    let (key, tail) = take_id(text)?;
    if tail.trim().is_empty() {
        Ok(key)
    } else {
        Err("Invalid Mermaid architecture identifier")
    }
}

fn read_item<'a>(declaration: &'a str, group: bool, junction: bool) -> Result<Item<'a>> {
    let (id, tail) = take_id(declaration)?;
    let mut tail = tail.trim_start();
    let mut icon = "";
    if let Some(rest) = tail.strip_prefix('(') {
        if junction {
            return Err("A Mermaid junction cannot have an icon");
        }
        let (value, rest) = rest
            .split_once(')')
            .ok_or("Unterminated Mermaid architecture icon")?;
        icon = value.trim();
        if icon.is_empty()
            || !icon
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
        {
            return Err("Invalid Mermaid architecture icon");
        }
        tail = rest.trim_start();
    }
    let mut title = Cow::Borrowed(if junction { "" } else { id });
    if let Some(rest) = tail.strip_prefix('[') {
        if junction {
            return Err("A Mermaid junction cannot have a title");
        }
        let (text, rest) = label(rest, "]")?;
        title = text;
        tail = rest.trim_start();
    }
    let parent = if tail.is_empty() {
        None
    } else {
        let key = tail
            .strip_prefix("in ")
            .ok_or("Expected a Mermaid architecture parent")?;
        Some(name(key)?)
    };
    let shape = match icon {
        "" if junction => Shape::Junction,
        "cloud" => Shape::Cloud,
        "database" => Shape::Cylinder,
        "disk" => Shape::Disk,
        "internet" => Shape::Internet,
        "server" => Shape::Server,
        "" => Shape::Rounded,
        _ => {
            // Keep the supplied icon name visible without depending on an icon pack.
            title = Cow::Owned(format!("{title}\n({icon})"));
            Shape::Rounded
        }
    };
    Ok(Item {
        id,
        title,
        shape,
        parent,
        group,
    })
}

fn endpoint(text: &str) -> Result<(&str, bool)> {
    let text = text.trim();
    if let Some(id) = text.strip_suffix("{group}") {
        Ok((name(id)?, true))
    } else {
        Ok((name(text)?, false))
    }
}

fn edge(line: &str) -> Result<RawLink<'_>> {
    let (left, rest) = line
        .split_once(':')
        .ok_or("Expected a Mermaid architecture source port")?;
    let (from, from_group) = endpoint(left)?;
    let token = rest.trim_start();
    let direction = token
        .get(..1)
        .ok_or("Missing Mermaid architecture source side")?;
    let start = Side::read(direction)?;
    let rest = token[1..].trim_start();
    let (left, right, tail) = [
        ("<-->", true, true),
        ("<--", true, false),
        ("-->", false, true),
        ("--", false, false),
    ]
    .into_iter()
    .find_map(|(symbol, left, right)| rest.strip_prefix(symbol).map(|tail| (left, right, tail)))
    .ok_or("Unsupported Mermaid architecture edge")?;
    let (side, target) = tail
        .split_once(':')
        .ok_or("Expected a Mermaid architecture target port")?;
    let end = Side::read(side.trim())?;
    let (to, to_group) = endpoint(target)?;
    if from == to {
        return Err("An architecture connector needs distinct endpoints");
    }
    Ok(RawLink {
        from,
        to,
        start,
        end,
        from_group,
        to_group,
        left,
        right,
    })
}

fn blank(span: usize) -> Block<'static> {
    Block {
        id: None,
        title: Cow::Borrowed(""),
        shape: Shape::Box,
        arrows: 0,
        span,
        inside: None,
        space: true,
    }
}

fn assemble<'a>(
    parent: Option<&'a str>,
    items: &BTreeMap<&'a str, Item<'a>>,
    order: &[&'a str],
    alignments: &[Alignment<'a>],
    model: &mut Model<'a>,
    depth: usize,
) -> Result<Grid<'a>> {
    if depth > 5 {
        return Err("Mermaid architecture nesting exceeds limit");
    }
    let children: Vec<_> = order
        .iter()
        .copied()
        .filter(|key| items[key].parent == parent)
        .collect();
    let mut widths = children.len().clamp(1, 3);
    for alignment in alignments
        .iter()
        .filter(|rule| rule.across && items[rule.members[0]].parent == parent)
    {
        widths = widths.max(alignment.members.len());
    }
    if widths > MAX_COLUMNS {
        return Err("Mermaid architecture alignment exceeds layout bounds");
    }
    let mut grid = Grid {
        columns: Some(widths),
        entries: Vec::new(),
    };
    let mut consumed = BTreeSet::new();
    let append = |key: &'a str, model: &mut Model<'a>| -> Result<Block<'a>> {
        let item = &items[key];
        let nested = if item.group {
            let nested = assemble(Some(item.id), items, order, alignments, model, depth + 1)?;
            (!nested.entries.is_empty()).then_some(nested)
        } else {
            None
        };
        let block = Block {
            id: Some(key),
            title: item.title.clone(),
            shape: item.shape,
            arrows: 0,
            span: 1,
            inside: nested,
            space: false,
        };
        model.add(&block)?;
        Ok(block)
    };
    let mut column = 0;
    for key in children {
        if !consumed.insert(key) {
            continue;
        }
        if let Some(rule) = alignments.iter().find(|rule| rule.members.contains(&key)) {
            if column > 0 {
                grid.entries.push(blank(widths - column));
                column = 0;
            }
            for &member in &rule.members {
                consumed.insert(member);
                grid.entries.push(append(member, model)?);
                if !rule.across && widths > 1 {
                    grid.entries.push(blank(widths - 1));
                }
            }
            if rule.across && rule.members.len() < widths {
                grid.entries.push(blank(widths - rule.members.len()));
            }
        } else {
            grid.entries.push(append(key, model)?);
            column = (column + 1) % widths;
        }
    }
    Ok(grid)
}

pub(super) fn render(source: &str) -> Result<Diagram> {
    let mut body = source.lines();
    let header = body.next().unwrap_or("").trim().trim_end_matches(';');
    if !matches!(header, "architecture-beta" | "architecture") {
        return Err("Invalid Mermaid architecture header");
    }
    let mut items = BTreeMap::new();
    let mut order = Vec::new();
    let mut links = Vec::new();
    let mut alignments = Vec::new();
    let mut title = "";
    for line in body {
        let line = line.trim().trim_end_matches(';').trim_end();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim_start();
        match word {
            "group" | "service" | "junction" => {
                let item = read_item(rest, word == "group", word == "junction")?;
                if items.len() == MAX_CELLS || items.contains_key(item.id) {
                    return Err("Repeated or excessive Mermaid architecture nodes");
                }
                order.push(item.id);
                items.insert(item.id, item);
            }
            "title" => {
                if !title.is_empty() || rest.is_empty() || rest.chars().count() > 240 {
                    return Err("Invalid Mermaid architecture title");
                }
                title = rest;
            }
            "align" => {
                let (axis, rest) = rest
                    .split_once(char::is_whitespace)
                    .ok_or("Missing Mermaid align axis")?;
                let across = match axis {
                    "row" => true,
                    "column" => false,
                    _ => return Err("Unsupported Mermaid architecture alignment"),
                };
                let members = rest
                    .split_ascii_whitespace()
                    .map(name)
                    .collect::<Result<Vec<_>>>()?;
                if !(2..=MAX_COLUMNS).contains(&members.len()) || alignments.len() == MAX_CELLS / 2
                {
                    return Err("Mermaid architecture alignment exceeds limits");
                }
                alignments.push(Alignment { across, members });
            }
            _ => {
                if links.len() == MAX_EDGES {
                    return Err("Too many Mermaid architecture connectors");
                }
                links.push(edge(line)?);
            }
        }
    }
    if items.is_empty() {
        return Err("Empty Mermaid architecture");
    }
    for item in items.values() {
        if let Some(parent) = item.parent {
            if !items.get(parent).is_some_and(|root| root.group) {
                return Err("Invalid Mermaid architecture containment");
            }
        }
    }
    let mut aligned = BTreeSet::new();
    for alignment in &alignments {
        let first = items
            .get(alignment.members[0])
            .ok_or("Unknown Mermaid architecture alignment node")?;
        for member in &alignment.members {
            let item = items
                .get(member)
                .ok_or("Unknown Mermaid architecture alignment node")?;
            if item.group || item.parent != first.parent || !aligned.insert(*member) {
                return Err(
                    "Unsupported overlapping or cross-group Mermaid architecture alignment",
                );
            }
        }
    }
    let mut model = Model::default();
    let grid = assemble(None, &items, &order, &alignments, &mut model, 0)?;
    if model.ids.len() != items.len() {
        return Err("Mermaid architecture has a cycle in its group structure");
    }
    for link in links {
        let pin = |key: &str, side, group| -> Result<Pin<'_>> {
            let item = items
                .get(key)
                .ok_or("Unknown Mermaid architecture endpoint")?;
            if item.group {
                return Err("Mermaid architecture links need a service or junction");
            }
            let boundary = if group {
                Some(item.parent.ok_or("Mermaid group port needs a parent")?)
            } else {
                None
            };
            Ok(Pin { side, boundary })
        };
        model.links.push(Link {
            from: link.from,
            to: link.to,
            title: Cow::Borrowed(""),
            left: link.left,
            right: link.right,
            dashed: false,
            ports: Some([
                pin(link.from, link.start, link.from_group)?,
                pin(link.to, link.end, link.to_group)?,
            ]),
        });
    }
    let diagram = draw(&grid, &model, "architecture")?;
    super::super::titled(diagram, title)
}
