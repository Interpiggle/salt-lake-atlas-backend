//! Generate the course maps directly from the Rust library, without an HTTP server.
//! Run with cargo run --release --locked --example atlas_export -- ./atlas-demo
use salt_lake_atlas::{analyze, open, render};
use std::{env, error::Error, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let out = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("请提供一个新的输出目录，例如 ./atlas-demo")?;
    if out.exists() {
        return Err("输出目录已存在，请指定新目录以保留已有文件".into());
    }
    let db = open(env::var_os("ATLAS_DATA").unwrap_or_else(|| "data".into()))?;
    let spec: render::SeriesRequest = serde_json::from_str(include_str!("park-distances.json"))?;
    let report = spec.calculate(&db, |value| {
        let analysis = serde_json::from_value(value).map_err(|e| e.to_string())?;
        analyze(&db, &analysis)
    })?;
    let print = |request: &str| -> Result<Vec<u8>, Box<dyn Error>> {
        let map: render::MapRequest = serde_json::from_str(request)?;
        Ok(render::pdf(&db, &map)?)
    };
    let files = [
        ("park-distances.json", serde_json::to_vec_pretty(&report)?),
        ("pdf/park-distances.pdf", report.pdf(&db)?),
        (
            "pdf/park-coverage.pdf",
            print(include_str!("coverage-comparison.json"))?,
        ),
        (
            "pdf/street-atlas.pdf",
            print(include_str!("street-atlas.json"))?,
        ),
    ];
    fs::create_dir(&out)?;
    fs::create_dir(out.join("pdf"))?;
    for (name, data) in files {
        let path = out.join(name);
        fs::write(&path, data)?;
        println!("{}", path.display());
    }
    Ok(())
}
