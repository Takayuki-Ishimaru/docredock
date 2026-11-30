use super::*;

fn statement(line: &str) -> Option<&str> {
    let line = line.trim().trim_end_matches(';').trim_end();
    (!line.is_empty() && !line.starts_with("%%")).then_some(line)
}

fn quoted(text: &str, quote: char) -> GraphResult<(&str, &str)> {
    let text = text
        .strip_prefix(quote)
        .ok_or("Expected a quoted Mermaid label")?;
    let (value, rest) = text
        .split_once(quote)
        .ok_or("Unterminated Mermaid quotation")?;
    Ok((label(value)?, rest.trim_start()))
}

fn id(text: &str) -> GraphResult<(&str, &str)> {
    let text = text.trim_start();
    if text.starts_with('"') || text.starts_with('\u{60}') {
        let (key, rest) = quoted(text, text.chars().next().unwrap())?;
        return if key.is_empty() {
            Err("Empty Mermaid identifier")
        } else {
            Ok((key, rest))
        };
    }
    let mut length = 0;
    for (index, c) in text.char_indices() {
        if !(c.is_alphanumeric() || c == '_' || c == '-') || text[index..].starts_with("--") {
            break;
        }
        length = index + c.len_utf8();
    }
    if length == 0 || text[..length].starts_with('-') {
        return Err("Unsupported Mermaid graph identifier");
    }
    Ok((label(&text[..length])?, text[length..].trim_start()))
}

fn complete(text: &str) -> GraphResult<()> {
    if text.trim().is_empty() {
        Ok(())
    } else {
        Err("Unexpected Mermaid graph syntax")
    }
}

fn tagged<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(word)?;
    rest.starts_with(char::is_whitespace)
        .then(|| rest.trim_start())
}

fn common<'a>(graph: &mut Graph<'a>, line: &'a str) -> GraphResult<bool> {
    if let Some(direction) = tagged(line, "direction") {
        graph.direction = Direction::read(direction)?;
    } else if let Some(title) = tagged(line, "title") {
        graph.title = label(title)?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

fn add_member<'a>(node: &mut Node<'a>, member: &'a str) -> GraphResult<()> {
    if node.members.len() + node.methods.len() == 32 {
        return Err("Too many members in Mermaid graph node");
    }
    let member = label(member)?;
    if node.kind == NodeKind::Class && member.contains('(') {
        node.methods.push(member);
    } else {
        node.members.push(member);
    }
    Ok(())
}

fn state_id(line: &str) -> GraphResult<(&str, &str)> {
    let line = line.trim_start();
    if let Some(rest) = line.strip_prefix("[*]") {
        return Ok(("[*]", rest.trim_start()));
    }
    id(line)
}

fn state_node<'a>(graph: &mut Graph<'a>, name: &'a str, start: bool) -> GraphResult<usize> {
    if name != "[*]" {
        return graph.node(name, NodeKind::State);
    }
    let (id, title, kind) = if start {
        ("\0start", "Start", NodeKind::Start)
    } else {
        ("\0stop", "End", NodeKind::Stop)
    };
    let index = graph.node(id, kind)?;
    graph.nodes[index].title = title;
    Ok(index)
}

fn declare_state<'a>(graph: &mut Graph<'a>, declaration: &'a str) -> GraphResult<usize> {
    let (name, rest) = id(declaration)?;
    let (id, title, rest) = if let Some(alias) = tagged(rest, "as") {
        let (alias, rest) = id(alias)?;
        if declaration.starts_with('"') {
            (alias, name, rest)
        } else {
            (name, alias, rest)
        }
    } else {
        (name, name, rest)
    };
    let (kind, rest) = if rest.starts_with("<<") {
        let (tag, tail) = annotation(rest)?;
        let kind = match tag {
            "choice" => NodeKind::Choice,
            "fork" | "join" => NodeKind::Fork,
            _ => return Err("Unsupported Mermaid state annotation"),
        };
        (kind, tail)
    } else {
        (NodeKind::State, rest)
    };
    complete(rest)?;
    let slot = graph.node(id, kind)?;
    graph.nodes[slot].title = title;
    graph.nodes[slot].kind = kind;
    Ok(slot)
}

fn state_note<'a>(
    graph: &mut Graph<'a>,
    text: &'a str,
    lines: &mut impl Iterator<Item = &'a str>,
) -> GraphResult<()> {
    let (right, rest) = if let Some(rest) = text.strip_prefix("right of ") {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix("left of ") {
        (false, rest)
    } else {
        return Err("Unsupported placement for Mermaid state note");
    };
    let (state, body) = id(rest)?;
    let state = graph.node(state, NodeKind::State)?;
    let note = if let Some(body) = body.strip_prefix(':') {
        graph.add(body.trim_start(), NodeKind::Note)?
    } else {
        complete(body)?;
        let note = graph.add("", NodeKind::Note)?;
        loop {
            match lines.next().map(str::trim) {
                Some("end note") => break,
                Some("") => {}
                Some(line) => add_member(&mut graph.nodes[note], line)?,
                None => return Err("Unterminated Mermaid state note"),
            }
        }
        note
    };
    graph.nodes[note].beside = Some((state, right));
    let (from, to) = if right { (state, note) } else { (note, state) };
    graph.connect(Edge {
        from,
        to,
        dashed: true,
        ..Edge::default()
    })
}

pub(super) fn states<'a>(mut lines: impl Iterator<Item = &'a str>) -> GraphResult<Graph<'a>> {
    let mut count = 0;
    let graph = state_region(&mut lines, 0, &mut count)?;
    needs_unique_ids(&graph, &mut std::collections::BTreeSet::new())?;
    Ok(graph)
}

fn needs_unique_ids<'a>(
    graph: &Graph<'a>,
    seen: &mut std::collections::BTreeSet<&'a str>,
) -> GraphResult<()> {
    for &key in graph.ids.keys().filter(|key| !key.starts_with('\0')) {
        if !seen.insert(key) {
            return Err("Mermaid state ID is ambiguous across composite states");
        }
    }
    for child in graph
        .nodes
        .iter()
        .filter_map(|node| node.children.as_deref())
    {
        needs_unique_ids(child, seen)?;
    }
    Ok(())
}

fn state_region<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    depth: usize,
    count: &mut usize,
) -> GraphResult<Graph<'a>> {
    if depth > 4 {
        return Err("Mermaid composite state nesting too deep");
    }
    let mut graph = Graph::new("state");
    let mut closed = depth == 0;
    while let Some(raw) = lines.next() {
        let Some(line) = statement(raw) else {
            continue;
        };
        if line == "}" && depth > 0 {
            closed = true;
            break;
        }
        if common(&mut graph, line)? {
            continue;
        }
        if let Some(declaration) = tagged(line, "state") {
            if let Some(declaration) = declaration.strip_suffix('{') {
                let index = declare_state(&mut graph, declaration.trim_end())?;
                if graph.nodes[index].kind != NodeKind::State
                    || graph.nodes[index].children.is_some()
                {
                    return Err("Invalid Mermaid composite state declaration");
                }
                let children = state_region(lines, depth + 1, count)?;
                graph.nodes[index].children = Some(Box::new(children));
            } else {
                declare_state(&mut graph, declaration)?;
            }
            continue;
        }
        if let Some(note) = tagged(line, "note") {
            state_note(&mut graph, note, lines)?;
            continue;
        }
        let (from, rest) = state_id(line)?;
        if let Some(to) = rest.strip_prefix("-->") {
            let (to, tail) = state_id(to)?;
            let description = edge_label(tail)?;
            let from = state_node(&mut graph, from, true)?;
            let to = state_node(&mut graph, to, false)?;
            graph.connect(Edge {
                from,
                to,
                label: description,
                ends: [End::None, End::Arrow],
                ..Edge::default()
            })?;
        } else if from != "[*]" {
            let index = graph.node(from, NodeKind::State)?;
            if let Some(description) = rest.strip_prefix(':') {
                add_member(&mut graph.nodes[index], description.trim_start())?;
            } else {
                complete(rest)?;
            }
        } else {
            return Err("Mermaid initial state needs a transition");
        }
    }
    if !closed {
        return Err("Unterminated Mermaid composite state");
    }
    *count += graph.nodes.len();
    if *count > MAX_NODES {
        return Err("Too many nodes in Mermaid composite states");
    }
    Ok(graph)
}

fn optional_quoted(rest: &str) -> GraphResult<(&str, &str)> {
    if rest.starts_with('"') {
        quoted(rest, '"')
    } else {
        Ok(("", rest))
    }
}

fn edge_label(tail: &str) -> GraphResult<&str> {
    if let Some(text) = tail.strip_prefix(':') {
        let text = text.trim_start();
        if text.starts_with('"') {
            let (value, rest) = quoted(text, '"')?;
            complete(rest)?;
            Ok(value)
        } else {
            Ok(text)
        }
    } else {
        complete(tail)?;
        Ok("")
    }
}

fn annotation(input: &str) -> GraphResult<(&str, &str)> {
    let text = input
        .strip_prefix("<<")
        .ok_or("Invalid Mermaid graph annotation")?;
    let (annotation, rest) = text
        .split_once(">>")
        .ok_or("Unterminated Mermaid graph annotation")?;
    Ok((label(annotation)?, rest.trim_start()))
}

fn class_link(input: &str) -> GraphResult<(&str, [End; 2], bool)> {
    let (left, input) = [
        ("<|", End::Triangle),
        ("<", End::Arrow),
        ("*", End::Diamond(true)),
        ("o", End::Diamond(false)),
    ]
    .into_iter()
    .find_map(|(prefix, end)| input.strip_prefix(prefix).map(|input| (end, input)))
    .unwrap_or((End::None, input));
    let (dashed, input) = if let Some(input) = input.strip_prefix("--") {
        (false, input)
    } else if let Some(input) = input.strip_prefix("..") {
        (true, input)
    } else {
        return Err("Invalid Mermaid class relationship");
    };
    let (right, input) = [
        ("|>", End::Triangle),
        (">", End::Arrow),
        ("*", End::Diamond(true)),
        ("o", End::Diamond(false)),
    ]
    .into_iter()
    .find_map(|(prefix, end)| {
        let tail = input.strip_prefix(prefix)?;
        // Disambiguate an aggregation marker from an adjacent ID starting with o.
        (prefix != "o" || tail.starts_with(char::is_whitespace)).then_some((end, tail))
    })
    .unwrap_or((End::None, input));
    Ok((input.trim_start(), [left, right], dashed))
}

fn er_link(input: &str) -> GraphResult<(&str, [End; 2], bool)> {
    let (left, input) = [
        ("||", false, false),
        ("|o", true, false),
        ("}|", false, true),
        ("}o", true, true),
    ]
    .into_iter()
    .find_map(|(prefix, optional, many)| {
        input
            .strip_prefix(prefix)
            .map(|rest| (End::Cardinal { optional, many }, rest))
    })
    .ok_or("Unsupported left Mermaid ER cardinality")?;
    let (dashed, input) = if let Some(input) = input.strip_prefix("--") {
        (false, input)
    } else if let Some(input) = input.strip_prefix("..") {
        (true, input)
    } else {
        return Err("Invalid Mermaid ER relationship");
    };
    let (right, input) = [
        ("||", false, false),
        ("o|", true, false),
        ("|{", false, true),
        ("o{", true, true),
    ]
    .into_iter()
    .find_map(|(prefix, optional, many)| {
        input
            .strip_prefix(prefix)
            .map(|rest| (End::Cardinal { optional, many }, rest))
    })
    .ok_or("Unsupported right Mermaid ER cardinality")?;
    Ok((input.trim_start(), [left, right], dashed))
}

fn panel<'a>(node: &mut Node<'a>, input: &'a str) -> GraphResult<bool> {
    let mut rest = input;
    if let Some(alias) = rest.strip_prefix('[') {
        let (text, tail) = quoted(alias.trim_start(), '"')?;
        rest = tail
            .strip_prefix(']')
            .ok_or("Unclosed Mermaid graph alias")?
            .trim_start();
        node.title = text;
    }
    if rest.starts_with("<<") && node.kind == NodeKind::Class {
        let (tag, tail) = annotation(rest)?;
        node.annotation = Some(tag);
        rest = tail;
    }
    if let Some(body) = rest.strip_prefix('{') {
        let body = body.trim();
        if body.is_empty() {
            return Ok(true);
        }
        let body = body
            .strip_suffix('}')
            .ok_or("Unsupported Mermaid panel body syntax")?
            .trim();
        if !body.is_empty() {
            add_member(node, body)?;
        }
    } else {
        complete(rest)?;
    }
    Ok(false)
}

fn class_note<'a>(graph: &mut Graph<'a>, text: &'a str) -> GraphResult<()> {
    let (subject, rest) = if let Some(rest) = tagged(text, "for") {
        let (subject, rest) = id(rest)?;
        (Some(subject), rest)
    } else {
        (None, text)
    };
    let (caption, tail) = quoted(rest, '"')?;
    complete(tail)?;
    let note = graph.add(caption, NodeKind::Note)?;
    if let Some(subject) = subject {
        let class = graph.node(subject, NodeKind::Class)?;
        graph.nodes[note].beside = Some((class, true));
        graph.connect(Edge {
            from: class,
            to: note,
            dashed: true,
            ..Edge::default()
        })?;
    }
    Ok(())
}

pub(super) fn relations<'a>(
    lines: impl Iterator<Item = &'a str>,
    entity: bool,
) -> GraphResult<Graph<'a>> {
    let mut body: Option<usize> = None;
    let kind = if entity {
        NodeKind::Entity
    } else {
        NodeKind::Class
    };
    let mut graph = Graph::new(if entity {
        "entity-relationship"
    } else {
        "class"
    });
    for line in lines.filter_map(statement) {
        if let Some(index) = body {
            if line == "}" {
                body = None;
            } else if !entity && line.starts_with("<<") {
                let (tag, tail) = annotation(line)?;
                complete(tail)?;
                graph.nodes[index].annotation = Some(tag);
            } else {
                add_member(&mut graph.nodes[index], line)?;
            }
            continue;
        }
        if common(&mut graph, line)? {
            continue;
        }
        if !entity {
            if let Some(declaration) = tagged(line, "class") {
                let (key, rest) = id(declaration)?;
                let index = graph.node(key, kind)?;
                body = panel(&mut graph.nodes[index], rest)?.then_some(index);
                continue;
            }
            if let Some(note) = tagged(line, "note") {
                class_note(&mut graph, note)?;
                continue;
            }
            if line.starts_with("<<") {
                let (tag, tail) = annotation(line)?;
                let (key, tail) = id(tail)?;
                complete(tail)?;
                let index = graph.node(key, kind)?;
                graph.nodes[index].annotation = Some(tag);
                continue;
            }
        }
        let (key, rest) = id(line)?;
        if entity && (rest.is_empty() || rest.starts_with(['[', '{'])) {
            let index = graph.node(key, kind)?;
            body = panel(&mut graph.nodes[index], rest)?.then_some(index);
            continue;
        }
        if !entity {
            if let Some(member) = rest.strip_prefix(':') {
                let index = graph.node(key, kind)?;
                add_member(&mut graph.nodes[index], member.trim_start())?;
                continue;
            }
        }
        let (start, rest) = optional_quoted(rest)?;
        let (tail, ends, dashed) = if entity {
            er_link(rest)?
        } else {
            class_link(rest)?
        };
        let (stop, tail) = optional_quoted(tail)?;
        let (other, tail) = id(tail)?;
        let description = edge_label(tail)?;
        let from = graph.node(key, kind)?;
        let to = graph.node(other, kind)?;
        graph.connect(Edge {
            from,
            to,
            label: description,
            ends,
            dashed,
            multiplicity: [start, stop],
        })?;
    }
    if body.is_some() {
        return Err("Unterminated Mermaid graph member list");
    }
    Ok(graph)
}

fn mindmap_caption(line: &str) -> GraphResult<(&str, NodeKind)> {
    let Ok((_, suffix)) = id(line) else {
        return Ok((label(line)?, NodeKind::Box));
    };
    for (open, close, kind) in [
        ("((", "))", NodeKind::Circle),
        ("{{", "}}", NodeKind::Hexagon),
        ("[", "]", NodeKind::Box),
        ("(", ")", NodeKind::Round),
        ("))", "((", NodeKind::Round),
        (")", "(", NodeKind::Round),
    ] {
        if let Some(body) = suffix.strip_prefix(open) {
            let body = body
                .strip_suffix(close)
                .ok_or("Unclosed Mermaid mindmap label")?;
            return Ok((label(body.trim_matches('"'))?, kind));
        }
    }
    Ok((label(line)?, NodeKind::Box))
}

pub(super) fn mindmap<'a>(lines: impl Iterator<Item = &'a str>) -> GraphResult<Graph<'a>> {
    let mut graph = Graph::new("mindmap");
    let mut parents: Vec<(usize, usize)> = Vec::new();
    for raw in lines {
        let Some(line) = statement(raw) else {
            continue;
        };
        if line.starts_with("::") {
            return Err("Unsupported Mermaid mindmap styling or icon");
        }
        let indent: usize = raw
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum();
        while parents.last().is_some_and(|&(depth, _)| depth >= indent) {
            parents.pop();
        }
        let (title, kind) = mindmap_caption(line)?;
        let to = graph.add(title, kind)?;
        graph.nodes[to].rich_title = if let Some(content) = title
            .strip_prefix('`')
            .and_then(|title| title.strip_suffix('`'))
        {
            Some(inline_label::parse(content, 28)?)
        } else {
            inline_label::plain_breaks(title, 28)?
        };
        if let Some(&(_, from)) = parents.last() {
            graph.connect(Edge {
                from,
                to,
                ..Edge::default()
            })?;
        } else if to != 0 {
            return Err("Mermaid mindmap requires a single root");
        }
        parents.push((indent, to));
    }
    Ok(graph)
}

pub(super) fn requirements<'a>(lines: impl Iterator<Item = &'a str>) -> GraphResult<Graph<'a>> {
    let mut graph = Graph::new("requirement");
    let mut panel: Option<usize> = None;
    let mut links = Vec::new();
    for line in lines.filter_map(statement) {
        if let Some(index) = panel {
            if line == "}" {
                panel = None;
                continue;
            }
            let (field, value) = line
                .split_once(':')
                .ok_or("Invalid Mermaid requirement property")?;
            let member = &mut graph.nodes[index];
            let field = field.trim();
            let allowed = if member.annotation == Some("element") {
                &["type", "docref"][..]
            } else {
                &["id", "text", "risk", "verifymethod"][..]
            };
            if !allowed.contains(&field)
                || value.trim().is_empty()
                || member.members.iter().any(|text| {
                    text.split_once(':')
                        .is_some_and(|(key, _)| key.trim() == field)
                })
            {
                return Err("Invalid or duplicate Mermaid requirement property");
            }
            add_member(member, line)?;
            continue;
        }
        if common(&mut graph, line)? {
            continue;
        }
        let (word, rest) = id(line)?;
        if matches!(
            word,
            "requirement"
                | "functionalRequirement"
                | "interfaceRequirement"
                | "performanceRequirement"
                | "physicalRequirement"
                | "designConstraint"
                | "element"
        ) {
            let (key, tail) = id(rest)?;
            if graph.ids.contains_key(key) {
                return Err("Duplicate Mermaid requirement or element");
            }
            let index = graph.node(key, NodeKind::Entity)?;
            graph.nodes[index].annotation = Some(word);
            match tail {
                "{" => panel = Some(index),
                "{}" | "{ }" => {}
                _ => return Err("Expected Mermaid requirement properties"),
            }
        } else {
            let forward = !rest.starts_with("<-");
            let rest = rest
                .strip_prefix(if forward { "-" } else { "<-" })
                .ok_or("Invalid Mermaid requirement relationship")?;
            let (kind, tail) = id(rest)?;
            if !matches!(
                kind,
                "contains" | "copies" | "derives" | "satisfies" | "verifies" | "refines" | "traces"
            ) {
                return Err("Unsupported Mermaid requirement relationship");
            }
            let tail = tail
                .strip_prefix(if forward { "->" } else { "-" })
                .ok_or("Invalid Mermaid requirement arrow")?;
            let (other, tail) = id(tail)?;
            complete(tail)?;
            if links.len() == MAX_EDGES {
                return Err("Too many Mermaid requirement links");
            }
            links.push(if forward {
                (word, other, kind)
            } else {
                (other, word, kind)
            });
        }
    }
    if panel.is_some() {
        return Err("Unterminated Mermaid requirement properties");
    }
    for (from, to, label) in links {
        let &from = graph
            .ids
            .get(from)
            .ok_or("Unknown Mermaid requirement relationship source")?;
        let &to = graph
            .ids
            .get(to)
            .ok_or("Unknown Mermaid requirement relationship target")?;
        graph.connect(Edge {
            from,
            to,
            label,
            ends: [End::None, End::Arrow],
            ..Edge::default()
        })?;
    }
    Ok(graph)
}
