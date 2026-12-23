//! End-to-end checks against the data snapshot supplied for the course project.
use salt_lake_atlas::{open, query, Database};
use serde_json::{json, Value};
use std::sync::OnceLock;
fn atlas() -> &'static Database {
    static DB: OnceLock<Database> = OnceLock::new();
    DB.get_or_init(|| open(concat!(env!("CARGO_MANIFEST_DIR"), "/data")).unwrap())
}
#[test]
fn combined_filters_and_pagination_use_the_same_full_population() {
    let filter = json!({"layer":"parks","category":"Community Park","range":{"field":"ACRES","min":2,"max":50}});
    let all = query(atlas(), &filter).unwrap();
    let rows = all["features"].as_array().unwrap();
    assert!(rows.len() > 2);
    assert_eq!(all["total"], rows.len());
    for f in rows {
        let p = &f["properties"];
        assert_eq!(p["category"], "Community Park");
        assert!((2.0..=50.).contains(&p["ACRES"].as_f64().unwrap()));
    }
    let mut page = filter;
    page["limit"] = json!(1);
    page["offset"] = json!(1);
    page["returnGeometry"] = json!(false);
    page["fields"] = json!(["name"]);
    let result = query(atlas(), &page).unwrap();
    assert_eq!(all["categories"], result["categories"]);
    assert_eq!(all["total"], result["total"]);
    let f = &result["features"][0];
    assert_eq!(f["geometry"], Value::Null);
    assert_eq!(f["properties"]["id"], rows[1]["properties"]["id"]);
    assert_eq!(f["properties"].as_object().unwrap().len(), 2);
    page["offset"] = json!(u64::MAX);
    assert!(query(atlas(), &page).unwrap()["features"]
        .as_array()
        .unwrap()
        .is_empty());
}
#[test]
fn park_buffer_preserves_unbuffered_hits() {
    let req = json!({"layer":"places","source":{"layer":"parks","id":866},"relation":"covered_by","limit":500});
    let exact = query(atlas(), &req).unwrap();
    let mut expanded = req;
    expanded["meters"] = json!(500);
    let buffer = query(atlas(), &expanded).unwrap();
    assert_eq!(exact["total"], 20);
    assert_eq!(buffer["total"], 125);
    let target = buffer["features"].as_array().unwrap();
    assert!(exact["features"]
        .as_array()
        .unwrap()
        .iter()
        .all(|f| target.contains(f)));
}
#[test]
fn statistical_classes_account_for_all_filtered_features() {
    let stats=query(atlas(),&json!({"operation":"statistics","layer":"tracts","field":"POI_COUNT","classes":5,"method":"quantile"})).unwrap();
    assert_eq!(stats["total"], 67);
    assert_eq!(stats["statistics"]["missing"], 0);
    let classes = stats["statistics"]["classes"].as_array().unwrap();
    assert!(classes
        .windows(2)
        .all(|pair| pair[0]["upperInclusive"].as_f64() < pair[1]["upperInclusive"].as_f64()));
    assert_eq!(
        classes
            .iter()
            .map(|c| c["count"].as_u64().unwrap())
            .sum::<u64>(),
        67
    );
}
#[test]
fn invalid_filters_cannot_fall_back_to_an_unfiltered_result() {
    for request in [
        json!({"range":{"field":"name","min":4}}),
        json!({"range":{"field":"id","min":5,"max":4}}),
        json!({"bbox":[0,0,1,1],"center":[0,0],"meters":10}),
        json!({"operation":"find","q":"  "}),
        json!({"source":{"layer":"bogus","id":1}}),
        json!({"operation":"statistics","field":"id","offset":5}),
        json!({"layer":"places","sampleCount":100}),
        json!({"operation":"measure","closed":true,"vertices":[[0,0],[2,1],[1,2]],"sampleCount":30}),
        json!({"operation":"measure","vertices":[[0,0],[1,2]],"sampleCount":1.3}),
        json!({"limit":-2}),
    ] {
        assert!(query(atlas(), &request).is_err(), "{request}")
    }
}

#[test]
fn find_can_constrain_fields_and_require_a_whole_value() {
    let mut req = json!({"operation":"find", "layers":["parks","places"], "q":"LIBERTY PARK", "searchFields":["name"], "contains":false});
    let result = query(atlas(), &req).unwrap();
    let park = &result["layers"]["parks"];
    assert_eq!(park["features"][0]["properties"]["id"], 866);
    for layer in result["layers"].as_object().unwrap().values() {
        for hit in layer["features"].as_array().unwrap() {
            assert_eq!(
                hit["properties"]["name"].as_str().unwrap().to_lowercase(),
                "liberty park"
            );
        }
    }
    req["q"] = json!("libert");
    assert_eq!(query(atlas(), &req).unwrap()["total"], 0);
    req["contains"] = json!(true);
    assert!(query(atlas(), &req).unwrap()["total"].as_u64().unwrap() > 0);
    req["searchFields"] = json!(["no_such_field"]);
    assert!(query(atlas(), &req).is_err());
}

#[test]
fn graduated_roads_draw_missing_speed_at_a_representative_point() {
    use geo::InteriorPoint;
    use salt_lake_atlas::render::{image, legend, MapRequest};
    let roads = query(
        atlas(),
        &json!({"layer":"roads","limit":12000,"returnGeometry":false,"fields":["SPEED_LMT"]}),
    )
    .unwrap();
    let missing: Vec<_> = roads["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["properties"]["SPEED_LMT"].is_null())
        .collect();
    assert_eq!(missing.len(), 5);
    let id = missing[0]["properties"]["id"].as_u64().unwrap();
    let road = atlas()["roads"].feature(id).unwrap();
    let g: geo::Geometry = road.geometry.as_ref().unwrap().try_into().unwrap();
    let p = g.interior_point().unwrap();
    let delta = 0.00001;
    let map: MapRequest = serde_json::from_value(json!({
        "bbox":[p.x()-delta,p.y()-delta,p.x()+delta,p.y()+delta],
        "width":128,"height":128,"layers":["roads"],
        "theme":{"layer":"roads","field":"SPEED_LMT","method":"graduated"}
    }))
    .unwrap();
    let key = legend(atlas(), &map).unwrap();
    let symbol = key.classes.last().unwrap();
    assert_eq!(symbol.count, missing.len());
    assert!(symbol.upper_inclusive.is_none() && symbol.radius.is_some());
    let raster = tiny_skia::Pixmap::decode_png(&image(atlas(), &map).unwrap()).unwrap();
    let center = raster.pixel(64, 64).unwrap();
    assert_eq!([center.red(), center.green(), center.blue()], symbol.color);
}

#[test]
fn point_graphic_style_survives_geojson_and_map_rendering() {
    use salt_lake_atlas::{
        graphics::{features, Graphic},
        render,
    };
    let marks =
        json!([{"kind":"point","position":[-111.9,40.75],"style":{"color":[232,19,55],"size":12}}]);
    let graphics: Vec<Graphic> = serde_json::from_value(marks.clone()).unwrap();
    let geojson = features(&graphics).unwrap();
    assert_eq!(
        geojson["features"][0]["geometry"]["coordinates"],
        marks[0]["position"]
    );
    assert_eq!(
        geojson["features"][0]["properties"]["style"]["color"],
        marks[0]["style"]["color"]
    );
    let req = serde_json::from_value(json!({
        "bbox":[-111.91,40.74,-111.89,40.76],"layers":["boundary"],"width":128,"height":128,"graphics":marks
    })).unwrap();
    let bitmap = tiny_skia::Pixmap::decode_png(&render::image(atlas(), &req).unwrap()).unwrap();
    let center = bitmap.pixel(64, 64).unwrap();
    assert_eq!(
        [center.red(), center.green(), center.blue(), center.alpha()],
        [232, 19, 55, 255]
    );
}

#[test]
fn dissolved_buffers_keep_empty_and_fully_covered_tracts_distinct() {
    let mut args = json!({
        "analysis":{
            "zones":{"layer":"tracts","ids":[162,229]},
            "targets":{"layer":"parks"},"metric":"coverage","bufferMeters":500
        },
        "orderBy":{"field":"COVER_PCT","direction":"desc"},
        "returnGeometry":false
    });
    let results = query(atlas(), &args).unwrap();
    assert_eq!(results["total"], 2);
    let a = &results["features"][0]["properties"];
    let b = &results["features"][1]["properties"];
    assert_eq!(a["id"], 162);
    assert_eq!(a["COVER_PCT"], 100.0);
    assert_eq!(a["GAP_M2"], 0.0);
    assert_eq!(b["COVER_PCT"], 0.0);
    assert_eq!(b["ZONE_M2"], b["GAP_M2"]);
    args["analysis"]["geometry"] = json!("uncovered");
    let uncovered = query(atlas(), &args).unwrap();
    assert_eq!(uncovered["total"], 1);
    assert_eq!(uncovered["features"][0]["properties"]["id"], 229);
    args["analysis"]["geometry"] = json!("covered");
    let covered = query(atlas(), &args).unwrap();
    assert_eq!(covered["total"], 1);
    assert_eq!(covered["features"][0]["properties"]["id"], 162);
    assert!(!atlas().contains_key("analysis"));
}

#[test]
fn drawn_zones_use_the_same_polygon_as_geometry_and_query() {
    let region = json!({"source":{"layer":"parks","id":866},"meters":500});
    let mut geometry = region.clone();
    geometry["operation"] = json!("geometry");
    let feature = query(atlas(), &geometry).unwrap();
    let zonal = query(
        atlas(),
        &json!({
            "analysis":{"metric":"count","zones":{"region":region},"targets":{"layer":"places"}}
        }),
    )
    .unwrap();
    let row = &zonal["features"][0];
    assert_eq!(row["geometry"], feature["geometry"]);
    assert_eq!(row["properties"]["MATCH_COUNT"], 125);
    assert_eq!(
        row["properties"]["ZONE_M2"],
        feature["properties"]["AREA_M2"]
    );
    let selected = query(atlas(), &region).unwrap();
    assert_eq!(selected["region"], feature["geometry"]);
}

#[test]
fn filters_preserve_schema_with_no_hits_and_empty_aggregates() {
    let mut request = json!({
        "analysis":{"zones":{"layer":"tracts","ids":[162]},"targets":{"layer":"roads","ids":[]},"metric":"length","valueField":"SPEED_LMT"},
        "returnGeometry":false
    });
    let output = query(atlas(), &request).unwrap();
    let stats = &output["features"][0]["properties"];
    assert_eq!(stats["MATCH_COUNT"], 0);
    assert_eq!(stats["VALUE_SUM"], 0.0);
    assert!(stats["VALUE_MEAN"].is_null());
    request["analysis"]["zones"]["ids"] = json!([]);
    request["fields"] = json!(["LENGTH_M", "GEOID"]);
    let empty = query(atlas(), &request).unwrap();
    assert_eq!(empty["total"], 0);
    let stats=query(atlas(), &json!({"operation":"statistics","analysis":request["analysis"],"field":"LENGTH_M","method":"jenks"})).unwrap();
    assert_eq!(stats["statistics"]["count"], 0);
}

#[test]
fn nearest_orders_by_distance_and_counts_the_whole_population() {
    let mut req = json!({"operation":"nearest","layer":"parks","center":[-111.875,40.745],"returnGeometry":false,"limit":1,"meters":50000});
    let first = query(atlas(), &req).unwrap();
    assert_eq!(first["total"], 147);
    assert_eq!(first["features"][0]["properties"]["id"], 866);
    assert_eq!(first["features"][0]["distanceMeters"], 0.);
    assert_eq!(first["features"][0]["nearestPoint"], req["center"]);
    req["limit"] = json!(0);
    let counts = query(atlas(), &req).unwrap();
    assert_eq!(counts["categories"], first["categories"]);
    assert_eq!(counts["features"], json!([]));
}

#[test]
fn exports_respect_the_same_filters_fields_and_order_as_a_query() {
    use salt_lake_atlas::export::{export, Format};
    let args = json!({"layer":"parks","fields":["ACRES","name"],"range":{"field":"ACRES","min":5},"orderBy":{"field":"ACRES","direction":"desc"}});
    let expected = query(atlas(), &args).unwrap();
    let bytes = export(atlas(), &args, Format::GeoJson).unwrap();
    let actual: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(actual["features"], expected["features"]);
    let csv = String::from_utf8(export(atlas(), &args, Format::Csv).unwrap()).unwrap();
    assert!(csv.starts_with("\u{feff}id,ACRES,name\r\n"));
    assert_eq!(
        csv.lines().count(),
        expected["total"].as_u64().unwrap() as usize + 1
    );
    assert!(export(atlas(), &json!({"limit":10}), Format::Csv).is_err());
}

#[test]
fn invalid_analysis_options_return_errors() {
    for request in [
        json!({"analysis":{"metric":"count","zones":{"layer":"roads"},"targets":{"layer":"places"}}}),
        json!({"analysis":{"metric":"coverage","zones":{"layer":"tracts"},"targets":{"layer":"places"}}}),
        json!({"analysis":{"metric":"count","zones":{"layer":"tracts","limit":4},"targets":{"layer":"places"}}}),
        json!({"analysis":{"metric":"length","zones":{"layer":"tracts"},"targets":{"layer":"parks"}}}),
        json!({"analysis":{"metric":"count","zones":{"region":{"vertices":[[1,2],[3,4]]}},"targets":{"layer":"places"}}}),
        json!({"operation":"nearest","center":[-111.89,40.76],"orderBy":{"field":"name"}}),
        json!({"ids":["866"]}),
        json!({"orderBy":{"field":"missing"}}),
        json!({"groupBy":"name"}),
    ] {
        assert!(query(atlas(), &request).is_err(), "{request}");
    }
}
