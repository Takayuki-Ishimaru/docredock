use super::{Model, NodeDef, Shape};

/// Replace collapsed subtrees with their outermost group's node before ranking.
pub(super) fn collapse(model: &mut Model) -> Result<(), &'static str> {
    if !model.lanes.iter().any(|lane| lane.collapsed == Some(true)) {
        return Ok(());
    }
    let mut ancestor = vec![None; model.lanes.len()];
    let mut group_remap = vec![None; model.lanes.len()];
    let mut next_group = 0;
    for (index, lane) in model.lanes.iter().enumerate() {
        ancestor[index] = lane
            .parent
            .and_then(|parent| ancestor[parent])
            .or_else(|| (lane.collapsed == Some(true)).then_some(index));
        if ancestor[index].is_none() {
            group_remap[index] = Some(next_group);
            next_group += 1;
        }
    }

    let mut nodes = Vec::new();
    let mut representatives = vec![None; model.lanes.len()];
    for (index, lane) in model.lanes.iter().enumerate() {
        if ancestor[index] == Some(index) {
            let id = lane
                .id
                .as_ref()
                .ok_or("Collapsed Mermaid group needs an ID")?;
            representatives[index] = Some(nodes.len());
            nodes.push(NodeDef {
                id: id.clone(),
                label: lane.title.clone(),
                shape: Shape::Box,
                group: lane.parent.and_then(|parent| group_remap[parent]),
                group_port: false,
                explicit: true,
                stereotype: None,
                business: false,
                order: lane.order,
                placement: lane.placement,
            });
        }
    }
    let mut target = Vec::with_capacity(model.nodes.len());
    for mut node in std::mem::take(&mut model.nodes) {
        let location = model.groups.get(&node.id).copied().or(node.group);
        let collapsed = location.and_then(|group| ancestor[group]);
        let index = if let Some(group) = collapsed {
            representatives[group].ok_or("Missing collapsed Mermaid group")?
        } else {
            node.group = node.group.and_then(|group| group_remap[group]);
            let index = nodes.len();
            nodes.push(node);
            index
        };
        target.push((index, collapsed));
    }
    model.edges.retain_mut(|edge| {
        let (from, collapsed_from) = target[edge.from];
        let (to, collapsed_to) = target[edge.to];
        edge.from = from;
        edge.to = to;
        collapsed_from.is_none() || collapsed_from != collapsed_to
    });
    model.lanes = std::mem::take(&mut model.lanes)
        .into_iter()
        .zip(group_remap.iter())
        .filter_map(|(mut lane, index)| {
            index.map(|_| {
                lane.parent = lane.parent.and_then(|parent| group_remap[parent]);
                lane.members.clear();
                lane
            })
        })
        .collect();
    for (index, node) in nodes.iter().enumerate() {
        if let Some(group) = node.group {
            model.lanes[group].members.push(index);
        }
    }
    model.nodes = nodes;
    model.ids = model
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id.clone(), i))
        .collect();
    model.groups.retain(|_, index| {
        if let Some(new_index) = group_remap[*index] {
            *index = new_index;
            true
        } else {
            false
        }
    });
    Ok(())
}
