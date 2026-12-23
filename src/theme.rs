//! Resolve a single layer's thematic mapping once, on the complete source layer.
use crate::{
    catalog::Item,
    statistics::{Distribution, Method},
    Database, Result,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    Unique,
    DotDensity,
    Graduated,
    EqualInterval,
    Quantile,
    Jenks,
    Fixed,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ThemeSpec {
    pub layer: String,
    field: String,
    title: Option<String>,
    method: Classification,
    classes: Option<usize>,
    breaks: Option<Vec<f64>>,
    palette: Option<Palette>,
    #[serde(default)]
    reverse: bool,
    #[serde(rename = "dotValue")]
    dot_value: Option<f64>,
}

#[derive(Serialize)]
pub struct Legend {
    pub method: Classification,
    pub layer: String,
    pub field: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub classes: Vec<LegendClass>,
    #[serde(rename = "dotValue", skip_serializing_if = "Option::is_none")]
    pub dot_value: Option<f64>,
    #[serde(rename = "dotCount", skip_serializing_if = "Option::is_none")]
    pub dot_count: Option<usize>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegendClass {
    pub label: String,
    pub color: [u8; 3],
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_inclusive: Option<f64>,
}

const QUALITATIVE: [[u8; 3]; 9] = [
    [45, 126, 143],
    [218, 139, 51],
    [114, 149, 62],
    [169, 96, 147],
    [97, 128, 179],
    [185, 98, 66],
    [113, 95, 68],
    [141, 150, 179],
    [94, 161, 134],
];
const SEQUENTIAL: [[u8; 3]; 9] = [
    [240, 249, 232],
    [216, 240, 211],
    [186, 228, 188],
    [151, 211, 170],
    [116, 196, 154],
    [78, 179, 149],
    [49, 158, 143],
    [31, 128, 126],
    [18, 96, 108],
];
const OTHER: [u8; 3] = [126, 136, 121];
#[derive(Clone, Copy, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Palette {
    #[default]
    Teal,
    Blue,
    Amber,
}
impl Palette {
    fn color(self, i: usize, n: usize, reverse: bool) -> [u8; 3] {
        let index = if n == 1 {
            4
        } else {
            (8 * i + n / 2 - 1) / (n - 1)
        };
        let index = if reverse { 8 - index } else { index };
        match self {
            Self::Teal => SEQUENTIAL[index],
            Self::Blue => [
                [232, 243, 249],
                [211, 231, 244],
                [180, 213, 234],
                [145, 193, 222],
                [103, 169, 207],
                [67, 144, 192],
                [39, 119, 174],
                [22, 90, 147],
                [16, 58, 109],
            ][index],
            Self::Amber => [
                [255, 244, 214],
                [254, 230, 183],
                [253, 212, 146],
                [251, 192, 107],
                [245, 164, 76],
                [229, 134, 48],
                [206, 101, 29],
                [163, 72, 28],
                [119, 47, 23],
            ][index],
        }
    }
}

const MISSING: [u8; 3] = [177, 181, 191];

/// Increase precision until distinct upper endpoints have distinct labels.
/// Numeric matching always uses the unrounded numbers.
fn endpoints(rows: &[(f64, usize)]) -> Vec<String> {
    let precision = if rows.iter().all(|(x, _)| x.fract() == 0.) {
        0
    } else {
        2
    };
    for digits in precision..=6 {
        let labels: Vec<_> = rows.iter().map(|(x, _)| format!("{x:.digits$}")).collect();
        if labels.windows(2).all(|w| w[0] != w[1]) {
            return labels;
        }
    }
    rows.iter().map(|(x, _)| x.to_string()).collect()
}

enum Matcher {
    Category(BTreeMap<String, [u8; 3]>),
    UpperBounds(Vec<(f64, [u8; 3])>),
}
pub(crate) struct Theme {
    pub legend: Legend,
    matcher: Matcher,
    graduated: bool,
}
impl Theme {
    pub(crate) fn symbols(&self, item: &Item) -> Option<(geo::Geometry, f32)> {
        let value = item
            .feature
            .property(&self.legend.field)
            .and_then(|v| v.as_f64());
        if let Some(unit) = self.legend.dot_value {
            let id = item.feature.property("id")?.as_u64()?;
            let pts = crate::density::points(&item.geometry, (value? / unit).round() as usize, id);
            return Some((pts.into(), 1.8));
        }
        if self.graduated {
            use geo::InteriorPoint;
            let class = self
                .legend
                .classes
                .iter()
                .find(|c| match (value, c.upper_inclusive) {
                    (Some(value), Some(upper)) => value <= upper,
                    (None, None) => true,
                    _ => false,
                })?;
            return Some((item.geometry.interior_point()?.into(), class.radius? as f32));
        }
        None
    }
    pub(crate) fn uses_symbols(&self) -> bool {
        self.graduated || self.legend.dot_value.is_some()
    }
    pub fn color(&self, item: &Item) -> [u8; 3] {
        let Some(v) = item
            .feature
            .property(&self.legend.field)
            .filter(|v| !v.is_null())
        else {
            return MISSING;
        };
        match &self.matcher {
            Matcher::Category(colors) => v
                .as_str()
                .map(|s| colors.get(s).copied().unwrap_or(OTHER))
                .unwrap_or(MISSING),
            Matcher::UpperBounds(bounds) => v
                .as_f64()
                .and_then(|n| bounds.iter().find(|(upper, _)| n <= *upper))
                .map(|(_, c)| *c)
                .unwrap_or(MISSING),
        }
    }
}
impl ThemeSpec {
    pub(crate) fn legend_capacity(&self) -> usize {
        match self.method {
            Classification::DotDensity => 2,
            Classification::Fixed => self.breaks.as_ref().map_or(1, Vec::len).min(9) + 1,
            Classification::Unique => self.classes.unwrap_or(5).min(9) + 2,
            _ => self.classes.unwrap_or(5).min(9) + 1,
        }
    }
    pub fn resolve(&self, db: &Database, layers: &[String]) -> Result<Theme> {
        if !layers.contains(&self.layer) {
            return Err("专题图层应包含在 layers 中".into());
        }
        if self
            .title
            .as_ref()
            .is_some_and(|title| title.trim().is_empty() || title.chars().count() > 48)
        {
            return Err("图例标题应为 1–48 个字符".into());
        }
        let levels = self.classes.unwrap_or(5);
        if !(1..=9).contains(&levels) {
            return Err("专题分级数应为 1–9".into());
        }
        let layer = db.get(&self.layer).ok_or("专题图层不存在")?;
        let kind = if matches!(self.method, Classification::Unique) {
            "string"
        } else {
            "number"
        };
        let field_types = layer.describe()["fields"][&self.field]
            .as_array()
            .ok_or("专题字段不存在")?;
        if !field_types.iter().any(|v| v.as_str() == Some(kind)) {
            return Err(format!("专题字段类型应为 {kind}"));
        }
        let density = matches!(self.method, Classification::DotDensity);
        let graduated = matches!(self.method, Classification::Graduated);
        if !density && self.dot_value.is_some() {
            return Err("dotValue 仅用于点密度图".into());
        }
        if (density || self.method == Classification::Unique)
            && (self.palette.is_some() || self.reverse)
        {
            return Err("仅数值分级支持 palette 和 reverse".into());
        }
        if self.method != Classification::Fixed && self.breaks.is_some() {
            return Err("仅 fixed 接受 breaks".into());
        }
        let mut dot_count = None;
        let mut classes = vec![];
        let matcher = match self.method {
            Classification::DotDensity => {
                let unit = self
                    .dot_value
                    .filter(|v| v.is_finite() && *v > 0.)
                    .ok_or("点密度图需要正数 dotValue")?;
                if self.classes.is_some()
                    || !layer.describe()["geometryTypes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|t| t == "Polygon" || t == "MultiPolygon")
                {
                    return Err("点密度图需要面图层，且不接受 classes".into());
                }
                let mut dots = 0usize;
                let mut valid = 0;
                for item in layer.candidates(None) {
                    if let Some(value) = item.feature.property(&self.field).and_then(|p| p.as_f64())
                    {
                        if value < 0. {
                            return Err("点密度字段不允许负值".into());
                        }
                        let count = (value / unit).round();
                        if count > (100000 - dots) as f64 {
                            return Err("点数超过十万，请增大 dotValue".into());
                        }
                        dots += count as usize;
                        valid += 1;
                    }
                }
                dot_count = Some(dots);
                classes.push(LegendClass {
                    label: format!("1 点 = {unit}"),
                    color: QUALITATIVE[0],
                    count: valid,
                    radius: Some(1.8),
                    upper_inclusive: None,
                });
                Matcher::UpperBounds(vec![(f64::INFINITY, QUALITATIVE[0])])
            }
            Classification::Unique => {
                let mut counts = BTreeMap::<&str, usize>::new();
                for item in layer.candidates(None) {
                    if let Some(v) = item.feature.property(&self.field).and_then(|v| v.as_str()) {
                        *counts.entry(v).or_default() += 1
                    }
                }
                let valid: usize = counts.values().sum();
                let mut sorted: Vec<_> = counts.into_iter().collect();
                sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                let mut colors = BTreeMap::new();
                for ((label, count), color) in sorted.into_iter().take(levels).zip(QUALITATIVE) {
                    classes.push(LegendClass {
                        label: label.to_string(),
                        color,
                        count,
                        radius: None,
                        upper_inclusive: None,
                    });
                    colors.insert(label.to_string(), color);
                }
                let other = valid - classes.iter().map(|c| c.count).sum::<usize>();
                if other > 0 {
                    classes.push(LegendClass {
                        label: "其他".into(),
                        color: OTHER,
                        count: other,
                        radius: None,
                        upper_inclusive: None,
                    });
                }
                Matcher::Category(colors)
            }
            method => {
                let values: Vec<f64> = layer
                    .candidates(None)
                    .filter_map(|item| item.feature.property(&self.field)?.as_f64())
                    .collect();
                let nonnegative = values.iter().all(|n| *n >= 0.);
                let rows = if method == Classification::Fixed {
                    let limits = self.breaks.as_ref().ok_or("fixed 需要 breaks 分级上限")?;
                    if self.classes.is_some()
                        || !(1..=9).contains(&limits.len())
                        || limits.windows(2).any(|w| w[0] >= w[1])
                    {
                        return Err("fixed 需要 1–9 个严格递增的上限，不可同时指定 classes".into());
                    }
                    let mut rows: Vec<_> = limits.iter().map(|&hi| (hi, 0usize)).collect();
                    for x in values {
                        let idx = limits.partition_point(|&hi| hi < x);
                        rows.get_mut(idx)
                            .ok_or("breaks 最后一个上限须覆盖字段最大值")?
                            .1 += 1;
                    }
                    rows
                } else {
                    Distribution::from_values(
                        values,
                        levels,
                        match method {
                            Classification::Jenks => Method::Jenks,
                            Classification::EqualInterval => Method::EqualInterval,
                            _ => Method::Quantile,
                        },
                    )
                    .classes
                };
                let n = rows.len();
                let labels = endpoints(&rows);
                let mut bounds = vec![];
                for (i, (upper, count)) in rows.into_iter().enumerate() {
                    let color = self.palette.unwrap_or_default().color(i, n, self.reverse);
                    let label = if i > 0 {
                        format!("({}, {}]", labels[i - 1], labels[i])
                    } else if upper == 0. && nonnegative {
                        "0".into()
                    } else {
                        format!("≤ {}", labels[i])
                    };
                    classes.push(LegendClass {
                        label,
                        color,
                        count,
                        radius: graduated.then_some(
                            (6.25 + 50.0 * i as f64 / n.saturating_sub(1).max(1) as f64).sqrt(),
                        ),
                        upper_inclusive: Some(upper),
                    });
                    bounds.push((upper, color));
                }
                Matcher::UpperBounds(bounds)
            }
        };
        let other = layer.len() - classes.iter().map(|c| c.count).sum::<usize>();
        if other > 0 {
            classes.push(LegendClass {
                label: "无数据".into(),
                color: MISSING,
                count: other,
                radius: graduated.then_some(2.5),
                upper_inclusive: None,
            })
        }
        Ok(Theme {
            legend: Legend {
                method: self.method,
                layer: self.layer.clone(),
                field: self.field.clone(),
                title: self.title.clone(),
                classes,
                dot_count,
                dot_value: self.dot_value,
            },
            matcher,
            graduated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sequential_palettes_keep_lightness_order_and_reverse_consistently() {
        let luminance = |c: [u8; 3]| {
            let [r, g, b] = c.map(|v| ((f64::from(v) / 255. + 0.055) / 1.055).powf(2.4));
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        for palette in [Palette::Teal, Palette::Blue, Palette::Amber] {
            for n in 1..=9 {
                let colors: Vec<_> = (0..n).map(|k| palette.color(k, n, false)).collect();
                assert!(colors.windows(2).all(|w| luminance(w[0]) > luminance(w[1])));
                for (i, color) in colors.iter().rev().enumerate() {
                    assert_eq!(*color, palette.color(i, n, true));
                }
            }
        }
    }
    #[test]
    fn closely_spaced_endpoints_never_have_the_same_label() {
        for d in [0.1, 0.0001, 0.00000001] {
            let labels = endpoints(&[(1., 1), (1. + d, 1)]);
            assert_ne!(labels[0], labels[1]);
        }
    }
}
