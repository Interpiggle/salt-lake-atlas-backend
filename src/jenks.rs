//! Fisher–Jenks natural breaks using exact weighted 1D clustering of distinct values.
//! Prefix moments give constant-time interval costs. The optimal final split is
//! monotone in the right endpoint, so each DP row takes O(n log n), not O(n²).

use std::ops::RangeInclusive;

#[derive(Clone, Copy, Default)]
struct Moments {
    count: usize,
    sum: f64,
    squares: f64,
}

impl Moments {
    fn error_since(self, previous: Self) -> f64 {
        let sum = self.sum - previous.sum;
        let n = (self.count - previous.count) as f64;
        (self.squares - previous.squares - sum * sum / n).max(0.)
    }
}

fn fill(
    moments: &[Moments],
    previous: &[f64],
    costs: &mut [f64],
    splits: &mut [usize],
    ends: RangeInclusive<usize>,
    candidates: RangeInclusive<usize>,
) {
    let (&first, &last) = (ends.start(), ends.end());
    if first > last {
        return;
    }
    let mid = first + (last - first) / 2;
    let (&lower, &upper) = (candidates.start(), candidates.end());
    let mut best = lower;
    for start in lower..=upper.min(mid - 1) {
        let cost = previous[start] + moments[mid].error_since(moments[start]);
        if cost < costs[mid] {
            costs[mid] = cost;
            best = start;
        }
    }
    splits[mid] = best;
    fill(
        moments,
        previous,
        costs,
        splits,
        first..=mid - 1,
        lower..=best,
    );
    fill(
        moments,
        previous,
        costs,
        splits,
        mid + 1..=last,
        best..=upper,
    );
}

pub(crate) fn breaks(sorted: &[f64], requested: usize) -> Vec<f64> {
    if sorted.is_empty() {
        return vec![];
    }
    let center = sorted[sorted.len() / 2];
    let mut values = Vec::new();
    let mut moments = vec![Moments::default()];
    for &value in sorted {
        if values.last() != Some(&value) {
            values.push(value);
            moments.push(*moments.last().unwrap());
        }
        let current = moments.last_mut().unwrap();
        let x = value - center;
        current.count += 1;
        current.sum += x;
        current.squares += x * x;
    }
    let n = values.len();
    if requested >= n {
        return values;
    }
    let mut previous = vec![0.];
    previous.extend(
        moments
            .iter()
            .skip(1)
            .map(|&m| m.error_since(Moments::default())),
    );
    let mut history = Vec::new();
    for groups in 2..=requested {
        let mut costs = vec![f64::INFINITY; n + 1];
        let mut splits = vec![0; n + 1];
        fill(
            &moments,
            &previous,
            &mut costs,
            &mut splits,
            groups..=n,
            groups - 1..=n - 1,
        );
        history.push(splits);
        previous = costs;
    }
    let mut ends = vec![values[n - 1]];
    let mut end = n;
    for splits in history.iter().rev() {
        end = splits[end];
        ends.push(values[end - 1]);
    }
    ends.reverse();
    ends
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separates_clusters_and_keeps_repeated_values_together() {
        let x = [1., 2., 2., 3., 10., 10., 11., 12., 80., 81.];
        assert_eq!(breaks(&x, 3), vec![3., 12., 81.]);
        assert_eq!(breaks(&x, 1), vec![81.]);
        assert_eq!(breaks(&[4., 4., 7.], 4), vec![4., 7.]);
    }

    #[test]
    fn matches_exhaustive_split_costs() {
        fn error(values: &[f64]) -> f64 {
            let mean = values.iter().sum::<f64>() / values.len() as f64;
            values.iter().map(|v| (v - mean).powi(2)).sum()
        }
        for seed in 1..=40 {
            let mut sample: Vec<_> = (0..18)
                .map(|i| ((seed * i * i + i * 19) % 73) as f64)
                .collect();
            sample.sort_by(f64::total_cmp);
            let mut optimum = f64::INFINITY;
            for i in 1..sample.len() - 1 {
                for j in i + 1..sample.len() {
                    optimum = optimum
                        .min(error(&sample[..i]) + error(&sample[i..j]) + error(&sample[j..]));
                }
            }
            let boundaries = breaks(&sample, 3);
            let mut start = 0;
            let mut actual = 0.;
            for upper in boundaries {
                let end = sample.partition_point(|&v| v <= upper);
                actual += error(&sample[start..end]);
                start = end;
            }
            assert!((actual - optimum).abs() < 1e-7);
        }
    }
}
