//! End-to-end tests for the optimized query and cartography paths.
use salt_lake_atlas::{open, query, query_bytes, render, Database};
use serde_json::{json, Value};
use std::sync::OnceLock;

fn db() -> &'static Database {
    static DB: OnceLock<Database> = OnceLock::new();
    DB.get_or_init(|| open(concat!(env!("CARGO_MANIFEST_DIR"), "/data")).unwrap())
}

fn request(value: Value) -> render::MapRequest {
    serde_json::from_value(value).unwrap()
}

#[test]
fn query_projection_and_http_agree_for_every_layer() {
    for layer in db().keys() {
        for geometry in [true, false] {
            let body = json!({"layer":layer,"fields":["id","name","name"],"limit":12,"returnGeometry":geometry});
            let raw = query_bytes(db(), &body).unwrap();
            let via_http: Value = serde_json::from_slice(&raw).unwrap();
            let expected = query(db(), &body).unwrap();
            let round_trip: Value =
                serde_json::from_slice(&serde_json::to_vec(&expected).unwrap()).unwrap();
            assert_eq!(via_http, round_trip);
            for row in via_http["features"].as_array().unwrap() {
                assert_eq!(row["geometry"].is_object(), geometry);
                assert_eq!(row["properties"].as_object().unwrap().len(), 2);
            }
        }
    }
}

#[test]
fn growing_nearest_windows_preserve_ranks_counts_and_categories() {
    for layer in ["parks", "places", "buildings", "roads"] {
        for center in [[-111.89, 40.759], [-111.875, 40.745], [-111.93, 40.8]] {
            let req = json!({"layer":layer,"center":center,"operation":"nearest","offset":2,"limit":6,"returnGeometry":false});
            // Adding an all-inclusive filter forces ranking on the complete population.
            let mut all = req.clone();
            all["range"] = json!({"field":"id","min":0});
            assert_eq!(
                query(db(), &req).unwrap(),
                query(db(), &all).unwrap(),
                "{layer} {center:?}"
            );
        }
    }
}

#[test]
fn index_and_buffer_filters_do_not_exclude_reaching_features() {
    let params = json!({"zones":{"region":{"bbox":[-111.888,40.758,-111.887,40.759]}},
        "targets":{"layer":"places"},"metric":"coverage","bufferMeters":300});
    let result = query(db(), &json!({"analysis":params,"returnGeometry":false})).unwrap();
    let props = &result["features"][0]["properties"];
    let inside = query(
        db(),
        &json!({"bbox":params["zones"]["region"]["bbox"],"layer":"places","limit":0}),
    )
    .unwrap();
    assert!(props["MATCH_COUNT"].as_u64() > inside["total"].as_u64());
    assert!(props["COVER_PCT"].as_f64().unwrap() > 0.);
    let mut empty = params;
    empty["targets"]["ids"] = json!([]);
    let zeros = query(db(), &json!({"analysis":empty})).unwrap();
    assert_eq!(zeros["features"][0]["properties"]["COVER_PCT"], 0.);
}

#[test]
fn coverage_series_uses_city_denominator_and_shared_breaks() {
    let input: render::SeriesRequest =
        serde_json::from_str(include_str!("../examples/park-distances.json")).unwrap();
    let report = input
        .calculate(db(), |v| {
            salt_lake_atlas::analyze(db(), &serde_json::from_value(v).unwrap())
        })
        .unwrap();
    let summary = json!(report);
    assert_eq!(summary["zoneCount"], 67);
    assert_eq!(summary["targetCount"], 147);
    for (row, (pct, full, zero)) in summary["panels"].as_array().unwrap().iter().zip([
        (17.72, 1, 9),
        (28.37, 6, 8),
        (37.89, 36, 5),
    ]) {
        let value = row["coveragePct"].as_f64().unwrap();
        assert!((value - pct).abs() < 0.005);
        assert!(
            (value - 100. * row["areaM2"].as_f64().unwrap() / summary["cityM2"].as_f64().unwrap())
                .abs()
                < 1e-11
        );
        assert_eq!(row["zeroZones"], zero);
        assert_eq!(row["fullZones"], full);
        assert_eq!(
            row["counts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap())
                .sum::<u64>(),
            67
        );
    }
}

#[test]
fn dpi_does_not_change_classification_labels_or_paper_scale() {
    let mut map: Value =
        serde_json::from_str(include_str!("../examples/street-atlas.json")).unwrap();
    map["dpi"] = json!(96);
    let screen = render::inspect_print(db(), &request(map.clone())).unwrap();
    map["dpi"] = json!(300);
    let paper = render::inspect_print(db(), &request(map)).unwrap();
    for k in [
        "width",
        "height",
        "bbox",
        "labels",
        "zoom",
        "legend",
        "metersPerPixel",
        "visibleLayers",
    ] {
        assert_eq!(screen[k], paper[k], "{k}");
    }
    assert_eq!(
        screen["page"]["scaleDenominator"],
        paper["page"]["scaleDenominator"]
    );
    assert!(screen["page"]["rasterWidth"].as_u64() < paper["page"]["rasterWidth"].as_u64());
    assert!(screen["labels"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["text"] == "Liberty Park"));
}

#[test]
fn scale_change_and_visibility_do_not_change_source_counts() {
    let mut body: Value =
        serde_json::from_str(include_str!("../examples/multiscale.json")).unwrap();
    let far = render::inspect(db(), &request(body.clone())).unwrap();
    assert_eq!(far["legend"]["method"], "graduated");
    body["bbox"] = json!([-111.901, 40.735, -111.856, 40.765]);
    let close = render::inspect(db(), &request(body.clone())).unwrap();
    assert_eq!(close["legend"]["method"], "dot_density");
    assert_eq!(close["legend"]["classes"][0]["count"], 67);
    body["visibility"]["tracts"] = json!({"minZoom":20});
    let hidden = render::inspect(db(), &request(body)).unwrap();
    assert!(hidden["legend"].is_null());
    assert!(!hidden["visibleLayers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|k| k == "tracts"));
}

#[test]
fn oversized_print_requests_are_rejected_before_raster_allocation() {
    let base =
        json!({"bbox":[-112.,40.72,-111.85,40.80], "layers":["parks"], "width":2400,"height":2400});
    for dpi in [0, 95, 249, 300, 500] {
        let mut map = base.clone();
        map["dpi"] = json!(dpi);
        assert!(render::inspect_print(db(), &request(map)).is_err());
    }
}

#[test]
fn adaptive_detail_yields_to_explicit_rules_and_recovers_all_street_features() {
    let mut spec = json!({
        "layers":["parks","buildings","roads","places","boundary"],
        "bbox":[-112.110,40.694,-111.731,40.859],
        "detail":"adaptive"
    });
    let overview = render::inspect(db(), &request(spec.clone())).unwrap();
    assert_eq!(
        overview["visibleLayers"],
        json!(["parks", "roads", "boundary"])
    );
    let mut forced = spec.clone();
    forced["visibility"] = json!({"buildings":{"minZoom":10},"places":{"minZoom":10}});
    let info = render::inspect(db(), &request(forced)).unwrap();
    assert_eq!(info["visibleLayers"], spec["layers"]);
    spec["bbox"] = json!([-111.904, 40.741, -111.864, 40.769]);
    let street = render::image(db(), &request(spec.clone())).unwrap();
    spec["detail"] = json!("full");
    let complete = render::image(db(), &request(spec)).unwrap();
    assert!(
        street == complete,
        "street-level adaptive image differs from the full image"
    );
}

#[test]
fn invalid_series_settings_fail_before_spatial_overlay() {
    let original: Value =
        serde_json::from_str(include_str!("../examples/park-distances.json")).unwrap();
    for changes in [
        json!({"distances":[0,500,800]}),
        json!({"distances":[300,500,500]}),
        json!({"distances":[300,500,50001]}),
        json!({"title":"  "}),
        json!({"dpi":301}),
    ] {
        let mut spec = original.clone();
        for (key, value) in changes.as_object().unwrap() {
            spec[key] = value.clone();
        }
        let series: render::SeriesRequest = serde_json::from_value(spec).unwrap();
        let result = series.calculate(db(), |_| panic!("invalid layout started an overlay"));
        assert!(result.is_err());
    }
}

#[test]
fn transparent_web_overlay_preserves_georeferencing_and_opaque_features() {
    let args = request(json!({
        "bbox":[-111.886,40.735,-111.862,40.757],
        "width": 440, "height": 360, "layers": ["parks"],
        "theme":{"layer":"parks","field":"category","method":"unique","classes":4}
    }));
    let alpha = tiny_skia::Pixmap::decode_png(&render::overlay(db(), &args).unwrap()).unwrap();
    let paper = tiny_skia::Pixmap::decode_png(&render::image(db(), &args).unwrap()).unwrap();
    assert_eq!((alpha.width(), alpha.height()), (440, 360));
    let (mut clear, mut solid) = (0, 0);
    for (front, whole) in alpha.pixels().iter().zip(paper.pixels()) {
        match front.alpha() {
            0 => clear += 1,
            255 => {
                assert_eq!(front, whole);
                solid += 1;
            }
            _ => {}
        }
        assert_eq!(whole.alpha(), 255);
    }
    assert!(clear > 10000 && solid > 1000);
}
