use std::collections::BTreeSet;

use super::{
    caption, split_name_and_alias, Activation, Arrow, Event, Fragment, Head, Numbering,
    Participant, ParticipantBox, ParticipantKind, MAX_LINES, MAX_NAME_CHARS, MAX_PARTICIPANTS,
    MAX_TEXT_CHARS,
};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
pub(super) struct Notation {
    pub(super) participants: Vec<Participant>,
    pub(super) events: Vec<Event>,
    pub(super) fragments: Vec<Fragment>,
    pub(super) activations: Vec<Activation>,
    pub(super) boxes: Vec<ParticipantBox>,
    pub(super) destroyed: Vec<(usize, usize)>,
    pub(super) numbering: Option<Numbering>,
    pub(super) title: String,
    pub(super) access_title: String,
    pub(super) access_description: String,
}

enum Lifetime {
    Create(usize),
    Destroy(usize),
}

struct OpenBox {
    first: usize,
    fill: String,
    label: String,
}

#[derive(Default)]
struct Parser {
    result: Notation,
    declared: BTreeSet<usize>,
    open: Vec<Fragment>,
    active: Vec<Vec<usize>>,
    pending: Option<Lifetime>,
    grouping: Option<OpenBox>,
    current_numbering: Option<(f64, f64, usize)>,
    numbering_enabled: bool,
    message_count: usize,
}

fn word(input: &str) -> (&str, &str) {
    let input = input.trim_start();
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    (&input[..end], input[end..].trim_start())
}

fn identifier(input: &str) -> bool {
    !input.is_empty()
        && input.chars().count() <= MAX_NAME_CHARS
        && input
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn unquote(raw: &str) -> Result<&str> {
    let raw = raw.trim();
    match raw.as_bytes().first() {
        Some(b'"') => raw[1..]
            .strip_suffix('"')
            .ok_or("Unterminated Mermaid sequence string"),
        Some(b'\'') => raw[1..]
            .strip_suffix('\'')
            .ok_or("Unterminated Mermaid sequence string"),
        _ => Ok(raw),
    }
}

fn participant_spec(input: &str, actor: bool) -> Result<(&str, String, ParticipantKind)> {
    let kind = if actor {
        ParticipantKind::Actor
    } else {
        ParticipantKind::Default
    };
    let Some((id, raw)) = input.split_once("@{") else {
        let (id, alias) = split_name_and_alias(input)?;
        return Ok((
            id,
            caption(unquote(alias.unwrap_or(id))?, MAX_NAME_CHARS)?,
            kind,
        ));
    };
    let id = id.trim();
    let raw = raw
        .strip_suffix('}')
        .ok_or("Unterminated Mermaid participant configuration")?;
    let mut explicit_kind = None;
    let mut alias = None;
    let mut quote = None;
    let mut start = 0;
    let mut entries = Vec::new();
    for (index, c) in raw.char_indices() {
        if let Some(delimiter) = quote {
            if c == delimiter {
                quote = None;
            }
        } else if matches!(c, '"' | '\'') {
            quote = Some(c);
        } else if c == ',' {
            entries.push(&raw[start..index]);
            start = index + 1;
        }
    }
    if quote.is_some() {
        return Err("Unterminated Mermaid participant configuration");
    }
    entries.push(&raw[start..]);
    for entry in entries {
        let (key, value) = entry
            .split_once(':')
            .ok_or("Invalid Mermaid participant configuration")?;
        match unquote(key)? {
            "type" if explicit_kind.is_none() && !actor => {
                explicit_kind = Some(match unquote(value)? {
                    "participant" => ParticipantKind::Default,
                    "actor" => ParticipantKind::Actor,
                    "boundary" => ParticipantKind::Boundary,
                    "control" => ParticipantKind::Control,
                    "entity" => ParticipantKind::Entity,
                    "database" => ParticipantKind::Database,
                    "collections" => ParticipantKind::Collections,
                    "queue" => ParticipantKind::Queue,
                    _ => return Err("Unknown Mermaid participant type"),
                });
            }
            "alias" if alias.is_none() => alias = Some(unquote(value)?),
            _ => return Err("Unsupported Mermaid participant field"),
        }
    }
    Ok((
        id,
        caption(alias.unwrap_or(id), MAX_NAME_CHARS)?,
        explicit_kind.unwrap_or(kind),
    ))
}

fn read_arrow(input: &str) -> Option<(&str, &str, Arrow, Option<bool>)> {
    use Head::{Block, Cross, HalfBottom, HalfTop, None as Plain, Open, StickBottom, StickTop};
    const OPS: &[(&str, bool, Head, Head)] = &[
        ("<<-->>", true, Block, Block),
        ("<<->>", false, Block, Block),
        ("-->>", true, Plain, Block),
        ("->>", false, Plain, Block),
        ("-->", true, Plain, Plain),
        ("->", false, Plain, Plain),
        ("--x", true, Plain, Cross),
        ("-x", false, Plain, Cross),
        ("--)", true, Plain, Open),
        ("-)", false, Plain, Open),
        (r"--|\", true, Plain, HalfTop),
        (r"-|\", false, Plain, HalfTop),
        ("--|/", true, Plain, HalfBottom),
        ("-|/", false, Plain, HalfBottom),
        ("/|--", true, HalfTop, Plain),
        ("/|-", false, HalfTop, Plain),
        (r"--\\", true, Plain, StickTop),
        (r"-\\", false, Plain, StickTop),
        ("--//", true, Plain, StickBottom),
        ("-//", false, Plain, StickBottom),
        ("//--", true, StickTop, Plain),
        ("//-", false, StickTop, Plain),
        (r"\\--", true, StickBottom, Plain),
        (r"\\-", false, StickBottom, Plain),
    ];
    input.char_indices().find_map(|(index, _)| {
        OPS.iter()
            .copied()
            .find(|(token, _, _, _)| input[index..].starts_with(token))
            .and_then(|(token, dashed, start, end)| {
                let sender = input[..index].trim_end();
                let left_pin = sender.ends_with("()");
                let sender = sender.strip_suffix("()").unwrap_or(sender).trim_end();
                let receiver = input[index + token.len()..].trim_start();
                let right_pin_first = receiver.starts_with("()");
                let receiver = receiver.strip_prefix("()").unwrap_or(receiver).trim_start();
                let (activation, receiver) = match receiver.as_bytes().first() {
                    Some(b'+') => (Some(true), receiver[1..].trim_start()),
                    Some(b'-') => (Some(false), receiver[1..].trim_start()),
                    _ => (None, receiver),
                };
                let right_pin_last = receiver.starts_with("()");
                let receiver = receiver.strip_prefix("()").unwrap_or(receiver).trim();
                if !identifier(sender) || !identifier(receiver) || right_pin_first && right_pin_last
                {
                    return None;
                }
                let arrow = Arrow {
                    dashed,
                    start,
                    end,
                    central: [left_pin, right_pin_first || right_pin_last],
                };
                Some((sender, receiver, arrow, activation))
            })
    })
}

fn box_appearance(input: &str) -> Result<(String, String)> {
    let (first, tail) = if input.starts_with("rgb(") || input.starts_with("rgba(") {
        let (first, tail) = input
            .split_once(')')
            .ok_or("Invalid Mermaid participant box color")?;
        (&input[..first.len() + 1], tail.trim_start())
    } else {
        word(input)
    };
    let (fill, label) = match super::super::styles::color(first) {
        Ok(fill) => (fill, tail),
        Err(error) if first.starts_with('#') || first.starts_with("rgb") => return Err(error),
        Err(_) => ("#f0f4fa".to_owned(), input),
    };
    let label = if label.is_empty() {
        String::new()
    } else {
        caption(unquote(label)?, MAX_TEXT_CHARS)?
    };
    Ok((fill, label))
}

impl Parser {
    fn participant(&mut self, id: &str) -> Result<usize> {
        if !identifier(id) {
            return Err("Invalid Mermaid sequence participant ID");
        }
        if let Some(index) = self.result.participants.iter().position(|p| p.id == id) {
            if self.result.destroyed.iter().any(|&(p, _)| p == index) {
                return Err("Mermaid sequence uses a destroyed participant");
            }
            return Ok(index);
        }
        if self.result.participants.len() == MAX_PARTICIPANTS {
            return Err("Too many Mermaid sequence participants");
        }
        let index = self.result.participants.len();
        self.result.participants.push(Participant {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: ParticipantKind::Default,
        });
        self.active.push(Vec::new());
        Ok(index)
    }

    fn declare(&mut self, input: &str, actor: bool, create: bool) -> Result<usize> {
        let (id, label, kind) = participant_spec(input, actor)?;
        let existed = self.result.participants.iter().any(|p| p.id == id);
        let index = self.participant(id)?;
        if !self.declared.insert(index) || (create || self.grouping.is_some()) && existed {
            return Err("Duplicate or incompatible Mermaid participant declaration");
        }
        self.result.participants[index].label = label;
        self.result.participants[index].kind = kind;
        Ok(index)
    }

    fn row(&mut self) -> usize {
        if self.result.events.is_empty() {
            self.result.events.push(Event::FragmentGap);
        }
        self.result.events.len() - 1
    }

    fn activate(&mut self, participant: usize, row: usize) -> Result<()> {
        let stack = &mut self.active[participant];
        if stack.len() == 12 {
            return Err("Mermaid activation nesting exceeds limit");
        }
        stack.push(row);
        Ok(())
    }

    fn deactivate(&mut self, participant: usize, row: usize) -> Result<()> {
        let stack = &mut self.active[participant];
        let first = stack
            .pop()
            .ok_or("Mermaid deactivation without an open activation")?;
        self.result.activations.push(Activation {
            participant,
            first,
            last: row,
            depth: stack.len(),
        });
        Ok(())
    }

    fn note(&mut self, input: &str) -> Result<()> {
        let (position, text) = input.split_once(':').ok_or("Missing Mermaid note label")?;
        let (kind, names) = word(position);
        let text = caption(text.trim(), MAX_TEXT_CHARS)?;
        let (anchors, side) = match kind.to_ascii_lowercase().as_str() {
            "over" => {
                let names: Vec<_> = names.split(',').map(str::trim).collect();
                if !(1..=2).contains(&names.len()) {
                    return Err("Mermaid note over requires one or two participants");
                }
                let anchors = names
                    .into_iter()
                    .map(|name| self.participant(name))
                    .collect::<Result<Vec<_>>>()?;
                (anchors, None)
            }
            "left" | "right" => {
                let (of, name) = word(names);
                if of != "of" {
                    return Err("Mermaid note left/right requires of");
                }
                let index = self.participant(name.trim())?;
                (
                    vec![index],
                    Some((index, kind.eq_ignore_ascii_case("right"))),
                )
            }
            _ => return Err("Unknown Mermaid sequence note position"),
        };
        self.result.events.push(Event::Note {
            anchors,
            side,
            text,
        });
        Ok(())
    }

    fn message(&mut self, input: &str) -> Result<()> {
        let (head, text) = input
            .split_once(':')
            .ok_or("Mermaid sequence message requires a colon")?;
        let (sender, receiver, arrow, activation) =
            read_arrow(head).ok_or("Unsupported Mermaid sequence message or operator")?;
        let text = caption(text.trim(), MAX_TEXT_CHARS)?;
        let from = self.participant(sender)?;
        let to = self.participant(receiver)?;
        let (start, step, index) = *self.current_numbering.get_or_insert((1.0, 1.0, 0));
        let number = self
            .numbering_enabled
            .then_some(start + index as f64 * step);
        if let Some(numbering) = &mut self.result.numbering {
            numbering.message_numbers.push(number);
        }
        self.message_count += 1;
        self.current_numbering = Some((start, step, index + 1));
        let row = self.result.events.len();
        let mut destroyed = None;
        let kind = match self.pending.take() {
            Some(Lifetime::Create(who)) if who == to && from != to => "create",
            Some(Lifetime::Destroy(who)) if who == from || who == to => {
                if activation == Some(true) && who == to {
                    return Err("Cannot activate a participant in its destruction message");
                }
                destroyed = Some(who);
                "destroy"
            }
            Some(_) => return Err("Mermaid lifetime directive must match its next message"),
            None => "message",
        };
        self.result.events.push(Event::Message {
            from,
            to,
            arrow,
            kind,
            text,
        });
        match activation {
            Some(true) => self.activate(to, row)?,
            Some(false) => self.deactivate(from, row)?,
            None => {}
        }
        if let Some(who) = destroyed {
            while !self.active[who].is_empty() {
                self.deactivate(who, row)?;
            }
            self.result.destroyed.push((who, row));
        }
        Ok(())
    }

    fn open_fragment(&mut self, kind: &'static str, args: &str) -> Result<()> {
        if self.open.len() >= 12 {
            return Err("Mermaid sequence fragment nesting exceeds limit");
        }
        let first = self.result.events.len();
        self.result.events.push(Event::FragmentGap);
        let (label, tint) = if kind == "rect" {
            (String::new(), Some(super::super::styles::color(args)?))
        } else {
            let label = if args.is_empty() {
                kind.to_owned()
            } else {
                format!("{kind} {}", caption(args, MAX_TEXT_CHARS)?)
            };
            (label, None)
        };
        self.open.push(Fragment {
            first,
            last: first,
            depth: self.open.len(),
            kind,
            label,
            comment: None,
            tint,
            dividers: Vec::new(),
        });
        Ok(())
    }

    fn divider(&mut self, word: &str, args: &str) -> Result<()> {
        let block = self
            .open
            .last_mut()
            .ok_or("Mermaid sequence branch outside a fragment")?;
        if !matches!(
            (word, block.kind),
            ("else", "alt") | ("and", "par") | ("option", "critical")
        ) {
            return Err("Mermaid sequence branch does not match its fragment");
        }
        let label = if args.is_empty() {
            word.to_owned()
        } else {
            format!("{word} {}", caption(args, MAX_TEXT_CHARS)?)
        };
        block.dividers.push((self.result.events.len(), label));
        self.result.events.push(Event::FragmentGap);
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        if let Some(group) = self.grouping.take() {
            let last = self
                .result
                .participants
                .len()
                .checked_sub(1)
                .filter(|last| *last >= group.first)
                .ok_or("Empty Mermaid participant box")?;
            self.result.boxes.push(ParticipantBox {
                first: group.first,
                last,
                fill: group.fill,
                label: group.label,
            });
        } else {
            let mut block = self.open.pop().ok_or("Unmatched Mermaid sequence end")?;
            block.last = self.result.events.len() - 1;
            self.result.fragments.push(block);
        }
        Ok(())
    }

    fn statement(&mut self, input: &str) -> Result<()> {
        let (command, args) = word(input);
        if self.pending.is_some() {
            return self.message(input);
        }
        if self.grouping.is_some() && !matches!(command, "participant" | "actor" | "end") {
            return Err("Mermaid participant box contains a non-participant statement");
        }
        match command {
            "participant" | "actor" => {
                self.declare(args, command == "actor", false)?;
            }
            "box" if self.open.is_empty() => {
                let (fill, label) = box_appearance(args)?;
                self.grouping = Some(OpenBox {
                    first: self.result.participants.len(),
                    fill,
                    label,
                });
            }
            "create" => {
                let (kind, input) = word(args);
                if !matches!(kind, "participant" | "actor") {
                    return Err("Mermaid create expects a participant or actor");
                }
                let who = self.declare(input, kind == "actor", true)?;
                self.pending = Some(Lifetime::Create(who));
            }
            "destroy" => {
                let who = self.participant(args)?;
                self.pending = Some(Lifetime::Destroy(who));
            }
            "activate" | "deactivate" => {
                let who = self.participant(args)?;
                let row = self.row();
                if command == "activate" {
                    self.activate(who, row)?;
                } else {
                    self.deactivate(who, row)?;
                }
            }
            "note" | "Note" => self.note(args)?,
            "loop" => self.open_fragment("loop", args)?,
            "alt" => self.open_fragment("alt", args)?,
            "opt" => self.open_fragment("opt", args)?,
            "par" => self.open_fragment("par", args)?,
            "critical" => self.open_fragment("critical", args)?,
            "break" => self.open_fragment("break", args)?,
            "rect" => self.open_fragment("rect", args)?,
            "else" | "and" | "option" => self.divider(command, args)?,
            "end" if args.is_empty() => self.close()?,
            "autonumber" => {
                if args == "off" {
                    self.numbering_enabled = false;
                    return Ok(());
                }
                let (start, step) = word(args);
                if !start.is_empty() {
                    let parse = |raw: &str| {
                        raw.parse::<f64>()
                            .ok()
                            .filter(|&n| n.is_finite() && n.abs() <= 1e6)
                    };
                    let start = parse(start).ok_or("Invalid Mermaid autonumber start")?;
                    let step = if step.is_empty() {
                        1.0
                    } else {
                        parse(step)
                            .filter(|&n| n > 0.0)
                            .ok_or("Invalid Mermaid autonumber increment")?
                    };
                    self.current_numbering = Some((start, step, 0));
                }
                self.numbering_enabled = true;
                if self.result.numbering.is_none() {
                    self.result.numbering = Some(Numbering {
                        message_numbers: (0..self.message_count).map(|_| None).collect(),
                    });
                }
            }
            "title" if self.result.title.is_empty() => {
                self.result.title = caption(args, MAX_TEXT_CHARS)?
            }
            _ => self.message(input)?,
        }
        Ok(())
    }
}

pub(super) fn parse(source: &str) -> Result<Notation> {
    let mut lines = source.lines();
    if lines.next().map(|line| line.trim().trim_end_matches(';')) != Some("sequenceDiagram") {
        return Err("Invalid Mermaid sequence diagram header");
    }
    let mut parser = Parser::default();
    let mut count = 0;
    while let Some(raw) = lines.next() {
        count += 1;
        if count > MAX_LINES {
            return Err("Too many Mermaid sequence statements");
        }
        let raw = raw.trim().trim_end_matches(';').trim_end();
        if raw.is_empty() || raw.starts_with("%%") {
            continue;
        }
        if let Some(label) = raw.strip_prefix("accTitle:") {
            if !parser.result.access_title.is_empty() {
                return Err("Duplicate Mermaid accessible title");
            }
            parser.result.access_title = caption(label.trim(), MAX_TEXT_CHARS)?;
        } else if let Some(description) = raw.strip_prefix("accDescr:") {
            if !parser.result.access_description.is_empty() {
                return Err("Duplicate Mermaid accessible description");
            }
            parser.result.access_description = caption(description.trim(), MAX_TEXT_CHARS)?;
        } else if raw == "accDescr {" && parser.result.access_description.is_empty() {
            let mut description = String::new();
            loop {
                let line = lines
                    .next()
                    .ok_or("Unclosed Mermaid accessibility description")?
                    .trim();
                count += 1;
                if count > MAX_LINES || description.len() > 1500 {
                    return Err("Mermaid accessibility description exceeds limit");
                }
                if line == "}" {
                    break;
                }
                description.push_str(line);
                description.push(' ');
            }
            parser.result.access_description = caption(description.trim(), 500)?;
        } else {
            parser.statement(raw)?;
        }
        if parser.result.events.len() > MAX_LINES {
            return Err("Mermaid sequence exceeds event limit");
        }
    }
    if parser.pending.is_some() || !parser.open.is_empty() || parser.grouping.is_some() {
        return Err("Unclosed Mermaid sequence statement or group");
    }
    if parser.result.participants.is_empty() {
        return Err("Empty Mermaid sequence diagram");
    }
    for participant in 0..parser.active.len() {
        let row = parser.result.events.len().saturating_sub(1);
        while !parser.active[participant].is_empty() {
            parser.deactivate(participant, row)?;
        }
    }
    parser
        .result
        .fragments
        .sort_by_key(|fragment| fragment.first);
    Ok(parser.result)
}

#[cfg(test)]
mod autonumber_tests {
    use super::parse;

    #[test]
    fn autonumber_directives_do_not_create_events_and_count_hidden_messages() {
        let parsed = parse("sequenceDiagram\nautonumber 2 0.5\nA->>B: one\nautonumber off\nB->>A: hidden\nautonumber\nA->>B: resumed").unwrap();
        assert_eq!(parsed.events.len(), 3);
        let numbering = parsed.numbering.unwrap();
        let numbers = &numbering.message_numbers;
        assert_eq!(numbers, &[Some(2.0), None, Some(3.0)]);
    }

    #[test]
    fn autonumber_explicit_start_without_step_resets_increment() {
        let parsed = parse(
            "sequenceDiagram\nautonumber 5 2\nA->>B: one\nautonumber 0\nB->>A: zero\nA->>B: next",
        )
        .unwrap();
        assert_eq!(
            parsed.numbering.unwrap().message_numbers,
            &[Some(5.0), Some(0.0), Some(1.0)]
        );
    }

    #[test]
    fn autonumber_inside_a_fragment_counts_messages_only() {
        let parsed = parse(concat!(
            "sequenceDiagram\nA->>B: before enablement\nloop retry\nautonumber\n",
            "activate B\nA->>B: attempt\nNote over A,B: context\n",
            "deactivate B\nB->>A: reply\nend",
        ))
        .unwrap();
        assert_eq!(
            parsed.numbering.unwrap().message_numbers,
            &[None, Some(2.0), Some(3.0)]
        );
    }

    #[test]
    fn autonumber_rejects_malformed_directives() {
        for directive in ["off extra", "1 0", "1 2 3", "nan", "inf"] {
            let source = format!("sequenceDiagram\nautonumber {directive}\nA->>B: message");
            assert!(parse(&source).is_err(), "accepted {directive:?}");
        }
    }
}
