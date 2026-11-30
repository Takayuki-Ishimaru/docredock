//! Bounded deterministic search for diagram connection assignments.

use std::cmp::Ordering;
use std::mem::size_of;
use std::slice;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Candidate {
    pub score: f64,
    /// -1 means no relation, -2 means already reserved.
    pub relation: i32,
    pub signature_start: i32,
    pub signature_len: i32,
}

struct State {
    score: f64,
    selections: Vec<i32>,
    relations: Vec<i32>,
    signature: Vec<u16>,
}

#[derive(Clone, Copy)]
struct Child {
    parent: usize,
    candidate: usize,
    score: f64,
}

/// Writes the best and second assignments as flat candidate indices. Returns
/// the number of ranked assignments (0–2), or -1 on invalid input or capacity
/// failure. Unused selection slots are untouched. Scores are best and margin.
///
/// # Safety
/// The three input pointers must address readable arrays of the corresponding
/// lengths. Each may be null when its length is zero. The selection pointer
/// must address `2 * row_count` writable integers, and the score pointer two
/// writable doubles. The writable regions must not overlap each other or any
/// input.
#[no_mangle]
pub unsafe extern "C" fn dr_solve_diagram(
    rows: *const i32,
    row_count: i32,
    candidates: *const Candidate,
    candidate_count: i32,
    signatures: *const u16,
    signature_len: i32,
    beam_width: i32,
    selections: *mut i32,
    scores: *mut f64,
) -> i32 {
    let (Ok(row_count), Ok(candidate_count), Ok(signature_len)) = (
        usize::try_from(row_count),
        usize::try_from(candidate_count),
        usize::try_from(signature_len),
    ) else {
        return -1;
    };
    let Some(selection_len) = row_count.checked_mul(2) else {
        return -1;
    };
    if !valid_region(selections, selection_len) || !valid_region(scores, 2) {
        return -1;
    }
    let (Some(rows), Some(candidates), Some(signatures)) = (unsafe {
        (
            read_region(rows, row_count),
            read_region(candidates, candidate_count),
            read_region(signatures, signature_len),
        )
    }) else {
        return -1;
    };
    let total = rows.iter().try_fold(0usize, |total, &row| {
        total.checked_add(usize::try_from(row).ok()?)
    });
    if total != Some(candidates.len())
        || candidates
            .iter()
            .any(|c| c.relation < -2 || signature_of(c, signatures).is_none())
    {
        return -1;
    }
    let Ok(ranked) = search(rows, candidates, signatures, beam_width.max(0) as usize) else {
        return -1;
    };
    let best_score = ranked.first().map_or(0.0, |state| state.score);
    let margin = ranked
        .get(1)
        .map_or(best_score, |second| best_score - second.score);
    unsafe {
        scores.write(best_score);
        scores.add(1).write(margin);
        for (rank, state) in ranked.iter().take(2).enumerate() {
            for (row, &candidate) in state.selections.iter().enumerate() {
                selections.add(rank * row_count + row).write(candidate);
            }
        }
    }
    ranked.len().min(2) as i32
}

fn valid_region<T>(ptr: *const T, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    !ptr.is_null()
        && ptr.is_aligned()
        && len.checked_mul(size_of::<T>()).is_some_and(|bytes| {
            bytes <= isize::MAX as usize && (ptr as usize).checked_add(bytes).is_some()
        })
}

unsafe fn read_region<'a, T>(ptr: *const T, len: usize) -> Option<&'a [T]> {
    if len == 0 {
        return Some(&[]);
    }
    if !valid_region(ptr, len) {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(ptr, len) })
}

fn signature_of<'a>(candidate: &Candidate, signatures: &'a [u16]) -> Option<&'a [u16]> {
    let start = usize::try_from(candidate.signature_start).ok()?;
    let count = usize::try_from(candidate.signature_len).ok()?;
    signatures.get(start..start.checked_add(count)?)
}

fn compare_score(left: f64, right: f64) -> Ordering {
    match left.partial_cmp(&right) {
        Some(order) => order,
        None => right.is_nan().cmp(&left.is_nan()),
    }
}

fn signature_units<'a>(parent: &'a [u16], candidate: &'a [u16]) -> impl Iterator<Item = u16> + 'a {
    parent
        .iter()
        .copied()
        .chain((!parent.is_empty()).then_some(b'|' as u16))
        .chain(candidate.iter().copied())
}

fn search(
    rows: &[i32],
    candidates: &[Candidate],
    signatures: &[u16],
    beam_width: usize,
) -> Result<Vec<State>, ()> {
    let mut states = Vec::new();
    states.try_reserve_exact(1).map_err(|_| ())?;
    states.push(State {
        score: 0.0,
        selections: Vec::new(),
        relations: Vec::new(),
        signature: Vec::new(),
    });
    let mut start = 0;
    for &length in rows {
        let end = start + length as usize;
        if beam_width == 0 || end == start || states.is_empty() {
            return Ok(Vec::new());
        }
        let mut children = Vec::new();
        for (parent, state) in states.iter().enumerate() {
            for (offset, candidate) in candidates[start..end].iter().enumerate() {
                if candidate.relation == -2
                    || (candidate.relation >= 0 && state.relations.contains(&candidate.relation))
                {
                    continue;
                }
                children.try_reserve(1).map_err(|_| ())?;
                children.push(Child {
                    parent,
                    candidate: start + offset,
                    score: state.score + candidate.score,
                });
            }
        }
        let compare = |left: &Child, right: &Child| {
            compare_score(right.score, left.score)
                .then_with(|| {
                    let signature = |child: &Child| {
                        signature_units(
                            &states[child.parent].signature,
                            signature_of(&candidates[child.candidate], signatures)
                                .expect("validated candidate signature"),
                        )
                    };
                    signature(left).cmp(signature(right))
                })
                // Stable .NET sorting keeps the original generation order when
                // both the score and the complete ordinal string tie.
                .then_with(|| (left.parent, left.candidate).cmp(&(right.parent, right.candidate)))
        };
        if children.len() > beam_width {
            children.select_nth_unstable_by(beam_width, compare);
            children.truncate(beam_width);
        }
        children.sort_unstable_by(compare);
        let mut next = Vec::new();
        next.try_reserve_exact(children.len()).map_err(|_| ())?;
        for child in children {
            let parent = &states[child.parent];
            let candidate = &candidates[child.candidate];
            let candidate_signature = signature_of(candidate, signatures).ok_or(())?;
            let mut signature = Vec::new();
            let extra = candidate_signature.len() + usize::from(!parent.signature.is_empty());
            let capacity = parent.signature.len().checked_add(extra).ok_or(())?;
            signature.try_reserve_exact(capacity).map_err(|_| ())?;
            signature.extend(signature_units(&parent.signature, candidate_signature));
            next.push(State {
                score: child.score,
                selections: append(&parent.selections, Some(child.candidate as i32))?,
                relations: append(
                    &parent.relations,
                    (candidate.relation >= 0).then_some(candidate.relation),
                )?,
                signature,
            });
        }
        states = next;
        start = end;
    }
    Ok(states)
}

fn append(values: &[i32], extra: Option<i32>) -> Result<Vec<i32>, ()> {
    let mut output = Vec::new();
    let capacity = values
        .len()
        .checked_add(usize::from(extra.is_some()))
        .ok_or(())?;
    output.try_reserve_exact(capacity).map_err(|_| ())?;
    output.extend_from_slice(values);
    output.extend(extra);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn wire(items: &[(f64, i32, &str)]) -> (Vec<Candidate>, Vec<u16>) {
        let mut signatures = Vec::new();
        let candidates = items
            .iter()
            .map(|&(score, relation, value)| {
                let signature_start = signatures.len() as i32;
                signatures.extend(value.encode_utf16());
                Candidate {
                    score,
                    relation,
                    signature_start,
                    signature_len: signatures.len() as i32 - signature_start,
                }
            })
            .collect();
        (candidates, signatures)
    }

    fn run(
        rows: &[i32],
        candidates: &[Candidate],
        signatures: &[u16],
        width: i32,
    ) -> (i32, Vec<i32>, [f64; 2]) {
        let mut selections = vec![-99; rows.len() * 2];
        let mut scores = [99.0; 2];
        let rank = unsafe {
            dr_solve_diagram(
                rows.as_ptr(),
                rows.len() as i32,
                candidates.as_ptr(),
                candidates.len() as i32,
                signatures.as_ptr(),
                signatures.len() as i32,
                width,
                selections.as_mut_ptr(),
                scores.as_mut_ptr(),
            )
        };
        (rank, selections, scores)
    }

    #[test]
    fn duplicate_relation_and_reserved_candidate() {
        let (c, s) = wire(&[
            (20.0, -2, "A"),
            (5.0, 4, "B"),
            (3.0, -1, "C"),
            (9.0, 4, "A"),
            (2.0, -1, "B"),
        ]);
        assert_eq!(run(&[3, 2], &c, &s, 8), (2, vec![2, 3, 1, 4], [12.0, 5.0]));
        assert_eq!(
            run(&[3, 2], &c, &s, 1),
            (1, vec![1, 4, -99, -99], [7.0, 7.0])
        );
    }

    #[test]
    fn compares_complete_signatures_and_preserves_exact_ties() {
        let (c, s) = wire(&[
            (0.0, -1, "A"),
            (0.0, -1, "A0"),
            (0.0, -1, "A0"),
            (0.0, -1, "x"),
        ]);
        assert_eq!(run(&[3, 1], &c, &s, 3), (2, vec![1, 3, 2, 3], [0.0, 0.0]));
        let (c, s) = wire(&[(0.0, -1, "\u{e000}"), (0.0, -1, "\u{10000}")]);
        assert_eq!(run(&[2], &c, &s, 2), (2, vec![1, 0], [0.0, 0.0]));
    }

    #[test]
    fn dotnet_order_for_nan_infinities_and_signed_zero() {
        assert_eq!(compare_score(f64::NAN, -f64::INFINITY), Ordering::Less);
        assert_eq!(compare_score(-f64::INFINITY, f64::NAN), Ordering::Greater);
        assert_eq!(compare_score(-f64::NAN, f64::NAN), Ordering::Equal);
        assert_eq!(compare_score(-0.0, 0.0), Ordering::Equal);
        let (c, s) = wire(&[(f64::NAN, -1, "a"), (-0.0, -1, "b"), (0.0, -1, "b")]);
        assert_eq!(run(&[3], &c, &s, 2), (2, vec![1, 2], [0.0, 0.0]));
        let (c, s) = wire(&[(f64::NAN, -1, "z"), (-f64::NAN, -1, "a")]);
        let (rank, picks, scores) = run(&[2], &c, &s, 2);
        assert_eq!((rank, picks), (2, vec![1, 0]));
        assert!(scores.iter().all(|score| score.is_nan()));
    }

    #[test]
    fn empty_rows_nonpositive_width_and_invalid_buffers() {
        assert_eq!(run(&[], &[], &[], -1), (1, vec![], [0.0, 0.0]));
        assert_eq!(run(&[0], &[], &[], 7), (0, vec![-99; 2], [0.0, 0.0]));
        let (mut c, s) = wire(&[(5.0, -1, "one")]);
        assert_eq!(run(&[1], &c, &s, 0), (0, vec![-99; 2], [0.0, 0.0]));
        assert_eq!(run(&[1], &c, &s, -7), (0, vec![-99; 2], [0.0, 0.0]));
        assert_eq!(run(&[2], &c, &s, 1).0, -1);
        assert_eq!(run(&[-1], &c, &s, 1).0, -1);
        c[0].signature_start = -1;
        assert_eq!(run(&[1], &c, &s, 1).0, -1);
        let status = unsafe {
            dr_solve_diagram(
                ptr::null(),
                1,
                ptr::null(),
                0,
                ptr::null(),
                0,
                1,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(status, -1);
    }

    #[test]
    fn matches_stable_reference_on_varied_beams() {
        let mut seed = 2718u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..100 {
            let rows = [
                1 + (next() % 4) as i32,
                1 + (next() % 4) as i32,
                1 + (next() % 4) as i32,
            ];
            let labels = ["a", "a0", "z", "", "a|z", "\u{e000}", "\u{10000}"];
            let items: Vec<_> = (0..rows.iter().sum())
                .map(|_| {
                    (
                        f64::from((next() % 7) as i32 - 3),
                        (next() % 8) as i32 - 2,
                        labels[(next() as usize) % labels.len()],
                    )
                })
                .collect();
            let width = (next() % 9) as i32;
            let (c, s) = wire(&items);
            let (rank, picks, scores) = run(&rows, &c, &s, width);
            let mut expected = vec![(0.0, Vec::<i32>::new(), Vec::<u16>::new())];
            let mut start = 0;
            for length in rows {
                let end = start + length as usize;
                let mut ranked = Vec::new();
                for (score, chosen, key) in expected {
                    for index in start..end {
                        let (increment, relation, label) = items[index];
                        if relation == -2
                            || (relation >= 0
                                && chosen.iter().any(|&i| items[i as usize].1 == relation))
                        {
                            continue;
                        }
                        let mut new_chosen = chosen.clone();
                        new_chosen.push(index as i32);
                        let mut new_key = key.clone();
                        if !new_key.is_empty() {
                            new_key.push(u16::from(b'|'));
                        }
                        new_key.extend(label.encode_utf16());
                        ranked.push((score + increment, new_chosen, new_key));
                    }
                }
                ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then_with(|| a.2.cmp(&b.2)));
                ranked.truncate(width as usize);
                expected = ranked;
                start = end;
            }
            assert_eq!(rank as usize, expected.len().min(2));
            let best = expected.first().map_or(0.0, |row| row.0);
            assert_eq!(
                scores,
                [best, best - expected.get(1).map_or(0.0, |row| row.0)]
            );
            for (i, (_, indices, _)) in expected.iter().take(2).enumerate() {
                assert_eq!(&picks[i * rows.len()..(i + 1) * rows.len()], indices);
            }
        }
    }
}
