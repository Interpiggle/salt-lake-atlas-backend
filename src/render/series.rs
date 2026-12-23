//! A small-multiple layout for three distances around the same set of features.
//! All panels share the projected envelope, frame, class boundaries and colours.
//! Citywide percentages are computed against the municipal boundary itself.
use super::paper::Output;
use super::{draw, print, resolve_theme, text, xml, MapRequest, ScaleUnit, Target, View};
use crate::{theme::Palette, toolbox::full_selection, Database, Layer, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt::Write;

const WIDTH: u32 = 476;
const HEIGHT: u32 = 272;
const UPPER: [u32; 6] = [0, 20, 40, 60, 80, 100];

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SeriesRequest {
    targets: Value,
    distances: [u32; 3],
    title: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    palette: Palette,
    #[serde(default = "dpi")]
    dpi: u32,
}

fn dpi() -> u32 {
    192
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Panel {
    meters: u32,
    coverage_pct: f64,
    area_m2: f64,
    zero_zones: usize,
    full_zones: usize,
    counts: Vec<usize>,
    #[serde(skip)]
    layer: Layer,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Series {
    title: String,
    targets: Value,
    target_count: usize,
    zone_count: usize,
    city_m2: f64,
    bbox: [f64; 4],
    labels: Vec<String>,
    colors: Vec<[u8; 3]>,
    upper_inclusive: [u32; 6],
    panels: Vec<Panel>,
    #[serde(skip)]
    map: MapRequest,
    #[serde(skip)]
    author: String,
}

fn spec(targets: &Value, layer: &str, distance: u32) -> Value {
    json!({"zones":{"layer":layer},"targets":targets,"metric":"coverage","bufferMeters":distance})
}

impl SeriesRequest {
    /// The service supplies its snapshot-scoped analysis cache. The same method
    /// can instead receive a plain closure calling analyze() in a Rust client.
    pub fn calculate(
        &self,
        db: &Database,
        derive: impl Fn(Value) -> Result<Layer>,
    ) -> Result<Series> {
        if self.title.trim().is_empty()
            || self.title.chars().count() > 32
            || self.author.chars().count() > 32
        {
            return Err("对比图需要 1–32 字标题，作者最多 32 字".into());
        }
        if self.distances[0] == 0
            || self.distances[2] > 50_000
            || self.distances.windows(2).any(|w| w[0] >= w[1])
        {
            return Err("distances 需要 3 个严格递增的整数距离，范围 1–50000 米".into());
        }
        if self.targets["layer"].as_str().is_none() {
            return Err("targets 需要 layer".into());
        }
        let target_count = full_selection(db, &self.targets)?.items.len();
        let city = db
            .get("boundary")
            .filter(|l| l.len() == 1)
            .ok_or("需要一条市界记录")?;
        let zone_count = db
            .get("tracts")
            .filter(|l| !l.is_empty())
            .ok_or("需要普查区图层")?
            .len();
        let [w, s, e, n]: [f64; 4] =
            serde_json::from_value(city.describe()["bbox"].clone()).map_err(|e| e.to_string())?;
        let dx = (e - w) * 0.04;
        let dy = (n - s) * 0.04;
        let bbox = [w - dx, s - dy, e + dx, n + dy];
        let map: MapRequest = serde_json::from_value(json!({
            "bbox": bbox,
            "layers": ["analysis", "boundary"],
            "width": WIDTH, "height": HEIGHT, "dpi": self.dpi,
            "theme": {
                "layer": "analysis", "method": "fixed", "breaks": UPPER,
                "field": "COVER_PCT", "palette": self.palette
            }
        }))
        .map_err(|e| e.to_string())?;
        View::new(&map)?.print_resolution(self.dpi)?;
        let mut panels = Vec::with_capacity(3);
        let mut colors = Vec::new();
        let mut labels = Vec::new();
        let mut city_m2 = 0.;
        let mut view = db.clone();
        for meters in self.distances {
            let boundary = derive(spec(&self.targets, "boundary", meters))?;
            let row = &boundary
                .candidates(None)
                .next()
                .ok_or("缺少市界统计")?
                .feature;
            let number = |name: &str| {
                row.property(name)
                    .and_then(Value::as_f64)
                    .ok_or("市界覆盖率字段缺失")
            };
            city_m2 = number("ZONE_M2")?;
            let layer = derive(spec(&self.targets, "tracts", meters))?;
            view.insert("analysis".into(), layer.clone());
            let legend = resolve_theme(&view, &map)?.ok_or("需要覆盖率图例")?.legend;
            let counts: Vec<_> = legend.classes.iter().map(|c| c.count).collect();
            if counts.len() != UPPER.len() || counts.iter().sum::<usize>() != zone_count {
                return Err("分区统计与覆盖率分级不一致".into());
            }
            if panels.is_empty() {
                colors = legend.classes.iter().map(|c| c.color).collect();
                labels = legend.classes.into_iter().map(|c| c.label).collect();
            }
            let full_zones = layer
                .candidates(None)
                .filter(|r| r.feature.property("GAP_M2").and_then(Value::as_f64) == Some(0.))
                .count();
            panels.push(Panel {
                meters,
                coverage_pct: number("COVER_PCT")?,
                area_m2: number("COVER_M2")?,
                zero_zones: counts[0],
                full_zones,
                counts,
                layer,
            });
        }
        Ok(Series {
            title: self.title.clone(),
            author: self.author.clone(),
            targets: self.targets.clone(),
            target_count,
            zone_count,
            city_m2,
            bbox,
            labels,
            colors,
            upper_inclusive: UPPER,
            panels,
            map,
        })
    }
}

impl Series {
    fn panel(
        &self,
        svg: &mut String,
        db: &mut Database,
        panel: &Panel,
        top: u32,
        output: &mut Output,
    ) -> Result<()> {
        db.insert("analysis".into(), panel.layer.clone());
        let theme = resolve_theme(db, &self.map)?;
        let image = draw(db, &self.map, Target::Print, theme.as_ref())?;
        let meters = panel.meters;
        let pct = panel.coverage_pct;
        let area = panel.area_m2 / 1e6;
        write!(svg, r#"<g transform="translate(28 {top})">"#).unwrap();
        output.place(svg, image.canvas, &image.view, 28, top)?;
        write!(svg,r##"<rect width="{WIDTH}" height="{HEIGHT}" fill="none" stroke="#cad6d6"/>
            <g transform="translate(498 0)">
            <text y="22" font-weight="700" font-size="21">{meters} 米</text>
            <text y="60" font-weight="700" font-size="31">{pct:.2}%</text>
            <text x="225" y="59" text-anchor="end" font-size="12" fill="#51696e">全市面积覆盖率</text>
            <text y="83" font-size="13" fill="#3e5b62">覆盖面积 {area:.2} km²</text>
            <path d="M0 96 H225" stroke="#cdd8d7"/>
            <text y="115" font-size="12" font-weight="700">覆盖率（%）</text>
            <text x="225" y="115" font-size="12" font-weight="700" text-anchor="end">普查区数</text>
            "##).unwrap();
        for (i, (&count, color)) in panel.counts.iter().zip(&self.colors).enumerate() {
            let y = 128 + 18 * i;
            let [r, g, b] = color;
            let width = 118. * count as f64 / self.zone_count as f64;
            write!(svg,r##"<g transform="translate(0 {y})">
              <text y="9" font-size="11.5">{}</text>
              <rect x="69" width="118" height="9" fill="#f0f3f4"/>
              <rect x="69" width="{width:.3}" height="9" fill="rgb({r},{g},{b})" stroke="#829998" stroke-width="0.45"/>
              <text x="225" y="9" font-size="12" text-anchor="end">{count}</text></g>"##,xml(&self.labels[i])).unwrap();
        }
        write!(svg,r##"<text y="261" font-size="12" fill="#405960">全覆盖 {} 区　·　零覆盖 {} 区</text></g></g>"##,panel.full_zones,panel.zero_zones).unwrap();
        Ok(())
    }

    pub fn svg(&self, db: &Database) -> Result<Vec<u8>> {
        self.compose(db, Output::Svg)
    }

    fn compose(&self, db: &Database, mut output: Output) -> Result<Vec<u8>> {
        let view = View::new(&self.map)?;
        let mut db = db.clone();
        let title = xml(&self.title);
        let heading = text::fit(&self.title, 24., true, 677.);
        let target = print::layer_name(self.targets["layer"].as_str().unwrap_or(""));
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="794" height="1123" viewBox="0 0 794 1123" font-family="Noto Sans CJK SC, sans-serif" fill="#1c3841">
            <title>{title}</title><rect width="794" height="1123" fill="{}"/>
            <rect x="28" y="23" width="4" height="44" fill="#16746f"/>
            <text x="42" y="42" font-size="24" font-weight="700">{}</text>
            <text x="42" y="67" font-size="13" fill="#476169">盐湖城　·　{target} {} 个　·　{} 个普查区　·　市界面积 {:.2} km²</text>
            <g transform="translate(752 20)"><text text-anchor="middle" y="10" font-size="12" font-weight="700">N</text>
            <path d="M0 14 L-9 41 L0 35 L9 41 Z"/><path d="M0 19 L0 34 L6.5 38 Z" fill="white"/></g>"##,
            output.background(),
            xml(&heading),
            self.target_count,
            self.zone_count,
            self.city_m2 / 1e6
        );
        for (i, panel) in self.panels.iter().enumerate() {
            self.panel(&mut svg, &mut db, panel, 90 + 295 * i as u32, &mut output)?;
        }
        svg.push_str(
            r##"<path d="M28 970 H766" stroke="#acbfc0"/>
            <text x="28" y="995" font-size="14" font-weight="700">普查区面积覆盖率（%）</text>"##,
        );
        for (index, (label, [r, g, b])) in self.labels.iter().zip(&self.colors).enumerate() {
            let x = 28 + 85 * index;
            write!(
                svg,
                r#"<rect x="{x}" y="1007" width="82" height="12" fill="rgb({r},{g},{b})"/>
                <text x="{x}" y="1036" font-size="12">{}</text>"#,
                xml(label)
            )
            .unwrap();
        }
        print::scale(&mut svg, &view, ScaleUnit::Metric, 562, 995, 180);
        svg.push_str(r##"<text x="28" y="1064" font-size="12" fill="#405960">按直线距离计算，重叠范围只计一次。各区只统计市界内的部分。覆盖率描述面积，不能推算步行时间或受益人口。</text>
            <path d="M28 1080 H766" stroke="#c5d2d1"/>
            <g font-size="10.5" fill="#53686c"><text x="28" y="1101">Utah SGID · U.S. Census Bureau · © OpenStreetMap contributors · EPSG:3857</text>"##);
        if !self.author.trim().is_empty() {
            write!(
                svg,
                r#"<text x="766" y="1101" text-anchor="end">制图：{}</text>"#,
                xml(&text::fit(&self.author, 10.5, false, 225.))
            )
            .unwrap();
        }
        svg.push_str("</g></svg>");
        output.finish(svg)
    }
    pub fn pdf(&self, db: &Database) -> Result<Vec<u8>> {
        self.compose(db, Output::pdf())
    }
}
