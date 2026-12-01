//! Operations on time ranges: sorted lists of disjoint `[start, end)`
//! intervals in microseconds (HTML `TimeRanges`, normalized).

/// The intersection of two normalized range lists.
pub fn intersect(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while let (Some(&(a0, a1)), Some(&(b0, b1))) = (a.get(i), b.get(j)) {
        let start = a0.max(b0);
        let end = a1.min(b1);
        if start < end {
            out.push((start, end));
        }
        if a1 < b1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// The union of two normalized range lists (touching ranges join).
pub fn union_ranges(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut all: Vec<(i64, i64)> = a.iter().chain(b).copied().collect();
    all.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::with_capacity(all.len());
    for (start, end) in all {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Merges sorted intervals into ranges: an interval joins the range before
/// it when it starts at most `gap` after that range's end.
pub(crate) fn sweep(intervals: &mut [(i64, i64)], gap: i64) -> Vec<(i64, i64)> {
    intervals.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for &(start, end) in intervals.iter() {
        if end < start {
            continue;
        }
        match out.last_mut() {
            Some(last) if start <= last.1.saturating_add(gap) => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersections_and_unions() {
        let a = [(0, 10), (20, 30)];
        let b = [(5, 25), (28, 40)];
        assert_eq!(intersect(&a, &b), vec![(5, 10), (20, 25), (28, 30)]);
        assert_eq!(intersect(&a, &[]), vec![]);
        assert_eq!(union_ranges(&a, &b), vec![(0, 40)]);
        assert_eq!(union_ranges(&[(0, 1)], &[(1, 2)]), vec![(0, 2)]);
    }

    #[test]
    fn a_sweep_merges_gaps_up_to_the_threshold() {
        let mut v = vec![(80, 120), (0, 40), (40, 80), (160, 200)];
        assert_eq!(sweep(&mut v, 40), vec![(0, 200)]);
        let mut v = vec![(0, 40), (81, 120)];
        assert_eq!(sweep(&mut v, 40), vec![(0, 40), (81, 120)]);
    }
}
