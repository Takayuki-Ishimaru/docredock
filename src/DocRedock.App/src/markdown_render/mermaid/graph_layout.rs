use std::collections::VecDeque;

/// Group nodes by longest-path rank, temporarily reversing DFS back edges.
/// The caller keeps the original edges for drawing arrow directions.
pub(super) fn ranks(
    count: usize,
    edges: impl IntoIterator<Item = (usize, usize)>,
) -> Vec<Vec<usize>> {
    ranks_with_lengths(count, edges.into_iter().map(|(from, to)| (from, to, 1)))
}

pub(super) fn ranks_with_lengths(
    count: usize,
    edges: impl IntoIterator<Item = (usize, usize, usize)>,
) -> Vec<Vec<usize>> {
    fn visit(node: usize, edges: &[Vec<(usize, usize)>], color: &mut [u8], back: &mut [bool]) {
        color[node] = 1;
        for &(next, index) in &edges[node] {
            match color[next] {
                0 => visit(next, edges, color, back),
                1 => back[index] = true,
                _ => {}
            }
        }
        color[node] = 2;
    }
    let edges: Vec<_> = edges.into_iter().collect();
    let mut outgoing = vec![Vec::new(); count];
    for (index, &(from, to, _)) in edges.iter().enumerate() {
        outgoing[from].push((to, index));
    }
    let mut color = vec![0; count];
    let mut back = vec![false; edges.len()];
    for node in 0..count {
        if color[node] == 0 {
            visit(node, &outgoing, &mut color, &mut back);
        }
    }
    let mut incoming = vec![0; count];
    let mut ordered = vec![Vec::new(); count];
    for ((from, to, length), back) in edges.into_iter().zip(back) {
        if from != to {
            let (from, to) = if back { (to, from) } else { (from, to) };
            ordered[from].push((to, length));
            incoming[to] += 1;
        }
    }
    let mut ready: VecDeque<_> = (0..count).filter(|&index| incoming[index] == 0).collect();
    let mut rank = vec![0; count];
    while let Some(node) = ready.pop_front() {
        for &(next, length) in &ordered[node] {
            rank[next] = rank[next].max(rank[node] + length);
            incoming[next] -= 1;
            if incoming[next] == 0 {
                ready.push_back(next);
            }
        }
    }
    let mut ranks = vec![Vec::new(); rank.iter().copied().max().map_or(0, |rank| rank + 1)];
    for (node, rank) in rank.into_iter().enumerate() {
        ranks[rank].push(node);
    }
    ranks
}
