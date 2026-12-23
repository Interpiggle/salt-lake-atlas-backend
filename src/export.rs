//! Full filtered exports without materializing a second copy of all GeoJSON features.
use crate::{
    catalog::Item,
    rows::project_feature,
    toolbox::{order_items, output_fields, select, with_sources},
    Database, Result,
};
use serde_json::Value;
use std::io::Write;

#[derive(Clone, Copy)]
pub enum Format {
    GeoJson,
    Csv,
}

fn csv_cell(out: &mut Vec<u8>, text: &str) {
    if text.contains([',', '"', '\n', '\r']) {
        out.push(b'"');
        for byte in text.bytes() {
            if byte == b'"' {
                out.push(b'"');
            }
            out.push(byte);
        }
        out.push(b'"');
    } else {
        out.extend_from_slice(text.as_bytes());
    }
}

fn csv(items: &[&Item], fields: &[&str], point_coordinates: bool) -> Vec<u8> {
    let mut out = Vec::from(b"\xEF\xBB\xBF");
    for (i, name) in fields.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        csv_cell(&mut out, name);
    }
    if point_coordinates {
        out.extend_from_slice(b",longitude,latitude");
    }
    out.extend_from_slice(b"\r\n");
    for item in items {
        for (i, name) in fields.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            match item.feature.property(*name) {
                Some(Value::String(text)) => csv_cell(&mut out, text),
                Some(Value::Null) | None => {}
                Some(other) => csv_cell(&mut out, &other.to_string()),
            }
        }
        if point_coordinates {
            if let geo::Geometry::Point(p) = item.geometry {
                write!(out, ",{},{}", p.x(), p.y()).unwrap();
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn geojson(items: &[&Item], fields: Option<&[&str]>, geometry: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(br#"{"type":"FeatureCollection","features":["#);
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, &project_feature(item, fields, geometry))
            .map_err(|e| e.to_string())?;
    }
    out.extend_from_slice(b"]}");
    Ok(out)
}

pub fn export(db: &Database, args: &Value, format: Format) -> Result<Vec<u8>> {
    if args.get("operation").is_some_and(|v| v != "query")
        || args.get("offset").is_some()
        || args.get("limit").is_some()
    {
        return Err("导出使用单层完整筛选条件，请去掉分页参数".into());
    }
    with_sources(db, args, |db, args| {
        let layer = db
            .get(args["layer"].as_str().unwrap_or("places"))
            .ok_or("未知图层")?;
        let fields = output_fields(layer, args)?;
        let mut selection = select(db, layer, args)?;
        if let Some(order) = args.get("orderBy") {
            order_items(layer, &mut selection.items, order)?;
        }
        let geometry = args["returnGeometry"].as_bool().unwrap_or(true);
        match format {
            Format::GeoJson => geojson(&selection.items, fields.as_deref(), geometry),
            Format::Csv => {
                let fields = fields.unwrap_or_else(|| {
                    let mut names = vec!["id"];
                    names.extend(
                        layer.describe()["fields"]
                            .as_object()
                            .unwrap()
                            .keys()
                            .map(String::as_str)
                            .filter(|s| *s != "id"),
                    );
                    names
                });
                let point_coordinates =
                    geometry && layer.describe()["geometryTypes"] == serde_json::json!(["Point"]);
                Ok(csv(&selection.items, &fields, point_coordinates))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_commas_and_multiline_names() {
        let mut out = Vec::new();
        csv_cell(&mut out, "A, \"B\"\r\n盐湖城");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\"A, \"\"B\"\"\r\n盐湖城\""
        );
    }
}
