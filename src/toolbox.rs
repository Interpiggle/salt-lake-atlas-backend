use crate::{
    catalog::{encloses, Database, Item, Layer, LAYERS},
    rows::{project_feature, Rows},
    spatial::{buffer_geometry, measure, path_buffer, polygon},
    statistics::{Distribution, Method},
    Result,
};
use geo::{BoundingRect, GeodesicArea, Geometry, Intersects, Rect};
use geojson::{Feature, Geometry as JsonGeometry};
use geos::Geom;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

fn validate_request(args: &Value) -> Result<()> {
    let object = args.as_object().ok_or("请求应为 JSON 对象")?;
    for (key, value) in object {
        let valid = match key.as_str() {
            "relation" | "field" | "groupBy" | "method" | "layer" | "q" | "category"
            | "operation" => value.is_string(),
            "classes" | "limit" | "offset" | "sampleCount" => value.is_u64(),
            "meters" => value.is_number(),
            "closed" | "returnGeometry" | "contains" => value.is_boolean(),
            "bbox" | "center" | "vertices" | "polygon" | "layers" | "fields" | "searchFields"
            | "distances" | "ids" => value.is_array(),
            "range" | "source" | "orderBy" => value.is_object(),
            _ => return Err(format!("未知参数 {key}")),
        };
        if !valid {
            return Err(format!("参数 {key} 类型无效"));
        }
    }
    let operation = args["operation"].as_str().unwrap_or("query");
    if ![
        "query",
        "measure",
        "identify",
        "find",
        "statistics",
        "nearest",
        "geometry",
        "buffers",
    ]
    .contains(&operation)
    {
        return Err("未知操作".into());
    }
    if object.contains_key("distances") && operation != "buffers" {
        return Err("distances 仅用于多距离缓冲区".into());
    }
    if operation == "nearest" {
        if !object.contains_key("center")
            || object.contains_key("orderBy")
            || object.contains_key("relation")
        {
            return Err("nearest 需要 center，按实际距离排序，不接受 orderBy 或 relation".into());
        }
        if args["meters"]
            .as_f64()
            .is_some_and(|m| !(1.0..=50000.0).contains(&m))
        {
            return Err("最近邻搜索距离应为 1–50,000 米".into());
        }
    }
    if ["vertices", "center", "bbox", "polygon", "source"]
        .iter()
        .filter(|k| object.contains_key(**k))
        .count()
        > 1
    {
        return Err("只能指定一个空间范围".into());
    }
    if operation != "statistics"
        && ["field", "method", "classes", "groupBy"]
            .iter()
            .any(|k| object.contains_key(*k))
    {
        return Err("分级参数仅用于 statistics".into());
    }
    if operation == "statistics"
        && ["limit", "offset", "fields", "returnGeometry", "orderBy"]
            .iter()
            .any(|k| object.contains_key(*k))
    {
        return Err("统计基于完整查询范围，不接受分页参数".into());
    }
    if let Some(rel) = args["relation"].as_str() {
        if !["intersects", "covered_by"].contains(&rel) {
            return Err("relation 应为 intersects 或 covered_by".into());
        }
        if !["vertices", "center", "bbox", "polygon", "source"]
            .iter()
            .any(|k| object.contains_key(*k))
        {
            return Err("空间关系需要查询范围".into());
        }
    }
    if object.contains_key("closed") && !object.contains_key("vertices") {
        return Err("closed 需要 vertices".into());
    }
    if object.contains_key("meters")
        && !(object.contains_key("vertices")
            || object.contains_key("center")
            || object.contains_key("source"))
    {
        return Err("缓冲距离需要中心点或路径".into());
    }
    if object.contains_key("layers") && !matches!(operation, "find" | "identify") {
        return Err("layers 仅用于跨图层搜索或识别".into());
    }
    if object.contains_key("ids") && matches!(operation, "find" | "identify") {
        return Err("ids 仅用于单图层".into());
    }
    if (object.contains_key("searchFields") || object.contains_key("contains"))
        && args["q"].as_str().unwrap_or("").trim().is_empty()
    {
        return Err("searchFields 或 contains 需要关键词 q".into());
    }
    if object.contains_key("sampleCount") && (operation != "measure" || args["closed"] == true) {
        return Err("sampleCount 仅用于未闭合折线的测量".into());
    }
    if operation == "measure"
        && object
            .keys()
            .any(|k| !["vertices", "operation", "closed", "sampleCount"].contains(&k.as_str()))
    {
        return Err("测量只接受 vertices、closed 与 sampleCount".into());
    }
    Ok(())
}
fn query_layers(db: &Database, args: &Value) -> Result<Value> {
    let identify = args["operation"] == "identify";
    if !identify && args["q"].as_str().unwrap_or("").trim().is_empty() {
        return Err("跨图层搜索需要关键词 q".into());
    }
    if identify && args["center"].is_null() && args["polygon"].is_null() && args["bbox"].is_null() {
        return Err("跨图层识别需要中心点、矩形或多边形".into());
    }
    if !args["layer"].is_null() {
        return Err("跨图层识别使用 layers".into());
    }
    let names: Vec<&str> = match args["layers"].as_array() {
        None => LAYERS.to_vec(),
        Some(v) => v
            .iter()
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| "layers 必须是图层名数组".to_string())
            })
            .collect::<Result<_>>()?,
    };
    if names.is_empty() || names.len() > LAYERS.len() {
        return Err("layers 数量无效".into());
    }
    let mut input = args.clone();
    let obj = input.as_object_mut().unwrap();
    obj.remove("layers");
    obj.remove("operation");
    if identify && obj.contains_key("center") {
        obj.entry("meters").or_insert(json!(10));
    }
    obj.entry("limit").or_insert(json!(10));
    let mut layers = BTreeMap::new();
    let mut total = 0;
    for name in names {
        if layers.contains_key(name) {
            return Err("图层重复".into());
        }
        input["layer"] = json!(name);
        let mut result = json!(run_query(db, &input)?);
        total += result["total"].as_u64().unwrap_or(0);
        result.as_object_mut().unwrap().remove("region");
        layers.insert(name, result);
    }
    Ok(json!({"total":total,"layers":layers}))
}
pub(crate) fn with_sources<T>(
    db: &Database,
    args: &Value,
    handle: impl FnOnce(&Database, &Value) -> Result<T>,
) -> Result<T> {
    if let Some(analysis) = args.get("analysis") {
        let mut input = args.clone();
        input.as_object_mut().unwrap().remove("analysis");
        if input.get("layer").is_some_and(|l| l != "analysis")
            || input
                .get("operation")
                .is_some_and(|op| op != "query" && op != "statistics" && op != "nearest")
        {
            return Err("analysis 适用于派生图层的单层查询或统计".into());
        }
        input["layer"] = json!("analysis");
        validate_request(&input)?;
        let spec = serde_json::from_value(analysis.clone()).map_err(|e| e.to_string())?;
        return handle(&crate::analysis::extend(db, &spec)?, &input);
    }
    validate_request(args)?;
    handle(db, args)
}

// HTTP can write the original features straight to the output buffer. The
// in-process API serializes this same response to Value for callers that edit it.
#[derive(Serialize)]
#[serde(untagged)]
enum Response<'a> {
    Other(Value),
    Page {
        #[serde(rename = "type")]
        kind: &'static str,
        features: Rows<'a>,
        total: usize,
        categories: BTreeMap<&'a str, usize>,
        region: Option<JsonGeometry>,
    },
}

// One feature for each cumulative extent. A count refers to the entire
// buffer, not the ring between the current and previous distances.
fn buffer_series(db: &Database, args: &Value) -> Result<Value> {
    let mut spec = args.clone();
    let obj = spec.as_object_mut().unwrap();
    let mut distances: Vec<f64> =
        serde_json::from_value(obj.remove("distances").ok_or("请选择至少两个缓冲距离")?)
            .map_err(|_| "缓冲距离需要数字数组")?;
    obj.remove("operation");
    if !(2..=8).contains(&distances.len()) || distances.iter().any(|n| !(1.0..=50000.).contains(n))
    {
        return Err("请输入 2–8 个缓冲距离，每个为 1–50,000 米".into());
    }
    distances.sort_by(f64::total_cmp);
    if distances.windows(2).any(|w| w[0] == w[1]) {
        return Err("缓冲距离不能重复".into());
    }
    if !["center", "vertices", "source"]
        .iter()
        .any(|k| obj.contains_key(*k))
        || obj.keys().any(|k| {
            !matches!(
                k.as_str(),
                "center"
                    | "vertices"
                    | "source"
                    | "closed"
                    | "layer"
                    | "q"
                    | "category"
                    | "range"
                    | "ids"
                    | "relation"
                    | "searchFields"
                    | "contains"
            )
        })
    {
        return Err("多距离缓冲需要一个点、线、面或来源要素和可选筛选条件".into());
    }
    let layer = args["layer"].as_str().unwrap_or("places");
    let rows = db.get(layer).ok_or("未知图层")?;
    let mut features = Vec::new();
    for meters in distances {
        spec["meters"] = json!(meters);
        let result = select(db, rows, &spec)?;
        let region = result.region.ok_or("缓冲区为空")?;
        features.push(json!({"type":"Feature","geometry":JsonGeometry::from(&region),
            "properties":{"meters":meters,"layer":layer,"total":result.items.len(),"AREA_M2":crate::spatial::area(&region)}}));
    }
    Ok(json!({"type":"FeatureCollection","features":features}))
}

fn dispatch<'a>(db: &'a Database, args: &'a Value) -> Result<Response<'a>> {
    match args["operation"].as_str() {
        Some("measure") => measure(args).map(Response::Other),
        Some("buffers") => buffer_series(db, args).map(Response::Other),
        Some("geometry") => Ok(Response::Other(json!(region_feature(db, args)?))),
        Some("identify" | "find") => query_layers(db, args).map(Response::Other),
        _ => run_query(db, args),
    }
}
pub fn query(db: &Database, args: &Value) -> Result<Value> {
    with_sources(db, args, |db, args| Ok(json!(dispatch(db, args)?)))
}
pub fn query_bytes(db: &Database, args: &Value) -> Result<Vec<u8>> {
    with_sources(db, args, |db, args| {
        serde_json::to_vec(&dispatch(db, args)?).map_err(|e| e.to_string())
    })
}
struct NumericRange<'a> {
    field: &'a str,
    min: f64,
    max: f64,
}
impl<'a> NumericRange<'a> {
    fn parse(value: &'a Value, layer: &Layer) -> Result<Self> {
        let obj = value.as_object().ok_or("range 需要对象")?;
        if obj
            .keys()
            .any(|k| !["field", "min", "max"].contains(&k.as_str()))
        {
            return Err("未知范围参数".into());
        }
        let field = value["field"].as_str().ok_or("range 需要字段名")?;
        if !layer.is_numeric(field) {
            return Err(format!("字段 {field} 不是数值字段"));
        }
        if !obj.contains_key("min") && !obj.contains_key("max") {
            return Err("范围需要至少一个端点".into());
        }
        let bound = |key: &str, default: f64| -> Result<f64> {
            match obj.get(key) {
                None => Ok(default),
                Some(v) => v.as_f64().ok_or_else(|| format!("{key} 需要数字")),
            }
        };
        let min = bound("min", f64::NEG_INFINITY)?;
        let max = bound("max", f64::INFINITY)?;
        if min > max {
            return Err("范围下限超过上限".into());
        }
        Ok(Self { field, min, max })
    }
    fn matches(&self, feature: &Feature) -> bool {
        feature
            .property(self.field)
            .and_then(Value::as_f64)
            .is_some_and(|v| v >= self.min && v <= self.max)
    }
}
pub(crate) struct Selection<'a> {
    pub items: Vec<&'a crate::catalog::Item>,
    pub region: Option<Geometry>,
}
pub(crate) fn full_selection<'a>(db: &'a Database, args: &Value) -> Result<Selection<'a>> {
    full_selection_in(db, args, None)
}

pub(crate) fn full_selection_in<'a>(
    db: &'a Database,
    args: &Value,
    window: Option<Rect>,
) -> Result<Selection<'a>> {
    validate_request(args)?;
    if args["operation"].as_str().is_some_and(|op| op != "query")
        || args.get("limit").is_some()
        || args.get("offset").is_some()
        || args.get("fields").is_some()
        || args.get("returnGeometry").is_some()
        || args.get("orderBy").is_some()
    {
        return Err("完整筛选条件不接受其他操作、排序、分页或输出参数".into());
    }
    let layer = db
        .get(args["layer"].as_str().unwrap_or("places"))
        .ok_or("未知图层")?;
    select_in(db, layer, args, window)
}
fn query_region(db: &Database, args: &Value) -> Result<Option<Geometry>> {
    let region = if let Some(source) = args["source"].as_object() {
        if source.len() != 2 {
            return Err("source 需要 layer 与 id".into());
        }
        let layer = source
            .get("layer")
            .and_then(Value::as_str)
            .and_then(|k| db.get(k))
            .ok_or("来源图层不存在")?;
        let id = source
            .get("id")
            .and_then(Value::as_u64)
            .ok_or("来源要素 id 需要整数")?;
        let item = layer.get_item(id).ok_or("来源要素不存在")?;
        Some(if args["meters"].is_null() {
            item.geometry.clone()
        } else if let Geometry::Point(p) = item.geometry {
            polygon(&json!({"center":[p.x(),p.y()],"meters":args["meters"]}))?
                .ok_or("点缓冲失败")?
        } else {
            buffer_geometry(&item.geometry, args)?
        })
    } else if !args["vertices"].is_null() {
        Some(path_buffer(args)?)
    } else {
        polygon(args)?
    };
    Ok(region)
}

/// A user-defined area can be measured on its own or used as one analysis zone.
pub(crate) fn region_feature(db: &Database, args: &Value) -> Result<Feature> {
    validate_request(args)?;
    if args.get("operation").is_some_and(|op| op != "geometry")
        || args.as_object().unwrap().keys().any(|key| {
            !matches!(
                key.as_str(),
                "bbox"
                    | "polygon"
                    | "vertices"
                    | "closed"
                    | "center"
                    | "source"
                    | "meters"
                    | "operation"
            )
        })
    {
        return Err("几何请求只接受一组范围和可选缓冲参数".into());
    }
    let shape = if args.get("vertices").is_some() && args.get("meters").is_none() {
        crate::spatial::path_geometry(args)?
    } else {
        query_region(db, args)?.ok_or("需要一个空间范围")?
    };
    let bounds = shape.bounding_rect().ok_or("范围为空")?;
    let mut feature = Feature {
        geometry: Some(JsonGeometry::from(&shape)),
        bbox: Some(vec![
            bounds.min().x,
            bounds.min().y,
            bounds.max().x,
            bounds.max().y,
        ]),
        ..Default::default()
    };
    feature.set_property("id", 1);
    feature.set_property("name", "自定义范围");
    feature.set_property("category", "自定义范围");
    match shape {
        Geometry::Polygon(_) | Geometry::MultiPolygon(_) => {
            feature.set_property("AREA_M2", crate::spatial::area(&shape));
            feature.set_property("PERIMETER_M", shape.geodesic_perimeter());
        }
        Geometry::LineString(_) | Geometry::MultiLineString(_) => {
            feature.set_property("LENGTH_M", crate::spatial::line_meters(&shape));
        }
        _ => {}
    }
    Ok(feature)
}

pub(crate) fn select<'a>(db: &Database, rows: &'a Layer, args: &Value) -> Result<Selection<'a>> {
    select_in(db, rows, args, None)
}

// The additional envelope only reduces candidates. It never substitutes for
// the user's precise polygon, buffer, attribute filters or covered_by predicate.
fn select_in<'a>(
    db: &Database,
    rows: &'a Layer,
    args: &Value,
    clip: Option<Rect>,
) -> Result<Selection<'a>> {
    let region = query_region(db, args)?;
    let bounds = region.as_ref().and_then(|g| g.bounding_rect());
    let range = args
        .get("range")
        .map(|value| NumericRange::parse(value, rows))
        .transpose()?;
    let term = args["q"].as_str().unwrap_or("").trim().to_lowercase();
    let substring = args["contains"].as_bool().unwrap_or(true);
    let mut search_fields = Vec::new();
    if let Some(fields) = args["searchFields"].as_array() {
        if fields.is_empty() {
            return Err("searchFields 不能为空".into());
        }
        for field in fields {
            let name = field.as_str().ok_or("searchFields 应为文本字段名数组")?;
            if !rows.describe()["fields"][name]
                .as_array()
                .is_some_and(|types| types.iter().any(|kind| kind == "string"))
            {
                return Err(format!("搜索字段 {name} 不存在或不是文本字段"));
            }
            search_fields.push(name);
        }
    } else if !substring {
        search_fields.extend(["name", "category", "ugrc_addr", "GEOID"]);
    }
    let matches_text = |item: &crate::catalog::Item| {
        if search_fields.is_empty() {
            return item.search.contains(&term);
        }
        search_fields
            .iter()
            .filter_map(|name| item.feature.property(*name)?.as_str())
            .any(|v| {
                let v = v.to_lowercase();
                if substring {
                    v.contains(&term)
                } else {
                    v == term
                }
            })
    };
    let covered = args["relation"] == "covered_by";
    // A rectangular window covers exactly the features whose envelopes it
    // contains. Arbitrary polygons (especially holes) must not use this shortcut.
    let window = bounds.filter(|_| args.get("bbox").is_some());
    let category = args["category"].as_str().filter(|c| !c.is_empty());
    let whole = region.is_none() || window.is_some_and(|r| rows.inside(r));
    if whole
        && range.is_none()
        && term.is_empty()
        && category.is_none()
        && args.get("ids").is_none()
    {
        return Ok(Selection {
            items: rows.candidates(clip).collect(),
            region,
        });
    }
    // Prepare the fixed selection geometry once; a full-city predicate may test 78k buildings.
    let geos_region = region
        .as_ref()
        .map(geos::Geometry::try_from)
        .transpose()
        .map_err(|e| e.to_string())?;
    let prepared = geos_region
        .as_ref()
        .map(|g| g.to_prepared_geom())
        .transpose()
        .map_err(|e| e.to_string())?;
    let candidates: Box<dyn Iterator<Item = &Item>> = match args["ids"].as_array() {
        Some(ids) => {
            let ids = ids
                .iter()
                .map(|id| id.as_u64().ok_or("ids 必须为非负整数数组"))
                .collect::<std::result::Result<BTreeSet<_>, _>>()?;
            Box::new(ids.into_iter().filter_map(|id| rows.get_item(id)))
        }
        None => rows.candidates(bounds.or(clip)),
    };
    let mut items = Vec::new();
    for item in candidates {
        if clip.is_some_and(|r| !r.intersects(&item.bounds)) {
            continue;
        }
        if range.as_ref().is_some_and(|r| !r.matches(&item.feature)) {
            continue;
        }
        if category
            .is_some_and(|c| item.feature.property("category").and_then(Value::as_str) != Some(c))
            || (!term.is_empty() && !matches_text(item))
        {
            continue;
        }
        if let Some(window) = window {
            if encloses(window, item.bounds) {
                items.push(item);
                continue;
            }
            if covered {
                continue;
            }
        }
        if let Some(g) = &prepared {
            let hit = if let Geometry::Point(p) = item.geometry {
                // For a single point, covers and intersects both include the boundary.
                g.intersects_xy(p.x(), p.y())
            } else {
                let candidate =
                    geos::Geometry::try_from(&item.geometry).map_err(|e| e.to_string())?;
                if covered {
                    g.covers(&candidate)
                } else {
                    g.intersects(&candidate)
                }
            }
            .map_err(|e| e.to_string())?;
            if !hit {
                continue;
            }
        }
        items.push(item);
    }
    Ok(Selection { items, region })
}

pub(crate) fn order_items(layer: &Layer, items: &mut [&Item], order: &Value) -> Result<()> {
    let order = order.as_object().ok_or("orderBy 需要对象")?;
    if order.keys().any(|key| key != "field" && key != "direction") {
        return Err("orderBy 只接受 field 和 direction".into());
    }
    let field = order
        .get("field")
        .and_then(Value::as_str)
        .ok_or("orderBy 需要 field")?;
    let kinds = layer.describe()["fields"][field]
        .as_array()
        .ok_or("排序字段不存在")?;
    let numeric = layer.is_numeric(field);
    if !kinds.iter().all(|v| {
        v == "null"
            || if numeric {
                v == "number"
            } else {
                v == "string"
            }
    }) {
        return Err("排序需要统一的数值或文本字段".into());
    }
    let reverse = match order.get("direction") {
        None => false,
        Some(v) if v == "asc" => false,
        Some(v) if v == "desc" => true,
        _ => return Err("direction 应为 asc 或 desc".into()),
    };
    // Selection is already in ID order. Stable sorting gives a deterministic tie-breaker.
    items.sort_by(|left, right| {
        let a = left.feature.property(field).unwrap_or(&Value::Null);
        let b = right.feature.property(field).unwrap_or(&Value::Null);
        if a.is_null() || b.is_null() {
            return a.is_null().cmp(&b.is_null());
        }
        let by_field = if numeric {
            a.as_f64()
                .partial_cmp(&b.as_f64())
                .unwrap_or(Ordering::Equal)
        } else {
            a.as_str().cmp(&b.as_str())
        };
        if reverse {
            by_field.reverse()
        } else {
            by_field
        }
    });
    Ok(())
}

pub(crate) fn output_fields<'a>(rows: &Layer, args: &'a Value) -> Result<Option<Vec<&'a str>>> {
    args["fields"]
        .as_array()
        .map(|v| -> Result<Vec<&str>> {
            let mut result = vec!["id"];
            for f in v {
                let name = f.as_str().ok_or("fields 必须为字段名数组")?;
                if rows.describe()["fields"].get(name).is_none() {
                    return Err(format!("字段不存在：{name}"));
                }
                if !result.contains(&name) {
                    result.push(name)
                }
            }
            Ok(result)
        })
        .transpose()
}

fn categories<'a>(items: impl Iterator<Item = &'a Item>) -> BTreeMap<&'a str, usize> {
    let mut counts = BTreeMap::new();
    for item in items {
        let key = item
            .feature
            .property("category")
            .and_then(Value::as_str)
            .unwrap_or("其他");
        *counts.entry(key).or_default() += 1;
    }
    counts
}

fn nearest_query(
    db: &Database,
    rows: &Layer,
    args: &Value,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let fields = output_fields(rows, args)?;
    let geometry = args["returnGeometry"].as_bool().unwrap_or(true);
    let center = crate::spatial::point(&args["center"])?;
    let cap = args["meters"].as_f64();
    // Rank against the meter distance rather than the vertices of a rendered circle.
    let mut filter = args.clone();
    let obj = filter.as_object_mut().unwrap();
    obj.remove("center");
    obj.remove("meters");
    let all = cap.is_none()
        && ["category", "ids", "q", "range"]
            .iter()
            .all(|key| args.get(*key).is_none());
    let wanted = if limit == 0 || offset >= rows.len() {
        0
    } else {
        offset.saturating_add(limit)
    };
    let (ranked, total, counts) = if all {
        (
            crate::nearest::indexed(rows, center, wanted)?,
            rows.len(),
            rows.category_counts(),
        )
    } else {
        let clip = cap.and_then(|m| crate::spatial::expanded(Rect::new(center, center), m));
        let selected = select_in(db, rows, &filter, clip)?;
        let wanted = if offset >= selected.items.len() {
            0
        } else {
            wanted
        };
        let (ranked, population) = crate::nearest::rank(selected.items, center, cap, wanted)?;
        (ranked, population.len(), categories(population.into_iter()))
    };
    let hits: Vec<_> = ranked
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|hit| {
            let mut feature = json!(project_feature(hit.item, fields.as_deref(), geometry));
            let near = hit.location;
            feature["distanceMeters"] = json!(near.meters);
            feature["nearestPoint"] = json!([near.point.x(), near.point.y()]);
            feature
        })
        .collect();
    Ok(
        json!({"type":"FeatureCollection","features":hits,"total":total,"categories":counts,"region":null}),
    )
}

fn run_query<'a>(db: &'a Database, args: &'a Value) -> Result<Response<'a>> {
    let rows = db
        .get(args["layer"].as_str().unwrap_or("places"))
        .ok_or("未知图层")?;
    let nearest = args["operation"] == "nearest";
    let default_limit = if nearest { 5 } else { 100 };
    let limit = args["limit"].as_u64().unwrap_or(default_limit).min(12000) as usize;
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    if nearest {
        return nearest_query(db, rows, args, offset, limit).map(Response::Other);
    }
    let stats = if args["operation"] == "statistics" {
        let field = args["field"].as_str().ok_or("统计需要 field")?;
        if !rows.is_numeric(field) {
            return Err(format!("字段 {field} 不是数值字段"));
        }
        let k = args["classes"].as_u64().unwrap_or(5);
        if !(1..=9).contains(&k) {
            return Err("分级数应为 1–9".into());
        }
        let method = match args["method"].as_str().unwrap_or("equal_interval") {
            "equal_interval" => Method::EqualInterval,
            "quantile" => Method::Quantile,
            "jenks" => Method::Jenks,
            _ => return Err("分级方法应为 equal_interval、quantile 或 jenks".into()),
        };
        Some((field, k as usize, method))
    } else {
        None
    };
    let fields = output_fields(rows, args)?;
    let geometry = args["returnGeometry"].as_bool().unwrap_or(true);
    let Selection { mut items, region } = select(db, rows, args)?;
    let total = items.len();
    let counts = if total == rows.len() {
        rows.category_counts()
    } else {
        categories(items.iter().copied())
    };
    if let Some((field, k, method)) = stats {
        let values: Vec<_> = items
            .iter()
            .filter_map(|item| item.feature.property(field)?.as_f64())
            .collect();
        let missing = total - values.len();
        let dist = Distribution::from_values(values, k, method);
        let mut result = json!({"field":field,"total":total,"categories":counts,"statistics":dist.json(missing)});
        if let Some(group_by) = args["groupBy"].as_str() {
            if rows.describe()["fields"].get(group_by).is_none() {
                return Err(format!("分组字段不存在：{group_by}"));
            }
            let mut groups = BTreeMap::<String, (Value, usize, Vec<f64>)>::new();
            for item in &items {
                let key = item.feature.property(group_by).unwrap_or(&Value::Null);
                let row = groups
                    .entry(key.to_string())
                    .or_insert_with(|| (key.clone(), 0, vec![]));
                row.1 += 1;
                if let Some(value) = item.feature.property(field).and_then(Value::as_f64) {
                    row.2.push(value);
                }
            }
            result["groupBy"] = json!(group_by);
            result["groups"] = Value::Array(
                groups
                    .into_values()
                    .map(|(value, total, values)| {
                        let missing = total - values.len();
                        let stats = Distribution::from_values(values, k, method);
                        json!({"value":value,"total":total,"statistics":stats.json(missing)})
                    })
                    .collect(),
            );
        }
        return Ok(Response::Other(result));
    }
    if let Some(order) = args.get("orderBy") {
        order_items(rows, &mut items, order)?;
    }
    let features = Rows {
        items: items.into_iter().skip(offset).take(limit).collect(),
        fields,
        geometry,
    };
    Ok(Response::Page {
        kind: "FeatureCollection",
        features,
        total,
        categories: counts,
        region: region.as_ref().map(JsonGeometry::from),
    })
}
