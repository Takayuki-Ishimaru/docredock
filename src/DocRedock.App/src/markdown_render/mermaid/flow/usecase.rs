use super::*;

fn label_alias(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn quoted(input: &str) -> Result<(String, &str), &'static str> {
    let mut chars = input
        .strip_prefix('"')
        .ok_or("Use case label must be quoted")?
        .char_indices();
    let mut label = String::new();
    while let Some((index, character)) = chars.next() {
        match character {
            '"' => {
                let tail = &input[index + 2..];
                let label = label
                    .strip_prefix('`')
                    .and_then(|label| label.strip_suffix('`'))
                    .unwrap_or(&label)
                    .to_owned();
                if label.trim().is_empty() || label.chars().count() > 300 {
                    return Err("Invalid use case label length");
                }
                return Ok((label, tail.trim_start()));
            }
            '\\' => match chars.next() {
                Some((_, c @ ('"' | '\\'))) => label.push(c),
                _ => return Err("Invalid use case label escape"),
            },
            _ => label.push(character),
        }
    }
    Err("Unclosed use case label")
}

fn is_actor(shape: Shape) -> bool {
    matches!(
        shape,
        Shape::Actor | Shape::ActorHollow | Shape::ActorAwesome | Shape::ActorIcon
    )
}

pub(super) fn read_node(
    model: &mut Model,
    statement: &str,
    explicit: bool,
) -> Result<usize, &'static str> {
    let statement = statement.trim();
    let (statement, class) = class_suffix(statement);
    let (statement, actor) = statement
        .strip_prefix("actor ")
        .map_or((statement, false), |tail| (tail.trim(), true));
    let (base, stereotype) = if let Some((base, tail)) = statement.rsplit_once("<<") {
        let label = tail
            .trim_end()
            .strip_suffix(">>")
            .ok_or("Unclosed use case stereotype")?
            .trim();
        if label.is_empty() || label.chars().count() > 45 || label.contains(['<', '>']) {
            return Err("Invalid use case stereotype");
        }
        (base.trim_end(), Some(label))
    } else {
        (statement, None)
    };
    let (base, metadata) =
        base.rsplit_once("@{")
            .map_or(Ok::<_, &'static str>((base, None)), |(base, tail)| {
                let tail = tail.strip_suffix('}').ok_or("Unclosed use case metadata")?;
                Ok((base.trim_end(), Some(tail)))
            })?;
    let (id, shape, label) = if base.starts_with('"') {
        let (label, tail) = quoted(base)?;
        if actor || !tail.is_empty() {
            return Err("Use case quoted aliases apply to standalone use cases");
        }
        (label_alias(&label), Some(Shape::Ellipse), Some(label))
    } else {
        let (id, shape, label) =
            parse_node_token(base).ok_or("Unsupported use case node syntax")?;
        if id.contains('-') {
            return Err("Invalid use case identifier");
        }
        let shape = match (actor, shape) {
            (true, None | Some(Shape::Round)) => Some(Shape::Actor),
            (false, Some(Shape::Round)) => Some(Shape::Ellipse),
            (false, None | Some(Shape::Box)) => shape,
            _ => return Err("Unsupported use case node shape"),
        };
        (id.to_owned(), shape, label)
    };
    if model.groups.contains_key(&id) && explicit {
        return Err("Use case identifier is already used by a boundary");
    }
    let mut shape = shape;
    let mut business = false;
    let mut kind_seen = false;
    let mut icon_seen = false;
    if let Some(metadata) = metadata {
        for item in metadata.split(',') {
            let (key, value) = item.split_once(':').ok_or("Invalid use case metadata")?;
            let value = strip_quotes(value.trim());
            match key.trim() {
                "business" if !business && value == "true" => business = true,
                "business" if !business && value == "false" => {}
                "type" if actor && !kind_seen => {
                    kind_seen = true;
                    shape = Some(match value.as_str() {
                        "normal" => Shape::Actor,
                        "hollow" => Shape::ActorHollow,
                        "awesome" => Shape::ActorAwesome,
                        _ => return Err("Unsupported use case actor type"),
                    });
                }
                "icon"
                    if actor
                        && !icon_seen
                        && !value.is_empty()
                        && value.len() <= 70
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b)) =>
                {
                    icon_seen = true
                }
                _ => return Err("Unsupported use case metadata property"),
            }
        }
    }
    if icon_seen {
        if business || shape != Some(Shape::Actor) {
            return Err("Icon actor cannot use business or alternate actor type");
        }
        shape = Some(Shape::ActorIcon);
    }
    if business
        && !matches!(
            shape,
            None | Some(Shape::Actor | Shape::ActorHollow | Shape::Ellipse)
        )
    {
        return Err("Business metadata needs an ellipse or a normal or hollow actor");
    }
    let label = label.or_else(|| shape.map(|_| id.clone()));
    let index = model.node(&id, shape, label, explicit || shape.is_some())?;
    if let Some(class) = class {
        model.styles.assign(&id, class)?;
    }
    let node = &mut model.nodes[index];
    if let Some(stereotype) = stereotype {
        node.stereotype = Some(stereotype.to_owned());
    }
    node.business |= business;
    Ok(index)
}

fn boundary(model: &mut Model, body: &str) -> Result<(), &'static str> {
    let (body, class) = class_suffix(body.trim());
    let (title, id) = if body.starts_with('"') {
        let (title, tail) = quoted(body)?;
        if !tail.is_empty() {
            return Err("Unexpected syntax after use case boundary");
        }
        let id = label_alias(&title);
        (title, id)
    } else if styles::identifier(body) && !body.contains('-') {
        (body.to_owned(), body.to_owned())
    } else {
        return Err("Use case boundary requires an ID or a quoted title");
    };
    if let Some(class) = class {
        model.styles.assign(&id, class)?;
    }
    model.add_group(Some(&id), title)
}

fn note(model: &mut Model, body: &str) -> Result<(), &'static str> {
    let (target, raw) = body
        .split_once(char::is_whitespace)
        .ok_or("Missing use case note label")?;
    if !styles::identifier(target) || target.contains('-') {
        return Err("Invalid use case note target");
    }
    let (label, tail) = quoted(raw.trim_start())?;
    if !tail.is_empty() {
        return Err("Unexpected syntax after use case note");
    }
    let target = model.node(target, None, None, false)?;
    let id = format!("_drmd_note_{}", model.nodes.len());
    if model.ids.contains_key(&id) {
        return Err("Use case note ID conflict");
    }
    let note = model.node(&id, Some(Shape::Note), Some(label), true)?;
    model.add_edge(
        note,
        target,
        Connector::new(Link::Dashed, Head::None, "note"),
        None,
        None,
    )
}

pub(super) fn parse(statements: &[String]) -> Result<Model, &'static str> {
    if !matches!(
        statements.first().map(String::as_str),
        Some("usecase-beta" | "usecase")
    ) {
        return Err("Invalid Mermaid use case header");
    }
    let mut model = Model::new(Mode::UseCase);
    let mut boundary_types = Vec::new();
    for line in &statements[1..] {
        if line == "end" {
            model.close_group()?;
        } else if let Some(direction) = line.strip_prefix("direction ") {
            if model.lane.is_some() {
                return Err("Use case direction must be outside boundaries");
            }
            model.dir = Dir::read(direction.trim())?;
        } else if let Some(body) = line.strip_prefix("systemBoundary ") {
            boundary(&mut model, body)?;
        } else if let Some(body) = line.strip_prefix("note for ") {
            note(&mut model, body)?;
        } else if model.styles.parse(line)? {
            continue;
        } else if let Some((id, rest)) = line.split_once("@{") {
            let id = id.trim_end();
            let metadata = rest.strip_suffix('}').map(str::trim);
            if styles::identifier(id)
                && matches!(metadata, Some("type: package" | "type: rectangle"))
            {
                boundary_types.push((id, metadata == Some("type: package")));
            } else {
                parse_body(&mut model, line)?;
            }
        } else {
            parse_body(&mut model, line)?;
        }
    }
    for (id, package) in boundary_types {
        let index = model
            .groups
            .get(id)
            .ok_or("Unknown Mermaid use case boundary")?;
        model.lanes[*index].package = package;
    }
    let model = model.resolve()?;
    for edge in &model.edges {
        let from = model.nodes[edge.from].shape;
        let to = model.nodes[edge.to].shape;
        let pair = [from, to];
        let usecases = pair
            .iter()
            .all(|s| matches!(s, Shape::Ellipse | Shape::Box));
        let actors = pair.into_iter().all(is_actor);
        match edge.kind {
            "include" | "extend" if !usecases => {
                return Err("Use case dependency endpoints must be use cases")
            }
            "generalization" if !(usecases || actors) => {
                return Err("Incompatible use case generalization endpoints")
            }
            "note" if to == Shape::Note => return Err("A note cannot attach to another note"),
            _ => {}
        }
    }
    Ok(model)
}
