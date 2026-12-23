//! Draw local data in Web Mercator. Tile and print requests share the same renderer.
mod basemap;
mod paper;
mod print;
mod series;
pub use print::{inspect_print, print_map};
pub use series::{Series, SeriesRequest};
mod labels;
mod marks;
mod text;
use crate::graphics::Graphic;
use crate::{
    catalog::{Database, Item},
    theme::{Legend, Theme, ThemeSpec},
};
use basemap::Detail;
use geo::{Coord, Geometry, LineString, Polygon, Rect};
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

const MAX_LAT: f64 = 85.0511287798066;
fn mercator_y(lat: f64) -> f64 {
    lat.to_radians().tan().asinh().to_degrees()
}
fn latitude(y: f64) -> f64 {
    y.to_radians().sinh().atan().to_degrees()
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapRequest {
    bbox: [f64; 4],
    layers: Vec<String>,
    #[serde(default)]
    detail: Detail,
    #[serde(default, rename = "visibility")]
    visibility: BTreeMap<String, ZoomRange>,
    #[serde(default = "default_width")]
    width: u32,
    #[serde(default = "default_height")]
    height: u32,
    #[serde(default = "default_title")]
    title: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    coordinates: bool,
    #[serde(default, rename = "scaleUnit")]
    scale_unit: ScaleUnit,
    #[serde(default = "screen_dpi")]
    dpi: u32,
    #[serde(default)]
    layout: Layout,
    #[serde(default)]
    selection: Option<serde_json::Value>,
    #[serde(default)]
    analysis: Option<crate::Analysis>,
    #[serde(default)]
    theme: Option<ThemeSpec>,
    #[serde(default, rename = "scaleThemes")]
    scale_themes: Vec<ScaleTheme>,
    #[serde(default)]
    labels: Vec<labels::Rule>,
    #[serde(default)]
    graphics: Vec<Graphic>,
}
impl MapRequest {
    fn sources<'a>(&self, db: &'a Database) -> crate::Result<Cow<'a, Database>> {
        let Some(spec) = &self.analysis else {
            return Ok(Cow::Borrowed(db));
        };
        if !self.layers.iter().any(|name| name == "analysis") {
            return Err("使用分区分析时请在 layers 中加入 analysis".into());
        }
        crate::analysis::extend(db, spec).map(Cow::Owned)
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ZoomRange {
    min_zoom: Option<f64>,
    max_zoom: Option<f64>,
}
impl ZoomRange {
    fn limits(&self) -> Result<(f64, f64), String> {
        let min = self.min_zoom.unwrap_or(f64::NEG_INFINITY);
        let max = self.max_zoom.unwrap_or(f64::INFINITY);
        if (self.min_zoom.is_none() && self.max_zoom.is_none())
            || min > max
            || [self.min_zoom, self.max_zoom]
                .into_iter()
                .flatten()
                .any(|z| !(0.0..=24.0).contains(&z))
        {
            return Err("比例尺规则需要 0–24 内的 minZoom 或 maxZoom，且下限不超过上限".into());
        }
        Ok((min, max))
    }
}
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Layout {
    #[default]
    Custom,
    A4Landscape,
    A4Portrait,
    A3Landscape,
    A3Portrait,
}
fn screen_dpi() -> u32 {
    96
}

#[derive(Default, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ScaleUnit {
    #[default]
    Metric,
    Imperial,
}
fn default_width() -> u32 {
    1200
}
fn default_height() -> u32 {
    800
}
fn default_title() -> String {
    "盐湖城空间图集".into()
}

#[derive(Clone, Copy)]
struct Symbol {
    rgb: [u8; 3],
    outline: bool,
    alpha: u8,
    width: f32,
    radius: f32,
}
const TRACT_COLORS: [[u8; 3]; 5] = [
    [231, 241, 212],
    [183, 214, 151],
    [129, 180, 139],
    [68, 138, 128],
    [32, 89, 105],
];
fn layer_symbol(key: &str, item: &Item) -> Symbol {
    let rgb = match key {
        "places" => [175, 76, 43],
        "parks" => [109, 165, 108],
        "roads" => [132, 146, 145],
        "buildings" => [166, 156, 142],
        "boundary" => [62, 112, 97],
        "tracts" => {
            let count = item
                .feature
                .property("POI_COUNT")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            TRACT_COLORS[[10, 30, 75, 150].iter().filter(|&&k| count >= k).count()]
        }
        _ => [128, 128, 128],
    };
    Symbol {
        rgb,
        outline: matches!(key, "roads" | "boundary"),
        alpha: 255,
        radius: 2.4,
        width: if key == "boundary" { 1.8 } else { 1.0 },
    }
}
#[derive(Clone, Copy)]
struct View {
    dpr: f64,
    left: f64,
    top: f64,
    scale: f64,
    width: u32,
    height: u32,
}
impl View {
    fn new(args: &MapRequest) -> Result<Self, String> {
        let [w, s, e, n] = args.bbox;
        if ![w, s, e, n].iter().all(|v| v.is_finite())
            || w < -180.0
            || e > 180.0
            || s < -MAX_LAT
            || n > MAX_LAT
            || e - w < 1e-9
            || n - s < 1e-9
        {
            return Err("地图范围无效或超出 Web Mercator 范围".into());
        }
        let (width, height) = (args.width, args.height);
        if !(64..=2400).contains(&width) || !(64..=2400).contains(&height) {
            return Err("宽高须为 64–2400 像素".into());
        }
        let top = mercator_y(n);
        let bottom = mercator_y(s);
        let scale = (width as f64 / (e - w)).min(height as f64 / (top - bottom));
        Ok(Self {
            dpr: 1.,
            left: (w + e - width as f64 / scale) / 2.0,
            top: (top + bottom + height as f64 / scale) / 2.0,
            scale,
            width,
            height,
        })
    }
    fn print_resolution(&self, dpi: u32) -> crate::Result<Self> {
        if !(96..=300).contains(&dpi) {
            return Err("打印 dpi 应为 96–300".into());
        }
        let dpr = f64::from(dpi) / 96.;
        let width = (self.width as f64 * dpr).round() as u32;
        let height = (self.height as f64 * dpr).round() as u32;
        if width * height > 18_000_000 {
            return Err("打印栅格超过 1800 万像素，请减小输出尺寸或 dpi".into());
        }
        Ok(Self {
            dpr,
            width,
            height,
            scale: self.scale * dpr,
            ..*self
        })
    }
    fn pixel(&self, c: Coord) -> (f32, f32) {
        (
            ((c.x - self.left) * self.scale) as f32,
            ((self.top - mercator_y(c.y)) * self.scale) as f32,
        )
    }
    fn bounds(&self, padding: f64) -> Rect {
        let padding = padding * self.dpr;
        Rect::new(
            (
                self.left - padding / self.scale,
                latitude(self.top - (self.height as f64 + padding) / self.scale),
            ),
            (
                self.left + (self.width as f64 + padding) / self.scale,
                latitude(self.top + padding / self.scale),
            ),
        )
    }
    fn path(&self, b: &mut PathBuilder, line: &LineString, close: bool) {
        let Some(first) = line.0.first() else { return };
        let (x, y) = self.pixel(*first);
        b.move_to(x, y);
        for c in &line.0[1..] {
            let (x, y) = self.pixel(*c);
            b.line_to(x, y)
        }
        if close {
            b.close()
        }
    }
    fn polygon(&self, b: &mut PathBuilder, p: &Polygon) {
        self.path(b, p.exterior(), true);
        for hole in p.interiors() {
            self.path(b, hole, true)
        }
    }
    fn paint(&self, canvas: &mut Pixmap, symbol: Symbol, g: &Geometry) {
        let mut b = PathBuilder::new();
        match g {
            Geometry::Point(p) => {
                let (x, y) = self.pixel(p.0);
                b.push_circle(x, y, symbol.radius * self.dpr as f32)
            }
            Geometry::MultiPoint(mp) => {
                for p in mp {
                    let (x, y) = self.pixel(p.0);
                    b.push_circle(x, y, symbol.radius * self.dpr as f32)
                }
            }
            Geometry::LineString(l) => self.path(&mut b, l, false),
            Geometry::MultiLineString(m) => {
                for l in m {
                    self.path(&mut b, l, false)
                }
            }
            Geometry::Polygon(p) => self.polygon(&mut b, p),
            Geometry::MultiPolygon(m) => {
                for p in m {
                    self.polygon(&mut b, p)
                }
            }
            Geometry::GeometryCollection(c) => {
                for g in c {
                    self.paint(canvas, symbol, g)
                }
                return;
            }
            _ => return,
        }
        self.draw_path(
            &mut canvas.as_mut(),
            symbol,
            b,
            matches!(g, Geometry::MultiPoint(_)),
        );
    }
    fn draw_path(
        &self,
        canvas: &mut tiny_skia::PixmapMut,
        symbol: Symbol,
        b: PathBuilder,
        winding: bool,
    ) {
        let Some(path) = b.finish() else { return };
        let mut paint = Paint::default();
        let rgb = symbol.rgb;
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], symbol.alpha);
        if symbol.outline {
            canvas.stroke_path(
                &path,
                &paint,
                &Stroke {
                    width: symbol.width * self.dpr as f32,
                    line_join: tiny_skia::LineJoin::Round,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        } else {
            canvas.fill_path(
                &path,
                &paint,
                if winding {
                    FillRule::Winding
                } else {
                    FillRule::EvenOdd
                },
                Transform::identity(),
                None,
            );
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScaleTheme {
    min_zoom: f64,
    theme: ThemeSpec,
}
impl View {
    fn meters_per_pixel(&self) -> f64 {
        // Radius of the parallel on WGS 84 at the centre of the map.
        let phi = latitude(self.top - self.height as f64 / (2. * self.scale)).to_radians();
        let radius =
            6_378_137. * phi.cos() / (1. - 0.006_694_379_990_14 * phi.sin().powi(2)).sqrt();
        radius * std::f64::consts::PI / (180. * self.scale)
    }
}
impl MapRequest {
    fn visible<'a>(&'a self, db: &Database, zoom: f64) -> crate::Result<Vec<(&'a str, Detail)>> {
        if self.layers.is_empty() || self.layers.len() > db.len() {
            return Err(format!("需要 1–{} 个图层", db.len()));
        }
        if self
            .visibility
            .keys()
            .any(|name| !self.layers.contains(name))
        {
            return Err("visibility 的图层应包含在 layers 中".into());
        }
        let mut result = Vec::new();
        let mut seen = BTreeSet::new();
        for key in &self.layers {
            if !seen.insert(key) {
                return Err("图层重复".into());
            }
            if !db.contains_key(key) {
                return Err(format!("未知图层 {key}"));
            }
            let themed = self.theme.as_ref().is_some_and(|t| t.layer == *key);
            let mut detail = if themed { Detail::Full } else { self.detail };
            if let Some(range) = self.visibility.get(key) {
                let (min, max) = range.limits()?;
                if zoom < min - 1e-9 || zoom > max + 1e-9 {
                    continue;
                }
                detail = Detail::Full;
            }
            if basemap::visible(key, zoom, detail) {
                result.push((key.as_str(), detail));
            }
        }
        Ok(result)
    }
}

#[derive(PartialEq)]
enum Target {
    Tile,
    Overlay,
    Image,
    Print,
}

struct RenderedMap {
    text: String,
    canvas: Pixmap,
    view: View,
    selected_count: Option<usize>,
}

fn draw(
    db: &Database,
    args: &MapRequest,
    target: Target,
    theme: Option<&Theme>,
) -> Result<RenderedMap, String> {
    let tile = target == Target::Tile;
    let transparent = tile || target == Target::Overlay;
    let mut view = View::new(args)?;
    const BLEED: u32 = 8;
    if tile {
        view.left -= BLEED as f64 / view.scale;
        view.top += BLEED as f64 / view.scale;
        view.width += 2 * BLEED;
        view.height += 2 * BLEED;
    }
    let visible = args.visible(db, view.zoom())?;
    let theme = theme.filter(|t| visible.iter().any(|(key, _)| *key == t.legend.layer));
    let auto = labels::plan(db, args, &view, theme, &visible)?;
    let logical = view;
    if target == Target::Print {
        view = logical.print_resolution(args.dpi)?;
    }
    let mut canvas = Pixmap::new(view.width, view.height).ok_or("无法分配位图")?;
    if !transparent {
        let background = if args.layers.iter().any(|name| name == "analysis") {
            Color::from_rgba8(235, 239, 241, 255)
        } else {
            Color::from_rgba8(245, 244, 238, 255)
        };
        canvas.fill(background)
    }
    for &(key, detail) in &visible {
        let layer = &db[key];
        let themed = theme.is_some_and(|t| t.legend.layer == key);
        if !themed && matches!(key, "buildings" | "roads" | "places") {
            let muted =
                theme.is_some() || args.selection.as_ref().is_some_and(|s| s["layer"] == key);
            view.base_layer(&mut canvas, layer, key, detail, muted);
            continue;
        }
        let context = theme.is_some() && !themed;
        let theme = theme.filter(|t| t.legend.layer == key);
        let symbols = theme.filter(|t| t.uses_symbols());
        let bounds = view.bounds(if symbols.is_some() { 10. } else { 5. });
        for item in layer.candidates(Some(bounds)) {
            let mut symbol = layer_symbol(key, item);
            if context && key == "tracts" {
                view.paint(
                    &mut canvas,
                    Symbol {
                        outline: true,
                        rgb: [125, 147, 147],
                        alpha: 165,
                        width: 0.85,
                        ..symbol
                    },
                    &item.geometry,
                );
                continue;
            }
            if let Some(style) = symbols {
                if style.legend.dot_value.is_some()
                    && item
                        .feature
                        .property(&style.legend.field)
                        .and_then(|v| v.as_f64())
                        .is_none()
                {
                    symbol.rgb = style.color(item);
                    symbol.outline = false;
                    view.paint(&mut canvas, symbol, &item.geometry);
                }
                if matches!(
                    item.geometry,
                    Geometry::Polygon(_) | Geometry::MultiPolygon(_)
                ) {
                    symbol.rgb = [163, 178, 175];
                    symbol.outline = true;
                    view.paint(&mut canvas, symbol, &item.geometry);
                }
                continue;
            }
            if let Some(theme) = theme {
                symbol.rgb = theme.color(item);
                if key == "boundary" {
                    symbol.outline = false;
                }
                if key == "roads" {
                    symbol.width = 1.85;
                }
                if key == "places" {
                    symbol.radius = 3.3;
                    view.paint(
                        &mut canvas,
                        Symbol {
                            rgb: [255; 3],
                            radius: 4.4,
                            ..symbol
                        },
                        &item.geometry,
                    );
                }
            }
            view.paint(&mut canvas, symbol, &item.geometry);
            if matches!(key, "analysis" | "tracts") || (themed && key == "boundary") {
                let border = Symbol {
                    rgb: [255, 255, 255],
                    alpha: 210,
                    outline: true,
                    width: 0.95,
                    ..symbol
                };
                view.paint(&mut canvas, border, &item.geometry);
            }
        }
        if let Some(theme) = symbols {
            let mut symbols: Vec<_> = layer
                .candidates(Some(bounds))
                .filter_map(|item| {
                    let (geometry, radius) = theme.symbols(item)?;
                    Some((radius, theme.color(item), geometry))
                })
                .collect();
            // Place smaller circles on top so that overlapping marks remain legible.
            if theme.legend.dot_value.is_none() {
                symbols.sort_by(|a, b| b.0.total_cmp(&a.0));
            }
            for (radius, rgb, geometry) in symbols {
                let symbol = Symbol {
                    rgb,
                    outline: false,
                    alpha: 255,
                    width: 1.,
                    radius,
                };
                if theme.legend.dot_value.is_none() {
                    view.paint(
                        &mut canvas,
                        Symbol {
                            rgb: [57, 79, 87],
                            radius: radius + 0.8,
                            ..symbol
                        },
                        &geometry,
                    );
                }
                view.paint(&mut canvas, symbol, &geometry);
            }
        }
    }
    let mut selected_count = None;
    if let Some(query) = &args.selection {
        let selected = crate::toolbox::full_selection(db, query)?;
        selected_count = Some(selected.items.len());
        if let Some(region) = &selected.region {
            view.paint(
                &mut canvas,
                Symbol {
                    rgb: [43, 103, 180],
                    outline: false,
                    alpha: 40,
                    radius: 2.4,
                    width: 0.,
                },
                region,
            );
            view.paint(
                &mut canvas,
                Symbol {
                    rgb: [43, 103, 180],
                    outline: true,
                    alpha: 220,
                    radius: 2.4,
                    width: 2.,
                },
                region,
            );
        }
        let bounds = view.bounds(6.);
        use geo::{Geometry as G, Intersects};
        for item in selected.items {
            if !bounds.intersects(&item.bounds) {
                continue;
            }
            let line = matches!(item.geometry, G::LineString(_) | G::MultiLineString(_));
            let area = matches!(item.geometry, G::Polygon(_) | G::MultiPolygon(_));
            let ink = Symbol {
                rgb: [20, 79, 185],
                outline: line,
                alpha: if area { 84 } else { 255 },
                radius: 3.5,
                width: 2.5,
            };
            if !area {
                view.paint(
                    &mut canvas,
                    Symbol {
                        rgb: [255; 3],
                        radius: 4.75,
                        width: 4.,
                        ..ink
                    },
                    &item.geometry,
                );
            }
            view.paint(&mut canvas, ink, &item.geometry);
            if area {
                view.paint(
                    &mut canvas,
                    Symbol {
                        outline: true,
                        alpha: 255,
                        width: 2.,
                        ..ink
                    },
                    &item.geometry,
                );
            }
        }
    }
    let mut text = String::new();
    for label in auto {
        label.append(&mut text);
    }
    draw_graphics(&mut canvas, &view, &args.graphics, &mut text)?;
    if matches!(target, Target::Image | Target::Overlay) && !text.is_empty() {
        raster_text(&mut canvas, &view, &text)?;
    }
    let canvas = if tile {
        canvas
            .clone_rect(
                tiny_skia::IntRect::from_xywh(BLEED as i32, BLEED as i32, args.width, args.height)
                    .unwrap(),
            )
            .ok_or("瓦片裁剪失败")?
    } else {
        canvas
    };
    Ok(RenderedMap {
        text,
        canvas,
        view: logical,
        selected_count,
    })
}
fn encode_png(canvas: &Pixmap, transparent: bool) -> Result<Vec<u8>, String> {
    // Tiny-skia stores premultiplied pixels. An opaque map can go directly
    // to the encoder. Transparent XYZ tiles still need alpha demultiplication.
    if transparent {
        return canvas.encode_png().map_err(|e| e.to_string());
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, canvas.width(), canvas.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Up);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer
        .write_image_data(canvas.data())
        .map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(bytes)
}
fn resolve_theme(db: &Database, args: &MapRequest) -> Result<Option<Theme>, String> {
    let Some(mut spec) = args.theme.as_ref() else {
        if !args.scale_themes.is_empty() {
            return Err("scaleThemes 需要基础 theme".into());
        }
        return Ok(None);
    };
    if args.scale_themes.len() > 8 {
        return Err("最多设置 8 个比例尺切换点".into());
    }
    let zoom = View::new(args)?.zoom();
    let mut previous = 0.;
    for next in &args.scale_themes {
        if next.min_zoom <= previous || next.min_zoom > 24. || next.theme.layer != spec.layer {
            return Err("scaleThemes 需使用同一图层，minZoom 须在 (0,24] 内严格递增".into());
        }
        previous = next.min_zoom;
        if zoom >= next.min_zoom - 1e-9 {
            spec = &next.theme;
        }
    }
    spec.resolve(db, &args.layers).map(Some)
}

pub fn inspect(db: &Database, args: &MapRequest) -> crate::Result<serde_json::Value> {
    let db = &args.sources(db)?;
    inspect_frame(db, args)
}

fn inspect_frame(db: &Database, args: &MapRequest) -> crate::Result<serde_json::Value> {
    let view = View::new(args)?;
    let visible = args.visible(db, view.zoom())?;
    let theme =
        resolve_theme(db, args)?.filter(|t| visible.iter().any(|(key, _)| *key == t.legend.layer));
    let labels = labels::plan(db, args, &view, theme.as_ref(), &visible)?;
    if args.graphics.len() > 64 {
        return Err("一次最多处理 64 个标注".into());
    }
    for graphic in &args.graphics {
        graphic.mark()?;
    }
    let selected = args
        .selection
        .as_ref()
        .map(|q| crate::toolbox::full_selection(db, q).map(|s| s.items.len()))
        .transpose()?;
    let bounds = view.bounds(0.);
    Ok(serde_json::json!({
        "width":view.width, "height":view.height, "zoom":view.zoom(),
        "bbox":[bounds.min().x,bounds.min().y,bounds.max().x,bounds.max().y],
        "bboxCrs":"EPSG:4326", "projection":"EPSG:3857",
        "metersPerPixel":view.meters_per_pixel(),
        "visibleLayers":visible.iter().map(|(key,_)|key).collect::<Vec<_>>(),
        "labels":labels, "legend":theme.map(|t|t.legend), "selectedCount":selected
    }))
}
pub fn legend(db: &Database, args: &MapRequest) -> Result<Legend, String> {
    let db = &args.sources(db)?;
    Ok(resolve_theme(db, args)?
        .ok_or("生成专题图例需要 theme")?
        .legend)
}
pub enum Raster {
    Png,
    Jpeg,
}

pub fn image(db: &Database, args: &MapRequest) -> Result<Vec<u8>, String> {
    raster(db, args, Raster::Png)
}
/// Map-only exports use the same opaque canvas and extent as the PNG preview.
pub fn raster(db: &Database, args: &MapRequest, format: Raster) -> crate::Result<Vec<u8>> {
    use image::{codecs::jpeg::JpegEncoder, ExtendedColorType};
    let db = &args.sources(db)?;
    let theme = resolve_theme(db, args)?;
    let canvas = draw(db, args, Target::Image, theme.as_ref())?.canvas;
    let (w, h) = (canvas.width(), canvas.height());
    let mut buf = Vec::new();
    match format {
        Raster::Png => return encode_png(&canvas, false),
        Raster::Jpeg => {
            let rgb: Vec<u8> = canvas
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[r, g, b, _]| [r, g, b])
                .collect();
            JpegEncoder::new_with_quality(&mut buf, 94).encode(&rgb, w, h, ExtendedColorType::Rgb8)
        }
    }
    .map_err(|e| e.to_string())?;
    Ok(buf)
}
/// A transparent, georeferenced viewport for the interactive web map.
/// Use the same logical frame and classification as image() and inspect().
pub fn overlay(db: &Database, args: &MapRequest) -> crate::Result<Vec<u8>> {
    let db = &args.sources(db)?;
    let theme = resolve_theme(db, args)?;
    encode_png(
        &draw(db, args, Target::Overlay, theme.as_ref())?.canvas,
        true,
    )
}

pub fn tile(db: &Database, key: &str, z: u32, x: u32, y: u32) -> Result<Vec<u8>, String> {
    if z > 20 {
        return Err("瓦片级别应为 0–20".into());
    }
    let side = 1u32 << z;
    if x >= side || y >= side {
        return Err("瓦片编号越界".into());
    }
    let step = 360. / side as f64;
    let left = x as f64 * step - 180.;
    let top = 180. - y as f64 * step;
    let args = MapRequest {
        bbox: [
            left,
            latitude(top - step).max(-MAX_LAT),
            left + step,
            latitude(top).min(MAX_LAT),
        ],
        layers: vec![key.into()],
        detail: Detail::Full,
        visibility: BTreeMap::new(),
        width: 256,
        height: 256,
        title: String::new(),
        author: String::new(),
        subtitle: String::new(),
        coordinates: false,
        scale_unit: ScaleUnit::Metric,
        dpi: screen_dpi(),
        layout: Layout::Custom,
        selection: None,
        analysis: None,
        theme: None,
        labels: vec![],
        scale_themes: vec![],
        graphics: vec![],
    };
    encode_png(&draw(db, &args, Target::Tile, None)?.canvas, true)
}
fn xml(text: &str) -> String {
    text.chars()
        .filter(|&c| c >= ' ' || c == '\n')
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn font_options() -> svg2pdf::usvg::Options<'static> {
    use std::sync::{Arc, OnceLock};
    use svg2pdf::usvg;
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        Arc::new(fonts)
    });
    usvg::Options {
        fontdb: Arc::clone(fonts),
        font_family: "Noto Sans CJK SC".into(),
        ..Default::default()
    }
}

fn draw_graphics(
    canvas: &mut Pixmap,
    view: &View,
    graphics: &[Graphic],
    labels: &mut String,
) -> Result<(), String> {
    use std::fmt::Write as _;
    if graphics.len() > 64 {
        return Err("一次最多处理 64 个标注".into());
    }
    for graphic in graphics {
        let m = graphic.mark()?;
        let [r, g, b] = m.style.color;
        if let Some((label, p)) = m.text {
            let (px, py) = view.pixel(p.0);
            let x = px / view.dpr as f32;
            let y = py / view.dpr as f32;
            let baseline = y + 0.35 * m.style.size;
            write!(
                labels,
                r#"<text x="{x}" y="{baseline}" text-anchor="middle" transform="rotate({} {x} {y})" font-size="{}" fill="rgb({r},{g},{b})" stroke="white" stroke-width="2.4" paint-order="stroke fill" stroke-linejoin="round">{}</text>"#,
                m.style.angle,
                m.style.size,
                xml(label)
            )
            .unwrap();
            continue;
        }
        marks::paint(canvas, view, &m);
    }
    Ok(())
}
fn raster_text(canvas: &mut Pixmap, view: &View, labels: &str) -> Result<(), String> {
    let markup = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" font-family="Noto Sans CJK SC, sans-serif">{labels}</svg>"#,
        view.width, view.height
    );
    let opts = font_options();
    let tree = svg2pdf::usvg::Tree::from_str(&markup, &opts).map_err(|e| e.to_string())?;
    resvg::render(&tree, Transform::identity(), &mut canvas.as_mut());
    Ok(())
}
pub fn pdf(db: &Database, args: &MapRequest) -> Result<Vec<u8>, String> {
    print::compose(db, args, paper::Output::pdf())
}
