//! Class breaks for numeric attributes, including repeated values and empty subsets.
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub(crate) enum Method {
    EqualInterval,
    Quantile,
    Jenks,
}
pub(crate) struct Distribution {
    pub(crate) classes: Vec<(f64, usize)>,
    pub(crate) minimum: Option<f64>,
    pub(crate) maximum: Option<f64>,
    pub(crate) mean: Option<f64>,
    median: Option<f64>,
    std_dev: Option<f64>,
    pub(crate) sum: f64,
    pub(crate) count: usize,
}
impl Distribution {
    pub(crate) fn from_values(mut values: Vec<f64>, k: usize, method: Method) -> Self {
        assert!((1..=9).contains(&k));
        values.sort_unstable_by(f64::total_cmp);
        let count = values.len();
        let sum = values.iter().fold(0., |sum, v| sum + v);
        let mean = if count == 0 {
            None
        } else {
            Some(sum / count as f64)
        };
        let median = (count > 0).then(|| (values[(count - 1) / 2] + values[count / 2]) / 2.);
        let std_dev = mean
            .map(|m| (values.iter().map(|v| (v - m).powi(2)).sum::<f64>() / count as f64).sqrt());
        let mut dist = Self {
            classes: vec![],
            minimum: values.first().copied(),
            maximum: values.last().copied(),
            mean,
            median,
            std_dev,
            sum,
            count,
        };
        let (Some(min), Some(max)) = (dist.minimum, dist.maximum) else {
            return dist;
        };
        let bounds: Vec<_> = match method {
            Method::Jenks => crate::jenks::breaks(&values, k),
            Method::EqualInterval => (1..=k)
                .map(|i| {
                    if i == k {
                        max
                    } else {
                        min + (max - min) * (i as f64 / k as f64)
                    }
                })
                .collect(),
            Method::Quantile => (1..=k)
                .map(|i| values[(count * i).div_ceil(k) - 1])
                .collect(),
        };
        for upper in bounds {
            if dist.classes.last().is_none_or(|&(prev, _)| prev != upper) {
                dist.classes.push((upper, 0))
            }
        }
        for value in values {
            let idx = dist.classes.partition_point(|&(upper, _)| upper < value);
            dist.classes[idx].1 += 1;
        }
        dist
    }
    pub(crate) fn json(&self, missing: usize) -> Value {
        let classes: Vec<_> = self
            .classes
            .iter()
            .map(|&(upper, count)| json!({"upperInclusive":upper,"count":count}))
            .collect();
        json!({"count":self.count,"missing":missing,"min":self.minimum,"max":self.maximum,"sum":self.sum,"mean":self.mean,"median":self.median,"stdDev":self.std_dev,"classes":classes})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_values_are_never_split_between_quantiles() {
        let dist = Distribution::from_values(vec![2., 2., 2., 2., 7.], 5, Method::Quantile);
        assert_eq!(dist.classes, vec![(2., 4), (7., 1)]);
    }
    #[test]
    fn constant_and_empty_samples_have_no_spurious_breaks() {
        assert_eq!(
            Distribution::from_values(vec![0.; 4], 5, Method::EqualInterval).classes,
            vec![(0., 4)]
        );
        let d = Distribution::from_values(vec![], 5, Method::Quantile);
        assert!(d.classes.is_empty() && d.mean.is_none());
    }
}
