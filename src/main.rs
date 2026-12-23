mod cache;
mod terrain;
mod transport;
use cache::Bytes;
mod service;
use salt_lake_atlas::{
    export::{export, Format},
    open, query, query_bytes, render,
};
use serde_json::json;
use service::Service;
use std::{collections::BTreeMap, fs, io::Read};
use tiny_http::{Method, Request, Server};
type Result<T> = std::result::Result<T, String>;
type HttpResult = std::result::Result<(Bytes, &'static str), (u16, String)>;
fn json_body(req: &mut Request) -> std::result::Result<serde_json::Value, (u16, String)> {
    let mut body = Vec::new();
    req.as_reader()
        .take(65537)
        .read_to_end(&mut body)
        .map_err(|e| (400, e.to_string()))?;
    if body.len() > 65536 {
        return Err((413, "请求过大".into()));
    }
    serde_json::from_slice(&body).map_err(|e| (400, e.to_string()))
}
fn route(req: &mut Request, service: &Service) -> HttpResult {
    let db = &service.db;
    let path = req.url().split('?').next().unwrap_or("").to_owned();
    let method = req.method().clone();
    let segments: Vec<_> = path.trim_start_matches('/').split('/').collect();
    match (method, segments.as_slice()) {
        (Method::Get, ["api", "layers"]) => {
            let value = json!(db
                .iter()
                .map(|(k, v)| (k, v.len()))
                .collect::<BTreeMap<_, _>>());
            Ok((value.to_string().into_bytes().into(), "application/json"))
        }
        (Method::Get, ["api", "layers", name]) => db
            .get(*name)
            .map(|layer| {
                (
                    layer.describe().to_string().into_bytes().into(),
                    "application/json",
                )
            })
            .ok_or((404, "未知图层".into())),
        // The browser can revalidate the fixed first page without repeating
        // five large POST responses. Larger layers use XYZ tiles or paged queries.
        (Method::Get, ["api", "layers", name, "features"]) => {
            if !db.contains_key(*name) {
                return Err((404, "未知图层".into()));
            }
            let data = service
                .vectors
                .get_or_render(name.to_string(), || {
                    query_bytes(db, &json!({"layer":name,"limit":12000}))
                })
                .map_err(|e| (400, e))?;
            Ok((data, "application/geo+json"))
        }
        (Method::Get, ["api", "layers", name, "features", id]) => {
            let id = id.parse().map_err(|_| (400, "需要整数要素编号".into()))?;
            let feature = db
                .get(*name)
                .and_then(|l| l.feature(id))
                .ok_or((404, "图层或要素不存在".into()))?;
            Ok((
                serde_json::to_vec(feature)
                    .map_err(|e| (500, e.to_string()))?
                    .into(),
                "application/geo+json",
            ))
        }
        (Method::Post, ["api", "elevation"]) => {
            let points: Vec<[f64; 2]> = serde_json::from_value(json_body(req)?)
                .map_err(|_| (400, "请按 [[经度, 纬度], …] 提供坐标".to_string()))?;
            if !(1..=512).contains(&points.len())
                || points.iter().any(|[x, y]| x.abs() > 180. || y.abs() > 90.)
            {
                return Err((400, "请提供 1 至 512 个有效的经纬度坐标".into()));
            }
            let grids = service.elevations().map_err(|e| (503, e))?;
            let heights: Vec<_> = points.into_iter().map(|p| grids.sample(p)).collect();
            Ok((
                serde_json::to_vec(&heights)
                    .map_err(|e| (500, e.to_string()))?
                    .into(),
                "application/json",
            ))
        }
        (Method::Get, ["api", "terrain", mode @ ("day" | "night"), z, x, y]) => {
            let parse = |s: &str| {
                s.parse::<u32>()
                    .map_err(|_| (400, "无效地形瓦片编号".into()))
            };
            let (z, x, y) = (
                parse(z)?,
                parse(x)?,
                parse(
                    y.strip_suffix(".png")
                        .ok_or((404, "需要 PNG 瓦片".to_string()))?,
                )?,
            );
            if !(10..=19).contains(&z) || x >= 1 << z || y >= 1 << z {
                return Err((400, "地形瓦片坐标超出范围".into()));
            }
            let tile = service
                .tiles
                .get_or_render(format!("terrain/{mode}/{z}/{x}/{y}"), || {
                    service.elevations()?.tile(*mode == "night", z, x, y)
                })
                .map_err(|e| (503, e))?;
            Ok((tile, "image/png"))
        }
        (Method::Get, ["api", "tiles", name, z, x, y]) => {
            if !db.contains_key(*name) {
                return Err((404, "未知图层".into()));
            }
            let parse = |s: &str| s.parse::<u32>().map_err(|_| (400, "无效瓦片编号".into()));
            let (z, x, y) = (
                parse(z)?,
                parse(x)?,
                parse(
                    y.strip_suffix(".png")
                        .ok_or((404, "需要 PNG 瓦片".into()))?,
                )?,
            );
            let png = service
                .tiles
                .get_or_render(format!("{name}/{z}/{x}/{y}"), || {
                    render::tile(db, name, z, x, y)
                })
                .map_err(|e| (400, e))?;
            Ok((png, "image/png"))
        }
        (Method::Post, ["api", "graphics"]) => {
            let graphics: Vec<salt_lake_atlas::graphics::Graphic> =
                serde_json::from_value(json_body(req)?).map_err(|e| (400, e.to_string()))?;
            let features = salt_lake_atlas::graphics::features(&graphics).map_err(|e| (400, e))?;
            Ok((
                features.to_string().into_bytes().into(),
                "application/geo+json",
            ))
        }
        (Method::Post, ["api", "query"]) => {
            let mut args = json_body(req)?;
            let db = &service.sources(&mut args, false).map_err(|e| (400, e))?;
            let result = query_bytes(db, &args).map_err(|e| (400, e))?;
            Ok((result.into(), "application/json"))
        }
        (Method::Post, ["api", op @ ("export.csv" | "export.geojson")]) => {
            let mut args = json_body(req)?;
            let db = &service.sources(&mut args, false).map_err(|e| (400, e))?;
            let (format, mime) = if *op == "export.csv" {
                (Format::Csv, "text/csv; charset=utf-8")
            } else {
                (Format::GeoJson, "application/geo+json")
            };
            Ok((
                export(db, &args, format).map_err(|e| (400, e))?.into(),
                mime,
            ))
        }
        (Method::Post, ["api", op @ ("coverage.pdf" | "coverage.svg" | "coverage.json")]) => {
            let body = json_body(req)?;
            let mime = match *op {
                "coverage.pdf" => "application/pdf",
                "coverage.svg" => "image/svg+xml",
                _ => "application/json",
            };
            let result = service
                .maps
                .get_or_render(format!("{op}:{body}"), || {
                    let args: render::SeriesRequest =
                        serde_json::from_value(body).map_err(|e| e.to_string())?;
                    let series = args.calculate(db, |spec| service.derived(spec))?;
                    match *op {
                        "coverage.pdf" => series.pdf(db),
                        "coverage.svg" => series.svg(db),
                        _ => serde_json::to_vec(&series).map_err(|e| e.to_string()),
                    }
                })
                .map_err(|e| (400, e))?;
            Ok((result, mime))
        }
        (
            Method::Post,
            ["api", op @ ("map.png" | "map.jpg" | "map.jpeg" | "overlay.png" | "print.svg" | "print.pdf"
            | "legend" | "map-info" | "print-info")],
        ) => {
            let mut body = json_body(req)?;
            let mime = match *op {
                "legend" | "map-info" | "print-info" => "application/json",
                "print.pdf" => "application/pdf",
                "map.png" | "overlay.png" => "image/png",
                "map.jpg" | "map.jpeg" => "image/jpeg",
                _ => "image/svg+xml",
            };
            // Capture the raw analysis specification before sources() removes it.
            let key = format!("{op}:{body}");
            let result = service
                .maps
                .get_or_render(key, || {
                    let db = &service.sources(&mut body, true)?;
                    let args = serde_json::from_value(body).map_err(|e| e.to_string())?;
                    match *op {
                        "print-info" => serde_json::to_vec(&render::inspect_print(db, &args)?)
                            .map_err(|e| e.to_string()),
                        "map-info" => serde_json::to_vec(&render::inspect(db, &args)?)
                            .map_err(|e| e.to_string()),
                        "legend" => serde_json::to_vec(&render::legend(db, &args)?)
                            .map_err(|e| e.to_string()),
                        "print.pdf" => render::pdf(db, &args),
                        "map.png" => render::image(db, &args),
                        "map.jpg" | "map.jpeg" => render::raster(db, &args, render::Raster::Jpeg),
                        "overlay.png" => render::overlay(db, &args),
                        _ => render::print_map(db, &args),
                    }
                })
                .map_err(|e| (400, e))?;
            Ok((result, mime))
        }
        (Method::Get, _) => {
            // Only ship the client and its local dependencies, independent of
            // the working directory's other data, documentation and test files.
            let mime = match path.as_str() {
                "/" | "/index.html" => "text/html; charset=utf-8",
                "/app.css" | "/vendor/leaflet.css" => "text/css; charset=utf-8",
                "/app.js"
                | "/core.js"
                | "/cartography.js"
                | "/basemap.js"
                | "/painter.js"
                | "/layers.js"
                | "/search.js"
                | "/pick.js"
                | "/toolbox.js"
                | "/results.js"
                | "/elevation.js"
                | "/analysis.js"
                | "/sketch.js"
                | "/gestures.js"
                | "/symbols.js"
                | "/export.js"
                | "/vendor/leaflet.js"
                | "/vendor/supercluster.js" => "application/javascript; charset=utf-8",
                "/logo.svg" | "/icons.svg" | "/skyline.svg" => "image/svg+xml",
                "/geo/context.json" => "application/json",
                "/geo/relief.bin" => "application/octet-stream",
                "/vendor/inter.woff2" => "font/woff2",
                "/vendor/LICENSE"
                | "/vendor/INTER-LICENSE"
                | "/vendor/LUCIDE-LICENSE"
                | "/vendor/KDBUSH-LICENSE"
                | "/vendor/SUPERCLUSTER-LICENSE" => "text/plain; charset=utf-8",
                _ => return Err((404, "资源不存在".into())),
            };
            let file = if path == "/" {
                "web/index.html".into()
            } else {
                format!("web{path}")
            };
            Ok((
                fs::read(file).map_err(|e| (500, e.to_string()))?.into(),
                mime,
            ))
        }
        _ => Err((404, "资源不存在".into())),
    }
}
fn serve(mut req: Request, service: &Service) {
    let (status, bytes, mime) = match route(&mut req, service) {
        Ok((b, m)) => (200, b, m),
        Err((code, msg)) => (
            code,
            json!({"error":msg}).to_string().into_bytes().into(),
            "application/json",
        ),
    };
    transport::respond(req, status, bytes, mime);
}
fn main() -> Result<()> {
    let data = std::env::var_os("ATLAS_DATA").unwrap_or_else(|| "data".into());
    let db = open(data)?;
    if let Some(command) = std::env::args().nth(1) {
        if command != "query" {
            return Err("用法：salt-lake-atlas [query JSON]".into());
        }
        let args = std::env::args().nth(2).ok_or("缺少查询 JSON")?;
        println!(
            "{}",
            query(
                &db,
                &serde_json::from_str(&args).map_err(|e| e.to_string())?
            )?
        );
        return Ok(());
    }
    let addr = std::env::var("ATLAS_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let server = Server::http(&addr).map_err(|e| e.to_string())?;
    println!("Salt Lake Atlas · http://{addr}");
    let service = Service::new(db);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for r in server.incoming_requests() {
                    serve(r, &service)
                }
            });
        }
    });
    Ok(())
}
