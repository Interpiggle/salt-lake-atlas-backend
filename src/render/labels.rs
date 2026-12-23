//! Screen-space labeling. Earlier rules win, then priority, extent and source ID.
//! Decluttering affects drawing alone; the underlying source and queries stay complete.
use super::{
    basemap, text, xml, Database, Detail, Graphic, Item, MapRequest, Theme, View, ZoomRange,
};
use crate::Result;
use geo::{Geometry, LineString, Polygon};
use rstar::{primitives::Rectangle, RTree, RTreeObject};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Write};

type Box2 = Rectangle<[f32; 2]>;
type ScreenPoint = (f32, f32);
type Candidate = (f32, f32, f32);

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Rule {
    layer: String,
    #[serde(default = "default_field")]
    field: String,
    #[serde(default = "default_size")]
    size: f32,
    #[serde(default = "default_limit")]
    limit: usize,
    color: Option<[u8; 3]>,
    priority_field: Option<String>,
    min_zoom: Option<f64>,
    max_zoom: Option<f64>,
    decimals: Option<usize>,
    #[serde(default)]
    suffix: String,
}
fn default_field() -> String {
    "name".to_owned()
}
fn default_size() -> f32 {
    12.
}
fn default_limit() -> usize {
    36
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Label {
    layer: String,
    id: u64,
    text: String,
    x: f32,
    y: f32,
    angle: f32,
    size: f32,
    color: [u8; 3],
    bounds: [f32; 4],
}

fn light_text(c: [u8; 3]) -> bool {
    // Contrast of white and dark ink against the symbol. Linearize sRGB.
    let l = c.map(|v| {
        let x = f32::from(v) / 255.;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2] < 0.21
}

impl Label {
    pub(super) fn append(&self, svg: &mut String) {
        let [r, g, b] = self.color;
        let halo = if light_text(self.color) {
            "white"
        } else {
            "rgb(22,50,63)"
        };
        write!(svg, r#"<text transform="translate({:.2} {:.2}) rotate({:.2})" x="0" y="{:.2}" font-size="{}" font-weight="700" text-anchor="middle" fill="rgb({r},{g},{b})" stroke="{halo}" stroke-width="{:.1}" stroke-linejoin="round" paint-order="stroke fill">{}</text>"#,
            self.x,self.y,self.angle,self.size*0.35,self.size,(self.size*0.22).clamp(2.0,4.0),xml(&self.text)).unwrap();
    }
}

impl Rule {
    fn active(&self, db: &Database, args: &MapRequest, zoom: f64) -> Result<bool> {
        let layer = db
            .get(&self.layer)
            .filter(|_| args.layers.contains(&self.layer))
            .ok_or("标注图层应包含在 layers 中")?;
        if !(9.0..=32.).contains(&self.size) || !(1..=128).contains(&self.limit) {
            return Err("自动标注字号应为 9–32，limit 应为 1–128".into());
        }
        if self.suffix.chars().count() > 12
            || self.suffix.chars().any(char::is_control)
            || self.decimals.is_some_and(|n| n > 6)
        {
            return Err("标注后缀最多 12 字，小数位最多 6 位".into());
        }
        let fields = &layer.describe()["fields"];
        if !fields[&self.field]
            .as_array()
            .is_some_and(|types| types.iter().any(|t| t == "string" || t == "number"))
        {
            return Err(format!("标注字段 {} 应为字符串或数值", self.field));
        }
        if self
            .priority_field
            .as_ref()
            .is_some_and(|name| !layer.is_numeric(name))
            || (self.decimals.is_some() && !layer.is_numeric(&self.field))
        {
            return Err("标注排序或小数位需使用数值字段".into());
        }
        if self.min_zoom.is_none() && self.max_zoom.is_none() {
            return Ok(true);
        }
        let (min, max) = ZoomRange {
            min_zoom: self.min_zoom,
            max_zoom: self.max_zoom,
        }
        .limits()?;
        Ok(zoom >= min - 1e-9 && zoom <= max + 1e-9)
    }
    fn label(&self, item: &Item) -> Option<(String, bool)> {
        let v = item.feature.property(&self.field)?;
        let mut s = if let Some(value) = v.as_f64() {
            let d = self.decimals.unwrap_or(usize::from(value.fract() != 0.));
            let step = 10f64.powi(-(d as i32));
            // Follow the actual formatted value, including half-even ties and
            // inexact binary decimals. Only exact endpoints may print as 0/100.
            let rounded = format!("{value:.d$}");
            if value != 0. && value.abs() < step && rounded.parse::<f64>() == Ok(0.) {
                if value > 0. {
                    format!("<{step:.d$}")
                } else {
                    format!(">-{step:.d$}")
                }
            } else if self.field == "COVER_PCT"
                && value < 100.
                && value > 100. - step
                && rounded.parse::<f64>() == Ok(100.)
            {
                format!(">{:.d$}", 100. - step)
            } else {
                rounded
            }
        } else {
            v.as_str()?.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        if s.is_empty() || s.chars().count() > 80 {
            return None;
        }
        s.push_str(&self.suffix);
        Some((s, v.is_string()))
    }
    fn ink(&self, item: &Item, theme: Option<&Theme>) -> [u8; 3] {
        if let Some(c) = self.color {
            return c;
        }
        if theme.is_some_and(|t| {
            t.legend.layer == self.layer && !t.uses_symbols() && light_text(t.color(item))
        }) && matches!(
            item.geometry,
            Geometry::Polygon(_) | Geometry::MultiPolygon(_)
        ) {
            return [255; 3];
        }
        match self.layer.as_str() {
            "parks" => [26, 72, 50],
            "roads" => [76, 90, 98],
            _ => [25, 52, 65],
        }
    }
}

struct Layout<'a> {
    view: &'a View,
    occupied: RTree<Box2>,
}
impl Layout<'_> {
    fn available(&self, (x, y, angle): Candidate, width: f32, height: f32) -> Option<Box2> {
        let (sin, cos) = angle.to_radians().sin_cos();
        let dx = (cos.abs() * width + sin.abs() * height) / 2.;
        let dy = (sin.abs() * width + cos.abs() * height) / 2.;
        if x - dx < 3.
            || x + dx > self.view.width as f32 - 3.
            || y - dy < 3.
            || y + dy > self.view.height as f32 - 3.
        {
            return None;
        }
        let bounds = Box2::from_corners([x - dx, y - dy], [x + dx, y + dy]);
        self.occupied
            .locate_in_envelope_intersecting(&bounds.envelope())
            .next()
            .is_none()
            .then_some(bounds)
    }
    fn offset_point(&self, p: geo::Point, w: f32, h: f32) -> Option<Candidate> {
        let (x, y) = self.view.pixel(p.0);
        let dx = w / 2. + 5.;
        let dy = h / 2. + 5.;
        [
            (dx, 0.),
            (-dx, 0.),
            (0., -dy),
            (0., dy),
            (dx, -dy),
            (-dx, -dy),
            (dx, dy),
            (-dx, dy),
        ]
        .into_iter()
        .map(|(a, b)| (x + a, y + b, 0.))
        .find(|&c| self.available(c, w, h).is_some())
    }
    fn on_line(&self, line: &LineString, w: f32, h: f32) -> Option<(f32, Candidate)> {
        let mut best = None;
        for segment in line.0.windows(2) {
            let a = self.view.pixel(segment[0]);
            let b = self.view.pixel(segment[1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let length = dx.hypot(dy);
            if length < w + 6. {
                continue;
            }
            let mut lower = 0f32;
            let mut upper = 1f32;
            // Clip the candidate baseline to the visible portion of this road.
            for (p, d, edge) in [
                (a.0, dx, self.view.width as f32),
                (a.1, dy, self.view.height as f32),
            ] {
                if d == 0. {
                    continue;
                }
                let left = (4. - p) / d;
                let right = (edge - 4. - p) / d;
                lower = lower.max(left.min(right));
                upper = upper.min(left.max(right));
            }
            let visible = (upper - lower) * length;
            if visible < w + 5. {
                continue;
            }
            let mut angle = dy.atan2(dx).to_degrees();
            if angle >= 90. {
                angle -= 180.;
            } else if angle < -90. {
                angle += 180.;
            }
            // Nearly vertical streets all read from bottom to top.
            if angle > 78. {
                angle -= 180.;
            }
            let mid = (upper + lower) / 2.;
            let c = (a.0 + dx * mid, a.1 + dy * mid, angle);
            if best.is_none_or(|(score, _)| visible > score) && self.available(c, w, h).is_some() {
                best = Some((visible, c));
            }
        }
        best
    }
    // For each horizontal strip, compute inside spans by even/odd crossings.
    // Subtract every polygon edge touching the full text height, including
    // inner rings. A label cannot bridge a bay, courtyard, or another label.
    fn in_polygon(&self, polygon: &Polygon, w: f32, h: f32) -> Option<(f32, Candidate)> {
        let mut edges = Vec::new();
        let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for ring in std::iter::once(polygon.exterior()).chain(polygon.interiors()) {
            let mut prev: Option<ScreenPoint> = None;
            for &p in ring.coords() {
                let (x, y) = self.view.pixel(p);
                if let Some(a) = prev {
                    edges.push((a, (x, y)));
                }
                prev = Some((x, y));
                top = top.min(y);
                bottom = bottom.max(y);
                left = left.min(x);
                right = right.max(x);
            }
        }
        top = top.max(4.);
        bottom = bottom.min(self.view.height as f32 - 4.);
        left = left.max(4.);
        right = right.min(self.view.width as f32 - 4.);
        if right - left < w || bottom - top < h {
            return None;
        }
        let mid = (top + bottom) * 0.5;
        let mut best = None;
        let mut crossings = Vec::new();
        let mut blocked = Vec::new();
        for step in -8..=8 {
            let y = mid + (bottom - top - h) * step as f32 / 16.;
            let (lo, hi) = (y - h / 2., y + h / 2.);
            crossings.clear();
            blocked.clear();
            for &((x1, y1), (x2, y2)) in &edges {
                let low = y1.min(y2);
                let high = y1.max(y2);
                if high < lo || low > hi {
                    continue;
                }
                if low == high {
                    blocked.push((x1.min(x2), x1.max(x2)));
                    continue;
                }
                let at = |pos: f32| x1 + (pos - y1) / (y2 - y1) * (x2 - x1);
                if low <= y && y < high {
                    crossings.push(at(y));
                }
                let a = at(lo.max(low));
                let b = at(hi.min(high));
                blocked.push((a.min(b), a.max(b)));
            }
            let band = Box2::from_corners([left, lo], [right, hi]);
            for other in self
                .occupied
                .locate_in_envelope_intersecting(&band.envelope())
            {
                blocked.push((other.lower()[0] - 1., other.upper()[0] + 1.));
            }
            crossings.sort_unstable_by(f32::total_cmp);
            blocked.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut consider = |a: f32, b: f32| {
                if b - a < w {
                    return;
                }
                let x = (a + b) * 0.5;
                let score =
                    (b - a) - 1.7 * (y - mid).abs() - 0.5 * (x - (left + right) * 0.5).abs();
                let c = (x, y, 0.);
                if best.is_none_or(|(s, _)| score > s) && self.available(c, w, h).is_some() {
                    best = Some((score, c));
                }
            };
            for span in crossings.as_chunks::<2>().0 {
                let mut x = span[0].max(left);
                let end = span[1].min(right);
                if end - x < w {
                    continue;
                }
                for &(a, b) in &blocked {
                    if b <= x {
                        continue;
                    }
                    if a >= end {
                        break;
                    }
                    consider(x, a);
                    x = x.max(b);
                    if x >= end {
                        break;
                    }
                }
                consider(x, end);
            }
        }
        best
    }
    fn place(&self, g: &Geometry, w: f32, h: f32) -> Option<Candidate> {
        match g {
            Geometry::Point(p) => self.offset_point(*p, w, h),
            Geometry::MultiPoint(points) => points.iter().find_map(|p| self.offset_point(*p, w, h)),
            Geometry::LineString(line) => self.on_line(line, w, h).map(|c| c.1),
            Geometry::MultiLineString(lines) => lines
                .iter()
                .filter_map(|l| self.on_line(l, w, h))
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|c| c.1),
            Geometry::Polygon(area) => self.in_polygon(area, w, h).map(|c| c.1),
            Geometry::MultiPolygon(areas) => areas
                .iter()
                .filter_map(|p| self.in_polygon(p, w, h))
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|c| c.1),
            _ => None,
        }
    }
    fn reserve(&mut self, graphics: &[Graphic]) -> Result<()> {
        for graphic in graphics {
            if !matches!(graphic, Graphic::Text { .. } | Graphic::Point { .. }) {
                continue;
            }
            let mark = graphic.mark()?;
            let size = mark.style.size;
            if let Some((s, p)) = mark.text {
                let (x, y) = self.view.pixel(p.0);
                let (sin, cos) = mark.style.angle.to_radians().sin_cos();
                let mut min = [x, y];
                let mut max = [x, y];
                let half = text::width(s, size, false) / 2.;
                for dx in [-half, half] {
                    for dy in [-size * 0.65, size * 0.65] {
                        let (a, b) = (x + dx * cos - dy * sin, y + dx * sin + dy * cos);
                        min = [min[0].min(a - 3.), min[1].min(b - 3.)];
                        max = [max[0].max(a + 3.), max[1].max(b + 3.)];
                    }
                }
                self.occupied.insert(Box2::from_corners(min, max));
            } else if let Geometry::Point(p) = mark.geometry {
                let (x, y) = self.view.pixel(p.0);
                let d = size * 0.5 + 2.;
                self.occupied
                    .insert(Box2::from_corners([x - d, y - d], [x + d, y + d]));
            }
        }
        Ok(())
    }
}

pub(super) fn plan(
    db: &Database,
    args: &MapRequest,
    view: &View,
    theme: Option<&Theme>,
    visible: &[(&str, Detail)],
) -> Result<Vec<Label>> {
    if args.labels.is_empty() {
        return Ok(Vec::new());
    }
    if args.labels.len() > 8 {
        return Err("自动标注最多 8 组规则".into());
    }
    let mut layout = Layout {
        view,
        occupied: RTree::new(),
    };
    layout.reserve(&args.graphics)?;
    if visible.iter().any(|(name, _)| *name == "places") {
        let radius = 4.5;
        for item in db["places"].candidates(Some(view.bounds(radius))) {
            if let Geometry::Point(p) = item.geometry {
                let (x, y) = view.pixel(p.0);
                let r = radius as f32;
                layout
                    .occupied
                    .insert(Box2::from_corners([x - r, y - r], [x + r, y + r]));
            }
        }
    }
    let mut labels = Vec::new();
    for rule in &args.labels {
        if !rule.active(db, args, view.zoom())? {
            continue;
        }
        let Some(&(_, detail)) = visible.iter().find(|(key, _)| *key == rule.layer) else {
            continue;
        };
        let mut items: Vec<_> = db[&rule.layer]
            .candidates(Some(view.bounds(0.)))
            .filter(|item| rule.layer != "roads" || basemap::draw_street(item, detail, view.zoom()))
            .map(|item| {
                let priority = rule
                    .priority_field
                    .as_ref()
                    .and_then(|k| item.feature.property(k)?.as_f64())
                    .unwrap_or(f64::NEG_INFINITY);
                let span = item.bounds.width().hypot(item.bounds.height());
                (priority, span, item)
            })
            .collect();
        items.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)));
        // Source identifiers tend to follow import order. Give each grid cell
        // a first choice before filling a second slot in a dense neighbourhood.
        if rule.layer == "places" {
            let cols = ((rule.limit as f32 * view.width as f32 / view.height as f32)
                .sqrt()
                .round() as usize)
                .max(1);
            let rows = rule.limit.div_ceil(cols);
            let mut taken = vec![0; cols * rows];
            let mut ranked = Vec::with_capacity(items.len());
            for item in items {
                let (x, y) = view.pixel(item.2.bounds.center());
                let col = (x * cols as f32 / view.width as f32) as usize;
                let row = (y * rows as f32 / view.height as f32) as usize;
                let index = row.min(rows - 1) * cols + col.min(cols - 1);
                ranked.push((taken[index], item));
                taken[index] += 1;
            }
            ranked.sort_by_key(|(rank, _)| *rank);
            items = ranked.into_iter().map(|(_, item)| item).collect();
        }
        let mut seen = BTreeSet::new();
        let mut count = 0;
        for (_, _, item) in items {
            if count >= rule.limit || labels.len() >= 256 {
                break;
            }
            let Some((text, is_name)) = rule.label(item) else {
                continue;
            };
            let unique = is_name && rule.field == "name";
            if unique && seen.contains(&text) {
                continue;
            }
            let w = text::width(&text, rule.size, true) + 8.;
            let h = rule.size * 1.2 + 5.;
            if matches!(
                item.geometry,
                Geometry::Polygon(_) | Geometry::MultiPolygon(_)
            ) && item.bounds.width() * view.scale < w as f64
            {
                continue;
            }
            let Some(c) = layout.place(&item.geometry, w, h) else {
                continue;
            };
            let Some(bounds) = layout.available(c, w, h) else {
                continue;
            };
            layout.occupied.insert(bounds);
            if unique {
                seen.insert(text.clone());
            }
            count += 1;
            labels.push(Label {
                layer: rule.layer.clone(),
                id: item.id(),
                text,
                x: c.0,
                y: c.1,
                angle: c.2,
                size: rule.size,
                color: rule.ink(item, theme),
                bounds: [
                    bounds.lower()[0],
                    bounds.lower()[1],
                    bounds.upper()[0],
                    bounds.upper()[1],
                ],
            });
        }
    }
    Ok(labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{polygon, Contains, Rect};

    fn frame() -> View {
        View {
            dpr: 1.,
            left: 0.,
            top: 1.,
            scale: 300.,
            width: 300,
            height: 300,
        }
    }

    #[test]
    fn a_label_box_never_bridges_a_hole() {
        let view = frame();
        let layout = Layout {
            view: &view,
            occupied: RTree::new(),
        };
        let donut = polygon!(
            exterior:[(x:0.,y:0.),(x:1.,y:0.),(x:1.,y:1.),(x:0.,y:1.)],
            interiors:[[(x:0.2,y:0.2),(x:0.8,y:0.2),(x:0.8,y:0.8),(x:0.2,y:0.8)]]
        );
        let (_, (x, y, _)) = layout.in_polygon(&donut, 110., 20.).unwrap();
        let to_map = |x: f32, y: f32| {
            (
                x as f64 / view.scale,
                super::super::latitude(view.top - y as f64 / view.scale),
            )
        };
        let rect = Rect::new(to_map(x - 55., y - 10.), to_map(x + 55., y + 10.));
        assert!(donut.contains(&rect));
        assert!(layout.in_polygon(&donut, 100., 100.).is_none());
    }

    #[test]
    fn colliding_point_label_uses_another_side() {
        let view = frame();
        let mut layout = Layout {
            view: &view,
            occupied: RTree::new(),
        };
        let p = geo::Point::new(0.5, 0.5);
        let a = layout.offset_point(p, 70., 18.).unwrap();
        layout
            .occupied
            .insert(layout.available(a, 70., 18.).unwrap());
        let b = layout.offset_point(p, 70., 18.).unwrap();
        assert!(a.0 > 150. && b.0 < 150.);
    }

    #[test]
    fn rounded_percentages_reserve_zero_and_one_hundred_for_exact_endpoints() {
        let rule: Rule = serde_json::from_value(
            serde_json::json!({"layer":"analysis","field":"COVER_PCT","decimals":0,"suffix":"%"}),
        )
        .unwrap();
        for (value, expected) in [
            (0., "0%"),
            (0.12, "<1%"),
            (0.5, "<1%"),
            (0.51, "1%"),
            (46.4, "46%"),
            (99.49, "99%"),
            (99.5, ">99%"),
            (99.95, ">99%"),
            (100., "100%"),
        ] {
            let mut f = geojson::Feature {
                geometry: Some(geojson::Geometry::from(&geo::Point::new(0., 0.))),
                ..Default::default()
            };
            f.set_property("COVER_PCT", value);
            let row = Item::from_feature(f).unwrap();
            assert_eq!(rule.label(&row).unwrap().0, expected);
        }
    }
}
