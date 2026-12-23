//! Spatial joins and overlay. Derived rows belong to one request and retain the zone IDs.
use crate::{
    catalog::{encloses, Item},
    spatial::{area, buffer_shape, line_meters},
    toolbox::{full_selection, full_selection_in, region_feature},
    Database, Layer, Result,
};
use geo::{Geometry, MultiPolygon, Polygon, Rect};
use geos::{Geom, Geometry as Shape};
use rayon::prelude::*;
use rstar::{RTree, RTreeObject, AABB};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Metric {
    Count,
    Length,
    Coverage,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OutputGeometry {
    #[default]
    Zones,
    Covered,
    Uncovered,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Analysis {
    zones: Value,
    targets: Value,
    metric: Metric,
    buffer_meters: Option<f64>,
    value_field: Option<String>,
    #[serde(default)]
    geometry: OutputGeometry,
}

fn source_layer<'a>(db: &'a Database, filter: &Value) -> Result<&'a Layer> {
    let name = filter["layer"]
        .as_str()
        .ok_or("zones 和 targets 均需指定 layer")?;
    db.get(name).ok_or_else(|| format!("未知图层 {name}"))
}

fn has_types(layer: &Layer, allowed: &[&str]) -> bool {
    layer.describe()["geometryTypes"]
        .as_array()
        .is_some_and(|types| {
            types
                .iter()
                .all(|kind| kind.as_str().is_some_and(|name| allowed.contains(&name)))
        })
}

impl Analysis {
    fn validate(&self, zones: &Layer, targets: &Layer) -> Result<()> {
        const POLYGONS: &[&str] = &["Polygon", "MultiPolygon"];
        if !has_types(zones, POLYGONS) {
            return Err("分区必须使用面图层".into());
        }
        if self.metric != Metric::Coverage
            && (self.buffer_meters.is_some() || self.geometry != OutputGeometry::Zones)
        {
            return Err("仅 coverage 支持 bufferMeters 和覆盖范围几何".into());
        }
        if self.metric == Metric::Length && !has_types(targets, &["LineString", "MultiLineString"])
        {
            return Err("length 需要线状目标图层".into());
        }
        if self.metric == Metric::Coverage
            && self.buffer_meters.is_none()
            && !has_types(targets, POLYGONS)
        {
            return Err("点、线图层计算覆盖率时需要 bufferMeters".into());
        }
        if self
            .buffer_meters
            .is_some_and(|m| !(1.0..=50_000.0).contains(&m))
        {
            return Err("bufferMeters 应为 1–50,000 米".into());
        }
        if let Some(field) = &self.value_field {
            if !targets.is_numeric(field) {
                return Err(format!("目标字段 {field} 需要数值类型"));
            }
        }
        Ok(())
    }

    fn fields(&self) -> Vec<&'static str> {
        let mut fields = vec!["ZONE_M2", "MATCH_COUNT", "COUNT_KM2"];
        match self.metric {
            Metric::Count => {}
            Metric::Length => fields.extend(["LENGTH_M", "KM_KM2"]),
            Metric::Coverage => fields.extend(["COVER_M2", "GAP_M2", "COVER_PCT"]),
        }
        if self.value_field.is_some() {
            fields.extend([
                "VALUE_N",
                "VALUE_MISSING",
                "VALUE_SUM",
                "VALUE_MEAN",
                "VALUE_MIN",
                "VALUE_MAX",
            ]);
        }
        fields
    }
}

type OverlayResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Target<'a> {
    row: &'a Item,
    shape: Shape,
    bounds: AABB<[f64; 2]>,
}

impl RTreeObject for Target<'_> {
    type Envelope = AABB<[f64; 2]>;
    fn envelope(&self) -> Self::Envelope {
        self.bounds
    }
}

fn extent(g: &Shape) -> geos::GResult<AABB<[f64; 2]>> {
    Ok(AABB::from_corners(
        [g.get_x_min()?, g.get_y_min()?],
        [g.get_x_max()?, g.get_y_max()?],
    ))
}

impl<'a> Target<'a> {
    fn new(row: &'a Item, buffer: Option<f64>) -> OverlayResult<Self> {
        let shape = if let Some(meters) = buffer {
            buffer_shape(&row.geometry, meters)?
        } else {
            Shape::try_from(&row.geometry)?
        };
        Ok(Self {
            row,
            bounds: extent(&shape)?,
            shape,
        })
    }
}

fn collect_polygons(g: Geometry, parts: &mut Vec<Polygon>) {
    match g {
        Geometry::Polygon(p) => parts.push(p),
        Geometry::MultiPolygon(m) => parts.extend(m.0),
        Geometry::GeometryCollection(collection) => {
            for child in collection {
                collect_polygons(child, parts);
            }
        }
        _ => {}
    }
}

// Polygon intersections can also contain points and lines along shared edges.
fn polygon_parts(shape: &Shape) -> OverlayResult<MultiPolygon> {
    let mut parts = Vec::new();
    if !shape.is_empty()? && shape.area()? > 0. {
        collect_polygons(Geometry::try_from(shape)?, &mut parts);
    }
    Ok(MultiPolygon(parts))
}

fn write_summary(feature: &mut geojson::Feature, values: &[f64], total: usize) {
    let sum = values.iter().fold(0., |sum, v| sum + v);
    let mean = if values.is_empty() {
        None
    } else {
        Some(sum / values.len() as f64)
    };
    feature.set_property("VALUE_N", values.len());
    feature.set_property("VALUE_MISSING", total - values.len());
    feature.set_property("VALUE_SUM", sum);
    feature.set_property("VALUE_MEAN", mean);
    feature.set_property("VALUE_MIN", values.iter().copied().reduce(f64::min));
    feature.set_property("VALUE_MAX", values.iter().copied().reduce(f64::max));
}

enum TargetIndex<'a> {
    // Unfiltered sources already have an R-tree. Build GEOS objects only for
    // candidates in this zone, and let each worker own its scratch geometry.
    Source(&'a Layer),
    Derived(RTree<Target<'a>>),
}

impl TargetIndex<'_> {
    fn candidates(&self, bounds: Rect) -> Box<dyn Iterator<Item = (&Item, Option<&Shape>)> + '_> {
        match self {
            Self::Source(layer) => Box::new(layer.overlapping(bounds).map(|row| (row, None))),
            Self::Derived(tree) => Box::new(
                tree.locate_in_envelope_intersecting(&AABB::from_corners(
                    bounds.min().into(),
                    bounds.max().into(),
                ))
                .map(|hit| (hit.row, Some(&hit.shape))),
            ),
        }
    }
}

fn overlay(zone: &Item, targets: &TargetIndex, spec: &Analysis) -> OverlayResult<Option<Item>> {
    let zone_area = zone.area_m2();
    if zone_area <= 0. {
        return Err("分区面积必须大于零".into());
    }
    let zone_shape = Shape::try_from(&zone.geometry)?;
    let prepared = zone_shape.to_prepared_geom()?;
    let rectangle = spec.zones["region"]["bbox"].is_array();
    let mut feature = zone.feature.clone();
    let mut total = 0;
    let mut length = 0.;
    let mut values = Vec::new();
    let mut fragments = Vec::new();
    for (row, prebuilt) in targets.candidates(zone.bounds) {
        let inside = rectangle && prebuilt.is_none() && encloses(zone.bounds, row.bounds);
        let owned;
        let shape = if let Some(shape) = prebuilt {
            Some(shape)
        } else if inside && spec.metric != Metric::Coverage {
            None
        } else if let Geometry::Point(point) = row.geometry {
            if !prepared.intersects_xy(point.x(), point.y())? {
                continue;
            }
            None
        } else {
            owned = Shape::try_from(&row.geometry)?;
            Some(&owned)
        };
        if let Some(shape) = shape {
            if !inside && !prepared.intersects(shape)? {
                continue;
            }
        }
        total += 1;
        if let Some(field) = &spec.value_field {
            if let Some(value) = row.feature.property(field).and_then(Value::as_f64) {
                values.push(value);
            }
        }
        match spec.metric {
            Metric::Count => {}
            Metric::Length => {
                length += match shape {
                    Some(g) if !inside && !prepared.covers(g)? => {
                        line_meters(&Geometry::try_from(zone_shape.intersection(g)?)?)
                    }
                    _ => line_meters(&row.geometry),
                };
            }
            Metric::Coverage => {
                fragments.push(Geom::clone(shape.ok_or("覆盖分析需要面或缓冲范围")?)?)
            }
        }
    }
    feature.set_property("MATCH_COUNT", total);
    feature.set_property("ZONE_M2", zone_area);
    feature.set_property("COUNT_KM2", total as f64 * 1e6 / zone_area);
    if spec.value_field.is_some() {
        write_summary(&mut feature, &values, total);
    }
    if spec.metric == Metric::Length {
        feature.set_property("LENGTH_M", length);
        feature.set_property("KM_KM2", length * 1000. / zone_area);
    }
    if spec.metric == Metric::Coverage {
        // Dissolve before clipping. Repeatedly clipping overlapping polygons to
        // the same edge can otherwise leave narrow gaps along the zone boundary.
        let mask = if fragments.is_empty() {
            Shape::create_empty_polygon()?
        } else {
            Shape::create_geometry_collection(fragments)?.disjoint_subset_union()?
        };
        let polygons = if mask.is_empty()? {
            Geometry::MultiPolygon(MultiPolygon(vec![]))
        } else if mask.covers(&zone_shape)? {
            zone.geometry.clone()
        } else if prepared.covers(&mask)? {
            Geometry::MultiPolygon(polygon_parts(&mask)?)
        } else {
            Geometry::MultiPolygon(polygon_parts(&zone_shape.intersection(&mask)?)?)
        };
        let covered_area = area(&polygons).min(zone_area);
        feature.set_property("COVER_M2", covered_area);
        feature.set_property("GAP_M2", zone_area - covered_area);
        feature.set_property("COVER_PCT", 100. * (covered_area / zone_area));
        if spec.geometry != OutputGeometry::Zones {
            let output = match spec.geometry {
                OutputGeometry::Covered => polygons,
                OutputGeometry::Uncovered => {
                    Geometry::MultiPolygon(polygon_parts(&zone_shape.difference(&mask)?)?)
                }
                OutputGeometry::Zones => unreachable!(),
            };
            if matches!(&output, Geometry::MultiPolygon(m) if m.0.is_empty()) {
                return Ok(None);
            }
            feature.bbox = None;
            feature.geometry = Some(geojson::Geometry::from(&output));
        }
    }
    Ok(Some(Item::from_feature(feature)?))
}

/// Produce a zone layer that can be searched, ranked, exported or rendered like a source layer.
pub fn analyze(db: &Database, spec: &Analysis) -> Result<Layer> {
    let drawn;
    let (source, zones) = if let Some(region) = spec.zones.get("region") {
        if spec.zones.as_object().unwrap().len() != 1 {
            return Err("自定义分区应仅包含 region".into());
        }
        let mut feature = region_feature(db, region)?;
        // Zone area is always ZONE_M2. Geometry may later be clipped or differenced.
        feature.remove_property("AREA_M2");
        feature.remove_property("PERIMETER_M");
        let item = Item::from_feature(feature)?;
        drawn = Layer::new(vec![item])?;
        (&drawn, drawn.candidates(None).collect())
    } else {
        (
            source_layer(db, &spec.zones)?,
            full_selection(db, &spec.zones)?.items,
        )
    };
    let targets = source_layer(db, &spec.targets)?;
    spec.validate(source, targets)?;
    let index =
        if spec.buffer_meters.is_none() && spec.targets.as_object().is_some_and(|v| v.len() == 1) {
            TargetIndex::Source(targets)
        } else {
            let extent = zones.iter().map(|z| z.bounds).reduce(|a, b| {
                Rect::new(
                    (a.min().x.min(b.min().x), a.min().y.min(b.min().y)),
                    (a.max().x.max(b.max().x), a.max().y.max(b.max().y)),
                )
            });
            // A point buffer cannot reach beyond this conservative geographic
            // window. Non-point buffers use a local projection per feature, so
            // retain those until after the exact buffered geometry is available.
            let clip = match spec.buffer_meters {
                None => extent,
                Some(m) if has_types(targets, &["Point"]) => {
                    extent.and_then(|r| crate::spatial::expanded(r, m))
                }
                Some(_) => None,
            };
            let rows = full_selection_in(db, &spec.targets, clip)?.items;
            if zones.is_empty() {
                return source.derived(Vec::new(), &spec.fields());
            }
            let shapes = rows
                .into_par_iter()
                .with_min_len(8)
                .map(|row| Target::new(row, spec.buffer_meters).map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>>>()?;
            TargetIndex::Derived(RTree::bulk_load(shapes))
        };
    let output = zones
        .into_par_iter()
        .map(|zone| {
            overlay(zone, &index, spec).map_err(|e| format!("分区 {} 叠加失败：{e}", zone.id()))
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    source.derived(output, &spec.fields())
}

pub(crate) fn extend(db: &Database, spec: &Analysis) -> Result<Database> {
    let mut view = db.clone();
    view.insert("analysis".into(), analyze(db, spec)?);
    Ok(view)
}
