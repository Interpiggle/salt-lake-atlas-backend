//! The HTTP server owns one immutable snapshot. All cached results belong to that snapshot.
use crate::cache::RenderCache;
use crate::terrain::Elevation;
use lru::LruCache;
use salt_lake_atlas::{analyze, Database, Layer};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    num::NonZeroUsize,
    sync::{Arc, Mutex, OnceLock},
};

type Computation = Arc<OnceLock<Result<Layer, String>>>;
pub struct Service {
    pub db: Database,
    pub tiles: RenderCache,
    pub maps: RenderCache,
    pub vectors: RenderCache,
    elevations: Mutex<Option<Arc<Elevation>>>,
    analyses: Mutex<LruCache<String, Computation>>,
}

impl Service {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            tiles: RenderCache::new(256, 16 * 1024 * 1024),
            maps: RenderCache::new(48, 32 * 1024 * 1024),
            vectors: RenderCache::new(6, 16 * 1024 * 1024),
            elevations: Mutex::new(None),
            analyses: Mutex::new(LruCache::new(NonZeroUsize::new(8).unwrap())),
        }
    }

    // Coordinate reads share the raw height grid. Shading is only requested
    // through the optional XYZ overlay. A failed read can be retried.
    pub fn elevations(&self) -> Result<Arc<Elevation>, String> {
        let mut data = self.elevations.lock().unwrap();
        if let Some(grids) = data.as_ref() {
            return Ok(Arc::clone(grids));
        }
        let grids = Arc::new(Elevation::open(std::path::Path::new("web/geo"))?);
        *data = Some(Arc::clone(&grids));
        Ok(grids)
    }

    pub fn derived(&self, spec: Value) -> Result<Layer, String> {
        // Only the analysis definition participates in the key. Pages, styles and
        // output formats reuse one overlay. Do expensive work outside the LRU lock.
        let key = spec.to_string();
        let cell = self
            .analyses
            .lock()
            .unwrap()
            .get_or_insert(key.clone(), Computation::default)
            .clone();
        let result = cell.get_or_init(|| {
            let parsed = serde_json::from_value(spec).map_err(|e| e.to_string())?;
            analyze(&self.db, &parsed)
        });
        if !result
            .as_ref()
            .is_ok_and(|layer| layer.len() <= 1000 && layer.coordinate_count() <= 200_000)
        {
            let mut cache = self.analyses.lock().unwrap();
            if cache
                .peek(&key)
                .is_some_and(|entry| Arc::ptr_eq(&cell, entry))
            {
                cache.pop(&key);
            }
        }
        result.clone()
    }

    /// Make the virtual layer available to all consumers without mutating the base catalog.
    pub fn sources(&self, body: &mut Value, map: bool) -> Result<Cow<'_, Database>, String> {
        let Some(spec) = body.as_object_mut().and_then(|v| v.remove("analysis")) else {
            return Ok(Cow::Borrowed(&self.db));
        };
        if map {
            if !body["layers"]
                .as_array()
                .is_some_and(|v| v.iter().any(|l| l == "analysis"))
            {
                return Err("使用分区分析时请在 layers 中加入 analysis".into());
            }
        } else {
            if body.get("layer").is_some_and(|l| l != "analysis")
                || body
                    .get("operation")
                    .is_some_and(|op| op != "query" && op != "statistics" && op != "nearest")
            {
                return Err("analysis 适用于派生图层的单层查询、最近邻或统计".into());
            }
            body["layer"] = json!("analysis");
        }
        let mut view = self.db.clone();
        view.insert("analysis".into(), self.derived(spec)?);
        Ok(Cow::Owned(view))
    }
}
