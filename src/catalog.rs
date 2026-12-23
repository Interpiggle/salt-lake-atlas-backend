use crate::Result;
use geo::{BoundingRect, Geometry, Intersects, Rect};
use geojson::Feature;
use rstar::{RTree, RTreeObject, AABB};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader},
    sync::{Arc, OnceLock},
};

pub(crate) struct Item {
    pub(crate) feature: Feature,
    pub(crate) geometry: Geometry,
    pub(crate) projected: OnceLock<Geometry>,
    area_m2: OnceLock<f64>,
    pub(crate) bounds: Rect,
    pub(crate) search: String,
}
impl Item {
    pub(crate) fn area_m2(&self) -> f64 {
        *self
            .area_m2
            .get_or_init(|| crate::spatial::area(&self.geometry))
    }
    pub(crate) fn id(&self) -> u64 {
        // Layer::new checked the identifier before indexing this item.
        self.feature.property("id").and_then(Value::as_u64).unwrap()
    }

    pub(crate) fn from_feature(feature: Feature) -> Result<Self> {
        let geometry: Geometry = feature
            .geometry
            .as_ref()
            .ok_or("缺少几何")?
            .try_into()
            .map_err(|e: geojson::Error| e.to_string())?;
        let bounds = geometry.bounding_rect().ok_or("空几何")?;
        let search = ["name", "category", "ugrc_addr", "GEOID"]
            .iter()
            .filter_map(|k| feature.property(k)?.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        Ok(Self {
            feature,
            projected: OnceLock::new(),
            area_m2: OnceLock::new(),
            geometry,
            bounds,
            search,
        })
    }
}

struct Entry {
    index: usize,
    envelope: AABB<[f64; 2]>,
}
impl RTreeObject for Entry {
    type Envelope = AABB<[f64; 2]>;
    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}
/// Inclusive edges: an object touching the viewport is still visible.
pub(crate) fn encloses(outer: Rect, inner: Rect) -> bool {
    outer.min().x <= inner.min().x
        && outer.min().y <= inner.min().y
        && outer.max().x >= inner.max().x
        && outer.max().y >= inner.max().y
}

fn envelope(bounds: Rect) -> AABB<[f64; 2]> {
    AABB::from_corners(bounds.min().into(), bounds.max().into())
}
// Request-local derived layers share all immutable source rows and indices.
#[derive(Clone)]
pub struct Layer {
    items: Arc<[Item]>,
    tree: Arc<RTree<Entry>>,
    ids: Arc<BTreeMap<u64, usize>>,
    descriptor: Value,
    extent: Option<Rect>,
    counts: Arc<BTreeMap<String, usize>>,
    coordinates: usize,
}
impl Layer {
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn coordinate_count(&self) -> usize {
        self.coordinates
    }
    pub(crate) fn category_counts(&self) -> BTreeMap<&str, usize> {
        self.counts.iter().map(|(k, v)| (k.as_str(), *v)).collect()
    }
    pub(crate) fn inside(&self, bounds: Rect) -> bool {
        self.extent.is_none_or(|extent| encloses(bounds, extent))
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub(crate) fn get_item(&self, id: u64) -> Option<&Item> {
        self.ids.get(&id).map(|&i| &self.items[i])
    }
    pub(crate) fn new(mut items: Vec<Item>) -> Result<Self> {
        // Source file order can vary between imports. Object IDs define stable API pages.
        items.sort_unstable_by_key(|r| r.feature.property("id").and_then(Value::as_u64));
        let entries = items
            .iter()
            .enumerate()
            .map(|(index, row)| Entry {
                index,
                envelope: envelope(row.bounds),
            })
            .collect();
        let mut ids = BTreeMap::new();
        let mut fields = BTreeMap::<String, std::collections::BTreeSet<&str>>::new();
        let mut geometries = std::collections::BTreeSet::new();
        let mut extent: Option<Rect> = None;
        let mut counts = BTreeMap::new();
        let mut coordinates = 0;
        for (i, item) in items.iter().enumerate() {
            use geo::CoordsIter;
            coordinates += item.geometry.coords_count();
            let category = item
                .feature
                .property("category")
                .and_then(Value::as_str)
                .unwrap_or("其他");
            *counts.entry(category).or_insert(0usize) += 1;
            let id = item
                .feature
                .property("id")
                .and_then(Value::as_u64)
                .ok_or("缺少整数要素编号")?;
            if ids.insert(id, i).is_some() {
                return Err(format!("重复要素编号 {id}"));
            }
            if let Some(geometry) = &item.feature.geometry {
                geometries.insert(geometry.value.type_name());
            }
            if let Some(properties) = &item.feature.properties {
                for (field, value) in properties {
                    let kind = match value {
                        Value::Null => "null",
                        Value::Bool(_) => "boolean",
                        Value::Number(_) => "number",
                        Value::String(_) => "string",
                        _ => "json",
                    };
                    fields.entry(field.clone()).or_default().insert(kind);
                }
            }
            let r = item.bounds;
            extent = Some(match extent {
                None => r,
                Some(old) => Rect::new(
                    (old.min().x.min(r.min().x), old.min().y.min(r.min().y)),
                    (old.max().x.max(r.max().x), old.max().y.max(r.max().y)),
                ),
            });
        }
        let descriptor = json!({"count":items.len(),"crs":"EPSG:4326","bbox":extent.map(|e|[e.min().x,e.min().y,e.max().x,e.max().y]),"geometryTypes":geometries,"fields":fields});
        let counts = counts.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        Ok(Self {
            extent,
            counts: Arc::new(counts),
            coordinates,
            items: items.into(),
            tree: Arc::new(RTree::bulk_load(entries)),
            ids: Arc::new(ids),
            descriptor,
        })
    }

    pub(crate) fn derived(&self, items: Vec<Item>, numeric: &[&str]) -> Result<Self> {
        let mut layer = Self::new(items)?;
        // A filter can leave zero zones or a column of nulls. Preserve its schema.
        let schema = &mut layer.descriptor["fields"];
        for (name, kinds) in self.descriptor["fields"].as_object().unwrap() {
            schema[name] = kinds.clone();
        }
        for &name in numeric {
            if schema[name].is_null() {
                schema[name] = json!(["number"]);
            } else if !layer_type_has_number(&schema[name]) {
                schema[name].as_array_mut().unwrap().push(json!("number"));
            }
        }
        Ok(layer)
    }
    pub(crate) fn is_numeric(&self, field: &str) -> bool {
        layer_type_has_number(&self.descriptor["fields"][field])
    }
    pub fn describe(&self) -> &Value {
        &self.descriptor
    }
    pub fn feature(&self, id: u64) -> Option<&Feature> {
        self.ids.get(&id).map(|i| &self.items[*i].feature)
    }
    // Overlay kernels can consume the native tree order without sorting a
    // temporary ID vector. Public pagination still uses candidates() below.
    pub(crate) fn overlapping(&self, bounds: Rect) -> impl Iterator<Item = &Item> {
        self.tree
            .locate_in_envelope_intersecting(&envelope(bounds))
            .map(|e| &self.items[e.index])
    }
    pub(crate) fn candidates(&self, bounds: Option<Rect>) -> Box<dyn Iterator<Item = &Item> + '_> {
        let Some(bounds) = bounds.filter(|&b| !self.inside(b)) else {
            return Box::new(self.items.iter());
        };
        let mut ids: Vec<_> = self
            .tree
            .locate_in_envelope_intersecting(&envelope(bounds))
            .map(|e| e.index)
            .collect();
        ids.sort_unstable();
        Box::new(ids.into_iter().map(|i| &self.items[i]))
    }
}
fn layer_type_has_number(types: &Value) -> bool {
    types
        .as_array()
        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "number"))
}

pub type Database = BTreeMap<String, Layer>;
pub(crate) const LAYERS: [&str; 6] = [
    "boundary",
    "roads",
    "places",
    "parks",
    "buildings",
    "tracts",
];

pub fn open(dir: impl AsRef<std::path::Path>) -> Result<Database> {
    let mut db = Database::new();
    for layer in LAYERS {
        let path = dir.as_ref().join(format!("{layer}.ndjson"));
        let file = fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut rows = vec![];
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let feature: Feature = serde_json::from_str(&line.map_err(|e| e.to_string())?)
                .map_err(|e| format!("{} line {}: {e}", path.display(), index + 1))?;
            rows.push(
                Item::from_feature(feature)
                    .map_err(|e| format!("{} line {}: {e}", path.display(), index + 1))?,
            );
        }
        db.insert(layer.into(), Layer::new(rows)?);
    }
    let pois = db.remove("places").unwrap();
    let tracts = db.get_mut("tracts").unwrap();
    for tract in Arc::get_mut(&mut tracts.items).unwrap() {
        let count = pois
            .candidates(Some(tract.bounds))
            .filter(|p| {
                tract.bounds.intersects(&p.bounds) && tract.geometry.intersects(&p.geometry)
            })
            .count();
        tract.feature.set_property("POI_COUNT", count);
    }
    tracts.descriptor["fields"]["POI_COUNT"] = json!(["number"]);
    db.insert("places".into(), pois);
    Ok(db)
}
