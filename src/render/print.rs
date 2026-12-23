//! Paper layout uses 96 logical pixels per inch. Only the map image is
//! supersampled. Labels, scale, frame, attribution and legend remain vector.
use super::paper::Output;
use super::{
    draw, mercator_y, resolve_theme, text, xml, Database, Layout, Legend, MapRequest, RenderedMap,
    ScaleUnit, Target, View,
};
use crate::{theme::Classification, Result};
use std::fmt::Write;

const INK: &str = "#1c3841";
const SUBTLE: &str = "#4b636a";
const RULE: &str = "#b4c5c5";

struct Page {
    width: u32,
    height: u32,
    margin: u32,
    top: u32,
    map: MapRequest,
    columns: usize,
    key_width: u32,
    title_lines: Vec<String>,
    title_size: f32,
}

fn lines(input: &str, size: f32, limit: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut row = String::new();
    let mut width = 0.;
    for c in input.chars() {
        let advance = text::width(c.encode_utf8(&mut [0; 4]), size, true);
        if width + advance > limit && !row.is_empty() {
            out.push(row.trim().to_owned());
            row.clear();
            width = 0.;
        }
        row.push(c);
        width += advance;
    }
    if !row.is_empty() {
        out.push(row.trim().to_owned());
    }
    out
}

impl Page {
    fn new(args: &MapRequest) -> Result<Self> {
        if args.title.trim().is_empty()
            || args.title.chars().count() > 100
            || args.author.chars().count() > 100
            || args.subtitle.chars().count() > 140
        {
            return Err("图名需 1–100 字，作者最多 100 字，副标题最多 140 字".into());
        }
        let paper = match args.layout {
            Layout::A4Landscape => Some((1123, 794)),
            Layout::A4Portrait => Some((794, 1123)),
            Layout::A3Landscape => Some((1587, 1123)),
            Layout::A3Portrait => Some((1123, 1587)),
            Layout::Custom => None,
        };
        let margin = if args.coordinates { 31 } else { 24 };
        let mut map = args.clone();
        if let Some((width, _)) = paper {
            map.width = width - 2 * margin;
        } else {
            View::new(args)?;
        }
        let width = paper.map_or_else(|| (map.width + 2 * margin).max(660), |p| p.0);
        let inner = width - 2 * margin;
        let key_width = inner - if width >= 960 { 212 } else { 165 };
        let columns = (key_width / 140).clamp(2, 7) as usize;
        // Reserve space independently of the active renderer to avoid feedback
        // between legend size, final viewport zoom, and scale-dependent styles.
        let maximum = std::iter::once(args.theme.as_ref())
            .chain(args.scale_themes.iter().map(|t| Some(&t.theme)))
            .flatten()
            .map(|t| t.legend_capacity())
            .max()
            .unwrap_or_else(|| {
                if args.layers.iter().any(|s| s == "tracts") {
                    5
                } else {
                    args.layers.len()
                }
            });
        let rows = maximum.div_ceil(columns).max(1);
        let title_size = if width >= 1400 {
            27.
        } else if width >= 960 {
            24.
        } else {
            21.
        };
        let space = inner as f32
            - if args.author.trim().is_empty() {
                62.
            } else {
                248.
            };
        let title_lines = lines(&args.title, title_size, space);
        let header = if args.subtitle.trim().is_empty() {
            62
        } else {
            76
        };
        let top = header
            + u32::from(args.coordinates) * 16
            + title_lines.len().saturating_sub(1) as u32 * 31;
        let bottom =
            112 + 23 * rows.saturating_sub(1) as u32 + u32::from(args.selection.is_some()) * 22;
        let height = paper.map_or_else(|| map.height + top + bottom, |p| p.1);
        map.height = height
            .checked_sub(top + bottom)
            .ok_or("纸张无法容纳图例与标题")?;
        View::new(&map)?.print_resolution(args.dpi)?;
        Ok(Self {
            width,
            height,
            margin,
            top,
            map,
            columns,
            key_width,
            title_lines,
            title_size,
        })
    }

    fn header(&self, svg: &mut String) {
        let left = self.margin;
        let right = self.width - left;
        let x = left + 14;
        let step = (self.title_lines.len() - 1) * 31;
        let baseline = if self.map.subtitle.trim().is_empty() {
            39
        } else {
            36
        };
        let bar_height = if self.map.subtitle.trim().is_empty() {
            28
        } else {
            45
        } + step;
        write!(
            svg,
            r##"<rect x="{left}" y="16" width="4" height="{bar_height}" fill="#16746f"/>"##
        )
        .unwrap();
        for (index, title) in self.title_lines.iter().enumerate() {
            write!(
                svg,
                r#"<text x="{x}" y="{}" font-size="{}" font-weight="700">{}</text>"#,
                baseline + 31 * index,
                self.title_size,
                xml(title)
            )
            .unwrap();
        }
        if !self.map.subtitle.trim().is_empty() {
            let sub = text::fit(
                self.map.subtitle.trim(),
                13.,
                false,
                (right - x - 52) as f32,
            );
            write!(
                svg,
                r#"<text x="{x}" y="{}" font-size="13" fill="{SUBTLE}">{}</text>"#,
                59 + step,
                xml(&sub)
            )
            .unwrap();
        }
        if !self.map.author.trim().is_empty() {
            let author = text::fit(&format!("制图：{}", self.map.author), 13., false, 174.);
            write!(
                svg,
                r#"<text x="{}" y="36" text-anchor="end" font-size="13" fill="{SUBTLE}">{}</text>"#,
                right - 54,
                xml(&author)
            )
            .unwrap();
        }
        write!(
            svg,
            r#"<g transform="translate({} 12)" fill="{INK}">
          <text x="0" y="9" text-anchor="middle" font-size="12" font-weight="700">N</text>
          <path d="M0 13 L-9 40 L0 34 L9 40 Z"/><path d="M0 18 L0 33 L6.6 37 Z" fill="white"/>
        </g>"#,
            right - 14
        )
        .unwrap();
    }

    fn footer(
        &self,
        svg: &mut String,
        view: &View,
        visible: &[&str],
        legend: Option<&Legend>,
        selected_count: Option<usize>,
    ) {
        let left = self.margin;
        let right = self.width - left;
        let y = self.top + view.height;
        let key = self.key_width;
        let split = left + key + 18;
        write!(svg, r#"<g transform="translate({left} {y})">"#).unwrap();
        if let Some(legend) = legend {
            theme_key(svg, legend, key, self.columns);
        } else if visible.contains(&"tracts") {
            default_tracts(svg, key);
        } else {
            base_key(svg, visible, key);
        }
        svg.push_str("</g>");
        write!(
            svg,
            r#"<path d="M{split} {} v54" stroke="{RULE}"/>"#,
            y + 15
        )
        .unwrap();
        scale(
            svg,
            view,
            self.map.scale_unit,
            split + 18,
            y + 22,
            right - split - 18,
        );
        if let (Some(count), Some(query)) = (selected_count, &self.map.selection) {
            let layer = query["layer"].as_str().unwrap_or("places");
            let row = self.height - 49;
            write!(svg,r##"<g transform="translate({left} {row})"><rect x="0" y="-9" width="14" height="10" fill="#144fb9"/>
                <desc>选中要素 · {} · 共 {count} 个</desc>
                <text x="22" y="0" font-size="12">选中{}共 {count} 个</text></g>"##,xml(layer),layer_name(layer)).unwrap();
        }
        let bottom = self.height - 14;
        let src = if visible.contains(&"buildings") {
            "Utah SGID · Microsoft · U.S. Census Bureau · © OpenStreetMap contributors"
        } else {
            "Utah SGID · U.S. Census Bureau · © OpenStreetMap contributors"
        };
        let projection = if self.width >= 780 {
            "Web Mercator   /   EPSG:3857"
        } else {
            "EPSG:3857"
        };
        write!(
            svg,
            r#"<path d="M{left} {} H{right}" stroke="{RULE}" stroke-width="0.7"/>
            <g font-size="11" fill="{SUBTLE}"><text x="{left}" y="{bottom}">{src}</text>
            <text x="{right}" y="{bottom}" text-anchor="end">{projection}</text></g>"#,
            bottom - 19
        )
        .unwrap();
    }
}

pub(super) fn layer_name(layer: &str) -> &'static str {
    match layer {
        "places" => "兴趣点",
        "roads" => "道路",
        "parks" => "公园",
        "buildings" => "建筑",
        "tracts" => "普查区",
        "boundary" => "市界",
        "analysis" => "分析分区",
        _ => "要素",
    }
}

fn nice_step(raw: f64) -> f64 {
    let base = 10f64.powf(raw.log10().floor());
    [5., 2.5, 2., 1.]
        .into_iter()
        .map(|factor| factor * base)
        .find(|&n| n <= raw)
        .unwrap_or(base)
}

fn compact(n: f64) -> String {
    let s = format!("{n:.9}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub(super) fn scale(
    svg: &mut String,
    view: &View,
    unit: ScaleUnit,
    x: u32,
    y: u32,
    available: u32,
) {
    let mpp = view.meters_per_pixel();
    let distance = mpp * (available - 8) as f64;
    let (per_unit, unit) = match unit {
        ScaleUnit::Metric if distance >= 1000. => (1000., "km"),
        ScaleUnit::Metric => (1., "m"),
        ScaleUnit::Imperial if distance >= 1609.344 => (1609.344, "mi"),
        ScaleUnit::Imperial => (0.3048, "ft"),
    };
    let value = nice_step(distance / per_unit);
    let length = value * per_unit / mpp;
    let exact = (mpp * 96. / 0.0254).max(1.);
    let unit_range = 10f64.powf((exact.log10().floor() - 2.).max(0.));
    let denominator = (exact / unit_range).round() * unit_range;
    write!(svg,r#"<g id="scale" transform="translate({x} {y})" data-meters="{:.10}" data-pixels="{length:.6}">
        <text x="0" y="0" font-size="12" font-weight="700">约 1 ∶ {denominator}</text>
        <rect y="12" width="{length:.3}" height="6" fill="white" stroke="{INK}" stroke-width="1"/>
        <path d="M0 12 h{:.3} v6 H0 Z M{:.3} 12 h{:.3} v6 h-{:.3} Z"/>
        <text x="0" y="36" font-size="11">0</text>
        <text x="{length:.3}" y="36" text-anchor="end" font-size="11">{} {unit}</text>
    </g>"#,value*per_unit,length/4.,length/2.,length/4.,length/4.,compact(value)).unwrap();
}

fn base_key(svg: &mut String, layers: &[&str], width: u32) {
    if layers.is_empty() {
        svg.push_str(r#"<text x="0" y="33" font-size="13">当前比例尺无可见图层</text>"#);
        return;
    }
    svg.push_str(r#"<text x="0" y="23" font-size="14" font-weight="700">图例</text>"#);
    let step = (width / layers.len() as u32).min(134);
    for (i, &layer) in layers.iter().enumerate() {
        let x = step * i as u32;
        let sample = match layer {
            "roads" => r##"<path d="M0 0 h22" stroke="#708787" stroke-width="2"/>"##,
            "boundary" => {
                r##"<rect y="-6" width="22" height="12" fill="none" stroke="#3e7061" stroke-width="1.6"/>"##
            }
            "places" => r##"<circle cx="10" r="4" fill="#a5492b"/>"##,
            "parks" => r##"<rect y="-6" width="22" height="12" fill="#6da56c"/>"##,
            "buildings" => r##"<rect y="-6" width="22" height="12" fill="#c2baad"/>"##,
            _ => r##"<rect y="-6" width="22" height="12" fill="#808080"/>"##,
        };
        write!(svg,r#"<g transform="translate({x} 50)">{sample}<text x="30" y="5" font-size="13">{}</text></g>"#,layer_name(layer)).unwrap();
    }
}

fn default_tracts(svg: &mut String, width: u32) {
    svg.push_str(
        r#"<text x="0" y="23" font-size="14" font-weight="700">各普查区的兴趣点数</text>"#,
    );
    let step = width / 5;
    for (index, (label, color)) in ["0–9", "10–29", "30–74", "75–149", "150 及以上"]
        .iter()
        .zip(super::TRACT_COLORS)
        .enumerate()
    {
        let [r, g, b] = color;
        let x = index as u32 * step;
        write!(svg,r#"<rect x="{x}" y="33" height="13" width="{}" fill="rgb({r},{g},{b})"/><text x="{x}" y="64" font-size="12">{label}</text>"#,step-3).unwrap();
    }
}

fn theme_key(svg: &mut String, legend: &Legend, width: u32, columns: usize) {
    let caption = legend
        .title
        .clone()
        .unwrap_or_else(|| format!("{} · {}", layer_name(&legend.layer), legend.field));
    let method = match legend.method {
        Classification::Graduated => "等级符号",
        Classification::DotDensity => "点密度",
        Classification::Quantile => "分位数",
        Classification::EqualInterval => "等距分级",
        Classification::Unique => "独立值",
        Classification::Jenks => "自然断点",
        Classification::Fixed => "固定分级",
    };
    let badge = if let Some(count) = legend.dot_count {
        format!("{method} · 共 {count} 点")
    } else {
        format!("{method} · 括号内为要素数")
    };
    let show_method =
        text::width(&caption, 14., true) + text::width(&badge, 11., false) + 14. < width as f32;
    write!(
        svg,
        r#"<text x="0" y="22" font-size="14" font-weight="700">{}</text>"#,
        xml(&text::fit(&caption, 14., true, width as f32))
    )
    .unwrap();
    if show_method {
        write!(svg,r#"<text x="{width}" y="22" font-size="11" text-anchor="end" fill="{SUBTLE}">{}</text>"#,xml(&badge)).unwrap();
    }
    let n = legend.classes.len();
    if n == 0 {
        svg.push_str(r#"<text x="0" y="52" font-size="12">查询范围内没有要素</text>"#);
        return;
    }
    let symbols = matches!(
        legend.method,
        Classification::Graduated | Classification::DotDensity
    );
    let line = legend.layer == "roads";
    let point = legend.layer == "places";
    let bars = !symbols
        && !line
        && !point
        && legend.method != Classification::Unique
        && n <= columns + 1
        && legend.classes.iter().all(|c| {
            text::width(&format!("{} ({})", c.label, c.count), 12., false)
                < (width / n as u32) as f32 - 4.
        });
    let cols = if bars { n } else { n.min(columns) };
    let step = width / cols as u32;
    for (i, c) in legend.classes.iter().enumerate() {
        let [r, g, b] = c.color;
        let fill = format!("rgb({r},{g},{b})");
        let x = (i % cols) as u32 * step;
        let y = 45 + (i / cols) as u32 * 23;
        let label = if legend.dot_value.is_some() && c.radius.is_some() {
            c.label.clone()
        } else {
            format!("{} ({})", c.label, c.count)
        };
        if bars {
            write!(svg,r#"<rect x="{x}" y="33" width="{}" height="13" fill="{fill}"/><text x="{x}" y="65" font-size="12">{}</text>"#,step-3,xml(&label)).unwrap();
            continue;
        }
        write!(svg, r#"<g transform="translate({x} {y})">"#).unwrap();
        if let Some(radius) = c.radius {
            let stroke = if legend.dot_value.is_some() {
                "none"
            } else {
                "#394f57"
            };
            write!(svg,r#"<circle cx="9" cy="0" r="{radius}" fill="{fill}" stroke="{stroke}" stroke-width="0.8"/>"#).unwrap();
        } else if point {
            write!(svg, r#"<circle cx="9" cy="0" r="3.3" fill="{fill}"/>"#).unwrap();
        } else if line {
            write!(
                svg,
                r#"<path d="M0 0 h18" stroke="{fill}" stroke-width="2.5"/>"#
            )
            .unwrap();
        } else {
            write!(
                svg,
                r#"<rect y="-6" width="17" height="12" fill="{fill}"/>"#
            )
            .unwrap();
        }
        let available = step as f32 - 29.;
        let size = (available / text::width(&label, 1., false)).clamp(10., 12.);
        write!(
            svg,
            r#"<text x="24" y="4" font-size="{size:.2}">{}</text></g>"#,
            xml(&text::fit(&label, size, false, available))
        )
        .unwrap();
    }
}

fn ticks(svg: &mut String, view: &View) {
    let b = view.bounds(0.);
    let (w, h) = (view.width, view.height);
    for longitude in [true, false] {
        let (min, max, pixels) = if longitude {
            (b.min().x, b.max().x, w)
        } else {
            (b.min().y, b.max().y, h)
        };
        let step = nice_step((max - min) * 170. / pixels as f64);
        let digits = (0..=9)
            .find(|&d| {
                let scaled = step * 10f64.powi(d);
                scaled >= 1. && (scaled - scaled.round()).abs() < 1e-7
            })
            .unwrap_or(9) as usize;
        for index in (min / step).ceil() as i64..=(max / step).floor() as i64 {
            let v = step * index as f64;
            let pos = if longitude {
                (v - view.left) * view.scale
            } else {
                (view.top - mercator_y(v)) * view.scale
            };
            if pos < 38. || pos > pixels as f64 - 38. {
                continue;
            }
            let direction = match (longitude, v < 0.) {
                (true, true) => "W",
                (true, false) => "E",
                (false, true) => "S",
                _ => "N",
            };
            let label = format!("{:.digits$}°{direction}", v.abs());
            if longitude {
                write!(svg,r#"<path d="M{pos:.2} -4 v4 M{pos:.2} {h} v4" stroke="{SUBTLE}"/>
                    <text x="{pos:.2}" y="-7" font-size="10" text-anchor="middle" fill="{SUBTLE}">{label}</text>"#).unwrap();
            } else {
                write!(svg,r#"<path d="M-4 {pos:.2} h4 M{w} {pos:.2} h4" stroke="{SUBTLE}"/>
                    <text transform="translate(-9 {pos:.2}) rotate(-90)" font-size="10" text-anchor="middle" fill="{SUBTLE}">{label}</text>"#).unwrap();
            }
        }
    }
}

pub fn inspect_print(db: &Database, args: &MapRequest) -> Result<serde_json::Value> {
    let db = &args.sources(db)?;
    let page = Page::new(args)?;
    let view = View::new(&page.map)?;
    let raster = view.print_resolution(page.map.dpi)?;
    let mut info = super::inspect_frame(db, &page.map)?;
    info["page"] = serde_json::json!({
        "width":page.width, "height":page.height,
        "mapX":(page.width-view.width)/2, "mapY":page.top,
        "dpi":page.map.dpi,"rasterWidth":raster.width,"rasterHeight":raster.height,
        "scaleDenominator":view.meters_per_pixel()*96./0.0254
    });
    Ok(info)
}
pub fn print_map(db: &Database, args: &MapRequest) -> Result<Vec<u8>> {
    compose(db, args, Output::Svg)
}

pub(super) fn compose(db: &Database, args: &MapRequest, mut output: Output) -> Result<Vec<u8>> {
    let db = &args.sources(db)?;
    let page = Page::new(args)?;
    let theme = resolve_theme(db, &page.map)?;
    let RenderedMap {
        canvas,
        view,
        selected_count,
        text,
    } = draw(db, &page.map, Target::Print, theme.as_ref())?;
    let visible = page
        .map
        .visible(db, view.zoom())?
        .into_iter()
        .map(|(k, _)| k)
        .collect::<Vec<_>>();
    let legend = theme
        .as_ref()
        .map(|t| &t.legend)
        .filter(|l| visible.contains(&l.layer.as_str()));
    let (w, h) = (page.width, page.height);
    let (mw, mh) = (view.width, view.height);
    let (x, y) = ((w - mw) / 2, page.top);
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="Noto Sans CJK SC, sans-serif" fill="{INK}">
        <title>{}</title><rect width="{w}" height="{h}" fill="{}"/>
        <defs><clipPath id="frame"><rect width="{mw}" height="{mh}"/></clipPath></defs>"#,
        xml(&args.title),
        output.background()
    );
    page.header(&mut svg);
    write!(svg, r#"<g transform="translate({x} {y})">"#).unwrap();
    output.place(&mut svg, canvas, &view, x, y)?;
    write!(
        svg,
        r##"<g clip-path="url(#frame)">{text}</g>
             <rect width="{mw}" height="{mh}" fill="none" stroke="{RULE}" stroke-width="0.85"/>"##
    )
    .unwrap();
    if args.coordinates {
        ticks(&mut svg, &view);
    }
    svg.push_str("</g>");
    page.footer(&mut svg, &view, &visible, legend, selected_count);
    svg.push_str("</svg>");
    output.finish(svg)
}
