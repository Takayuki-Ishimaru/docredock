use super::*;

type Result<T> = std::result::Result<T, &'static str>;
const EXTERNAL: &str = "@caller";

enum Block {
    Call {
        from: usize,
        to: usize,
        first: usize,
    },
    Fragment {
        first: usize,
        depth: usize,
        kind: &'static str,
        label: String,
        comment: Option<String>,
    },
}

#[derive(Default)]
struct Parse {
    participants: Vec<Participant>,
    events: Vec<Event>,
    fragments: Vec<Fragment>,
    activations: Vec<Activation>,
    stack: Vec<Block>,
    declared: std::collections::BTreeSet<String>,
    used: std::collections::BTreeSet<usize>,
    comments: Vec<String>,
    reply: bool,
    last_closed: Option<&'static str>,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= MAX_NAME_CHARS
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}

fn dotted_call(input: &str) -> Result<(&str, &str)> {
    let (id, call) = input
        .split_once('.')
        .ok_or("ZenUML sync call requires a participant and method")?;
    let (id, call) = (id.trim(), call.trim());
    if !identifier(id) || !call_syntax(call) {
        return Err("Invalid ZenUML sync call");
    }
    Ok((id, call))
}

fn call_syntax(input: &str) -> bool {
    if let Some((name, args)) = input.split_once('(') {
        identifier(name.trim())
            && parentheses(&input[name.len()..])
            && input.ends_with(')')
            && !args.contains(['{', '}'])
    } else {
        identifier(input)
    }
}

fn parentheses(input: &str) -> bool {
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (index, c) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if let Some(mark) = quote {
            if c == '\\' {
                escaped = true;
            } else if c == mark {
                quote = None;
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                '(' => {
                    depth += 1;
                    if depth > 12 {
                        return false;
                    }
                }
                ')' if depth > 0 => {
                    depth -= 1;
                    if depth == 0 && index + 1 != input.len() {
                        return false;
                    }
                }
                ')' => return false,
                _ => {}
            }
        }
    }
    depth == 0 && quote.is_none()
}

impl Parse {
    fn participant(&mut self, id: &str) -> Result<usize> {
        if id != EXTERNAL && !identifier(id) {
            return Err("Invalid ZenUML participant ID");
        }
        if let Some(index) = self.participants.iter().position(|p| p.id == id) {
            return Ok(index);
        }
        if self.participants.len() >= MAX_PARTICIPANTS {
            return Err("Too many ZenUML participants");
        }
        let (label, kind) = if id == EXTERNAL {
            ("Caller", ParticipantKind::External)
        } else {
            (id, ParticipantKind::Default)
        };
        self.participants.push(Participant {
            id: id.to_owned(),
            label: label.to_owned(),
            kind,
        });
        Ok(self.participants.len() - 1)
    }

    fn actor(&mut self, input: &str, kind: ParticipantKind) -> Result<()> {
        let (id, alias) = super::split_name_and_alias(input)?;
        if !identifier(id) || !self.declared.insert(id.to_owned()) {
            return Err("Duplicate or invalid ZenUML participant declaration");
        }
        let label = alias.unwrap_or(id);
        let label = label
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(label);
        check_text_len(label, MAX_NAME_CHARS)?;
        let index = self.participant(id)?;
        self.participants[index].label = label.to_owned();
        self.participants[index].kind = kind;
        self.comments.clear();
        Ok(())
    }

    fn current_call(&self) -> Option<(usize, usize)> {
        self.stack.iter().rev().find_map(|block| match *block {
            Block::Call { from, to, .. } => Some((from, to)),
            Block::Fragment { .. } => None,
        })
    }

    fn sender(&mut self, explicit: Option<usize>) -> Result<usize> {
        if let Some(participant) = explicit.or_else(|| self.current_call().map(|(_, to)| to)) {
            Ok(participant)
        } else {
            self.participant(EXTERNAL)
        }
    }

    fn message(
        &mut self,
        from: usize,
        to: usize,
        kind: &'static str,
        label: &str,
    ) -> Result<usize> {
        check_text_len(label, MAX_TEXT_CHARS)?;
        if self.events.len() >= MAX_LINES
            || kind == "create" && (from == to || self.used.contains(&to))
        {
            return Err("Invalid or oversized ZenUML message list");
        }
        if !self.comments.is_empty() {
            let note = self.comments.drain(..).collect::<Vec<_>>().join(" ");
            check_text_len(&note, MAX_TEXT_CHARS)?;
            self.events.push(Event::Note {
                anchors: vec![from, to],
                side: None,
                text: note,
            });
        }
        let index = self.events.len();
        self.events.push(Event::Message {
            from,
            to,
            kind,
            text: label.to_owned(),
            arrow: Arrow {
                dashed: matches!(kind, "return" | "create"),
                end: if matches!(kind, "return" | "async") {
                    Head::Open
                } else {
                    Head::Block
                },
                ..Arrow::default()
            },
        });
        self.used.extend([from, to]);
        self.last_closed = None;
        Ok(index)
    }

    fn push(&mut self, block: Block) -> Result<()> {
        if self.stack.len() >= 12 {
            return Err("ZenUML block nesting exceeds limit");
        }
        self.stack.push(block);
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        let block = self.stack.pop().ok_or("Unmatched ZenUML block end")?;
        let last = self.events.len().saturating_sub(1);
        match block {
            Block::Call { to, first, .. } => {
                self.activations.push(Activation {
                    participant: to,
                    first,
                    last,
                    depth: 0,
                });
                self.last_closed = None;
            }
            Block::Fragment {
                first,
                depth,
                kind,
                label,
                comment,
            } => {
                self.fragments.push(Fragment {
                    first,
                    last,
                    depth,
                    kind,
                    label,
                    comment,
                    tint: None,
                    dividers: Vec::new(),
                });
                self.last_closed = Some(kind);
            }
        }
        Ok(())
    }

    fn fragment(&mut self, input: &str) -> Result<bool> {
        let candidates = [
            ("forEach", "loop"),
            ("foreach", "loop"),
            ("while", "loop"),
            ("for", "loop"),
            ("loop", "loop"),
            ("else if", "else-if"),
            ("if", "if"),
            ("else", "else"),
            ("opt", "opt"),
            ("par", "par"),
            ("try", "try"),
            ("catch", "catch"),
            ("finally", "finally"),
        ];
        let Some((key, kind, args)) = candidates.into_iter().find_map(|(key, kind)| {
            let args = input.strip_prefix(key)?;
            if args.is_empty() || args.starts_with(char::is_whitespace) || args.starts_with('(') {
                Some((key, kind, args.trim()))
            } else {
                None
            }
        }) else {
            return Ok(false);
        };
        if !args.is_empty()
            && (!args.starts_with('(') || !args.ends_with(')') || !parentheses(args))
        {
            return Err("Invalid ZenUML fragment condition");
        }
        match kind {
            "else" | "else-if" if !matches!(self.last_closed, Some("if" | "else-if")) => {
                return Err("ZenUML else has no preceding if")
            }
            "catch" if !matches!(self.last_closed, Some("try")) => {
                return Err("ZenUML catch has no preceding try")
            }
            "finally" if !matches!(self.last_closed, Some("try" | "catch")) => {
                return Err("ZenUML finally has no preceding try")
            }
            _ => {}
        }
        let label = if args.is_empty() {
            key.to_owned()
        } else {
            format!("{key} {args}")
        };
        check_text_len(&label, MAX_TEXT_CHARS)?;
        let comment = if self.comments.is_empty() {
            None
        } else {
            let comment = std::mem::take(&mut self.comments).join(" ");
            check_text_len(&comment, MAX_TEXT_CHARS)?;
            self.events.push(Event::FragmentGap);
            Some(comment)
        };
        let first = self.events.len();
        self.events.push(Event::FragmentGap);
        self.push(Block::Fragment {
            first,
            depth: self.stack.len(),
            kind,
            label,
            comment,
        })?;
        self.last_closed = None;
        Ok(true)
    }

    fn statement(&mut self, mut line: &str) -> Result<()> {
        while let Some(tail) = line.strip_prefix('}') {
            self.close()?;
            line = tail.trim_start();
        }
        if line.is_empty() {
            return Ok(());
        }
        if let Some(comment) = line
            .strip_prefix("//")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.comments.push(comment.to_owned());
            return Ok(());
        }
        if matches!(line, "@return" | "@reply") && !self.reply {
            self.reply = true;
            return Ok(());
        }
        if let Some(rest) = line.strip_prefix("return ") {
            let (from, to) = self
                .current_call()
                .ok_or("ZenUML return outside a sync call")?;
            if self.reply {
                return Err("ZenUML reply annotation must precede an arrow");
            }
            self.message(to, from, "return", rest.trim())?;
            return Ok(());
        }

        let opens = line.ends_with('{');
        let body = line.strip_suffix('{').unwrap_or(line).trim_end();
        if opens && self.fragment(body)? {
            return Ok(());
        }
        if let Some(rest) = body.strip_prefix("@Actor ") {
            return self.actor(rest, ParticipantKind::Actor);
        }
        if let Some(rest) = body.strip_prefix("@Database ") {
            return self.actor(rest, ParticipantKind::Database);
        }

        let (assignment, body) = body.split_once('=').map_or((None, body), |(left, right)| {
            let left = left.trim();
            if !left.is_empty() && left.split_ascii_whitespace().all(identifier) {
                (Some(left), right.trim_start())
            } else {
                (None, body)
            }
        });
        let explicit = body
            .split_once("->")
            .filter(|(id, _)| identifier(id.trim()));
        let (from, target) = if let Some((from, target)) = explicit {
            (Some(self.participant(from.trim())?), target.trim_start())
        } else {
            (None, body)
        };
        if explicit.is_some() && !opens && assignment.is_none() {
            if let Some((id, label)) = target
                .split_once(':')
                .filter(|(id, _)| identifier(id.trim()))
            {
                let to = self.participant(id.trim())?;
                let from = self.sender(from)?;
                let kind = if std::mem::take(&mut self.reply) {
                    "return"
                } else {
                    "async"
                };
                self.message(from, to, kind, label.trim())?;
                return Ok(());
            }
        }
        if self.reply {
            return Err("ZenUML reply annotation must precede an arrow");
        }
        if let Some(raw) = target.strip_prefix("new ") {
            let raw = raw.trim_start();
            if !call_syntax(raw) {
                return Err("Invalid ZenUML creation message");
            }
            let id = raw.split_once('(').map_or(raw, |(id, _)| id.trim());
            let to = self.participant(id)?;
            let from = self.sender(from)?;
            let first = self.message(from, to, "create", target)?;
            if opens {
                self.push(Block::Call { from, to, first })?;
            }
            return Ok(());
        }
        if explicit.is_some() || target.contains('.') || assignment.is_some() || opens {
            let (id, call) = dotted_call(target)?;
            let to = self.participant(id)?;
            let from = self.sender(from)?;
            let first = self.message(from, to, "sync", call)?;
            if opens {
                self.push(Block::Call { from, to, first })?;
            } else {
                self.activations.push(Activation {
                    participant: to,
                    first,
                    last: first,
                    depth: 0,
                });
                if let Some(assignment) = assignment {
                    let name = assignment
                        .split_ascii_whitespace()
                        .last()
                        .unwrap_or(assignment);
                    self.message(to, from, "return", name)?;
                }
            }
            return Ok(());
        }
        self.actor(body, ParticipantKind::Default)
    }
}

pub(super) fn render(source: &str) -> Result<super::super::Diagram> {
    validate_source(source)?;
    let mut lines = source.lines();
    if lines.next().map(str::trim) != Some("zenuml") {
        return Err("Invalid ZenUML header");
    }
    let mut title = "";
    let mut parsed = Parse::default();
    for (index, line) in lines.enumerate() {
        let line = line.trim();
        if index >= MAX_LINES {
            return Err("ZenUML contains too many lines");
        }
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if let Some(label) = line.strip_prefix("title ") {
            check_text_len(label, MAX_TEXT_CHARS)?;
            if !title.is_empty() {
                return Err("Duplicate ZenUML title");
            }
            title = label.trim();
        } else {
            parsed.statement(line)?;
        }
    }
    if !parsed.stack.is_empty()
        || parsed.reply
        || parsed.participants.is_empty()
        || !parsed
            .events
            .iter()
            .any(|event| matches!(event, Event::Message { .. }))
    {
        return Err("Empty or unclosed ZenUML diagram");
    }
    parsed.fragments.sort_by_key(|fragment| fragment.first);
    let layout = compute_layout(&parsed.participants, &parsed.events, false)?;
    let svg = build_svg(
        &parsed.participants,
        &parsed.events,
        &layout,
        None,
        Decorations {
            kind: "zenuml",
            fragments: &parsed.fragments,
            activations: &parsed.activations,
            boxes: &[],
            destroyed: &[],
            access_title: "",
            access_description: "",
        },
    );
    let diagram = super::super::Diagram {
        svg,
        width: layout.width,
        height: layout.height,
    };
    super::super::titled(diagram, title)
}
