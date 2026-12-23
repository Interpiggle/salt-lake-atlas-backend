//! Import the six Salt Lake City course layers from UGRC and TIGER GeoPackages.
use geos::{DimensionType, GeoJSONWriter, Geom, Geometry, GeometryTypes};
use rusqlite::{types::ValueRef, Connection, OpenFlags, Row};
use serde_json::{json, Map, Value};
use std::{
    env, fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn source(dir: &Path, prefix: &str, suffix: &str) -> Result<PathBuf> {
    let mut matches = vec![];
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(prefix) && s.ends_with(suffix))
        {
            matches.push(path)
        }
    }
    if matches.len() != 1 {
        return Err(format!(
            "需要唯一的 {prefix}*{suffix}，实际找到 {} 个",
            matches.len()
        )
        .into());
    }
    Ok(matches.remove(0))
}
fn open(path: &Path, table: &str, srs: i32) -> Result<Connection> {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let actual: i32 = c.query_row(
        "SELECT srs_id FROM gpkg_geometry_columns WHERE table_name=?1",
        [table],
        |r| r.get(0),
    )?;
    if actual != srs {
        return Err(format!("{table} 坐标系 {actual}，预期 {srs}").into());
    }
    Ok(c)
}
fn geometry(blob: &[u8], srs: i32) -> Result<Geometry> {
    if blob.len() < 9 || &blob[..2] != b"GP" || blob[2] != 0 {
        return Err("GeoPackage 几何头无效".into());
    }
    let flags = blob[3];
    if flags & 0xe0 != 0 {
        return Err("不支持扩展 GeoPackage 几何".into());
    }
    let bytes = blob[4..8].try_into()?;
    let header_srs = if flags & 1 == 1 {
        i32::from_le_bytes(bytes)
    } else {
        i32::from_be_bytes(bytes)
    };
    if header_srs != srs {
        return Err("要素坐标系与图层定义不一致".into());
    }
    let extra = [0, 32, 48, 48, 64]
        .get(((flags >> 1) & 7) as usize)
        .ok_or("未知几何外包矩形编码")?;
    let wkb = blob
        .get(8 + extra..)
        .filter(|b| !b.is_empty())
        .ok_or("几何记录不完整")?;
    Ok(Geometry::new_from_wkb(wkb)?)
}
fn read_geometry(r: &Row, col: usize, srs: i32) -> Result<Geometry> {
    geometry(r.get_ref(col)?.as_blob()?, srs)
}
const EARTH_RADIUS: f64 = 6378137.;
fn to_wgs(x: f64, y: f64) -> geos::GResult<(f64, f64)> {
    Ok((
        (x / EARTH_RADIUS).to_degrees(),
        (y / EARTH_RADIUS).sinh().atan().to_degrees(),
    ))
}
fn to_web(x: f64, y: f64) -> geos::GResult<(f64, f64)> {
    Ok((
        EARTH_RADIUS * x.to_radians(),
        EARTH_RADIUS * y.to_radians().tan().asinh(),
    ))
}
fn attribute(r: &Row, i: usize) -> Result<Value> {
    Ok(match r.get_ref(i)? {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(x) => json!(x),
        ValueRef::Real(x) => json!(x),
        ValueRef::Text(t) => json!(std::str::from_utf8(t)?),
        ValueRef::Blob(_) => return Err("属性字段不应为二进制".into()),
    })
}
fn text(value: Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s),
        other => Some(other.to_string()),
    }
}

struct Output {
    file: BufWriter<fs::File>,
    encoder: GeoJSONWriter,
    count: usize,
}
impl Output {
    fn new(dir: &Path, name: &str) -> Result<Self> {
        Ok(Self {
            file: BufWriter::new(fs::File::create(dir.join(format!("{name}.ndjson")))?),
            encoder: GeoJSONWriter::new()?,
            count: 0,
        })
    }
    fn push(&mut self, g: &Geometry, properties: &Value) -> Result<()> {
        let coordinates = g.transform_xy(to_wgs)?;
        write!(
            self.file,
            "{{\"type\":\"Feature\",\"geometry\":{},\"properties\":",
            self.encoder.write(&coordinates)?
        )?;
        serde_json::to_writer(&mut self.file, properties)?;
        self.file.write_all(b"}\n")?;
        self.count += 1;
        Ok(())
    }
    fn finish(mut self, name: &str) -> Result<usize> {
        self.file.flush()?;
        if self.count == 0 {
            return Err(format!("{name} 未导出任何要素").into());
        }
        println!("{name}: {}", self.count);
        Ok(self.count)
    }
}
fn collect_dimension(
    g: &impl Geom,
    dimension: DimensionType,
    out: &mut Vec<Geometry>,
) -> Result<()> {
    if g.is_empty()? {
        return Ok(());
    }
    if g.geometry_type()? == GeometryTypes::GeometryCollection {
        for i in 0..g.get_num_geometries()? {
            collect_dimension(&g.get_geometry_n(i)?, dimension, out)?
        }
    } else if g.get_dimension()? == dimension {
        out.push(Geom::clone(g)?)
    }
    Ok(())
}
struct Spec<'a> {
    name: &'a str,
    prefix: &'a str,
    table: &'a str,
    fields: &'a [&'a str],
    dim: DimensionType,
}
fn export_layer(dir: &Path, out: &Path, city: &Geometry, spec: Spec) -> Result<usize> {
    let conn = open(&source(dir, spec.prefix, ".gpkg")?, spec.table, 3857)?;
    let table = spec.table;
    let columns = spec
        .fields
        .iter()
        .map(|col| format!("t.{col}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql=format!("SELECT t.OBJECTID,t.SHAPE,{columns} FROM {table} t JOIN rtree_{table}_SHAPE r ON t.OBJECTID=r.id WHERE r.minx<=?1 AND r.maxx>=?2 AND r.miny<=?3 AND r.maxy>=?4 ORDER BY t.OBJECTID");
    let mut stmt = conn.prepare(&sql)?;
    let mut iter = stmt.query([
        city.get_x_max()?,
        city.get_x_min()?,
        city.get_y_max()?,
        city.get_y_min()?,
    ])?;
    let prepared = city.to_prepared_geom()?;
    let mut output = Output::new(out, spec.name)?;
    while let Some(row) = iter.next()? {
        let mut g = read_geometry(row, 1, 3857)?;
        if !prepared.intersects(&g)? {
            continue;
        }
        if !prepared.covers(&g)? {
            let intersection = g.make_valid()?.intersection(city)?;
            let mut parts = vec![];
            collect_dimension(&intersection, spec.dim, &mut parts)?;
            if parts.is_empty() {
                continue;
            }
            g = Geometry::create_geometry_collection(parts)?.unary_union()?;
        }
        let id: i64 = row.get(0)?;
        let name = text(attribute(row, 2)?).unwrap_or_else(|| format!("{} {id}", spec.name));
        let category = text(attribute(row, 3)?).unwrap_or_else(|| "未分类".into());
        let mut props = json!({"id":id,"name":name,"category":category});
        for (index, field) in spec.fields.iter().enumerate().skip(2) {
            props[*field] = attribute(row, index + 2)?
        }
        output.push(&g, &props)?;
    }
    output.finish(spec.name)
}
fn export_tracts(dir: &Path, out: &Path, city: &Geometry) -> Result<usize> {
    let input = source(dir, "tlgpkg", ".gpkg.zip")?;
    let mut archive = zip::ZipArchive::new(fs::File::open(input)?)?;
    let keys: Vec<_> = archive
        .file_names()
        .filter(|name| name.ends_with(".gpkg"))
        .map(str::to_owned)
        .collect();
    if keys.len() != 1 {
        return Err("TIGER 压缩包应包含一份 GeoPackage".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(out)?;
    io::copy(&mut archive.by_name(&keys[0])?, tmp.as_file_mut())?;
    let conn = open(tmp.path(), "Census Tract", 4269)?;
    let mut stmt=conn.prepare("SELECT id,shape,NAMELSAD,GEOID FROM \"Census Tract\" WHERE COUNTYFP='035' AND STATEFP='49' ORDER BY id")?;
    let mut iter = stmt.query([])?;
    let mut output = Output::new(out, "tracts")?;
    while let Some(row) = iter.next()? {
        // In Utah the default NAD83 -> WGS84 operation used by the reference pipeline has zero offsets.
        let g = read_geometry(row, 1, 4269)?
            .transform_xy(to_web)?
            .intersection(city)?;
        if g.area()? > 0. {
            output.push(&g,&json!({"id":row.get::<_,i64>(0)?,"name":row.get::<_,String>(2)?,"category":"人口普查区","GEOID":row.get::<_,String>(3)?}))?;
        }
    }
    output.finish("tracts")
}
fn prepare(dir: &Path, destination: &Path) -> Result<()> {
    if destination.exists() {
        return Err("输出目录已存在，请指定新目录".into());
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".atlas-import-")
        .tempdir_in(parent)?;
    let out = stage.path();
    let conn = open(
        &source(dir, "UtahMunicipal", ".gpkg")?,
        "Municipalities",
        3857,
    )?;
    let blob: Vec<u8> = conn.query_row(
        "SELECT SHAPE FROM Municipalities WHERE NAME='Salt Lake City'",
        [],
        |r| r.get(0),
    )?;
    let city = geometry(&blob, 3857)?;
    let mut counts = Map::new();
    let mut boundary = Output::new(out, "boundary")?;
    boundary.push(
        &city,
        &json!({"id":1,"name":"Salt Lake City","category":"市界"}),
    )?;
    counts.insert("boundary".into(), json!(boundary.finish("boundary")?));
    for (name, prefix, table, fields, dim) in [
        (
            "parks",
            "UtahParks",
            "ParksLocal",
            &["NAME", "TYPE", "ACRES"][..],
            DimensionType::Surface,
        ),
        (
            "places",
            "OpenSource",
            "OpenSourcePlaces",
            &["name", "category", "ugrc_addr"],
            DimensionType::Point,
        ),
        (
            "roads",
            "UtahRoads",
            "Roads",
            &["FULLNAME", "CARTOCODE", "SPEED_LMT"],
            DimensionType::Curve,
        ),
        (
            "buildings",
            "Buildings",
            "Buildings",
            &["ADDRESS", "TYPE", "SRC_YEAR"],
            DimensionType::Surface,
        ),
    ] {
        let count = export_layer(
            dir,
            out,
            &city,
            Spec {
                name,
                prefix,
                table,
                fields,
                dim,
            },
        )?;
        counts.insert(name.into(), json!(count));
    }
    counts.insert("tracts".into(), json!(export_tracts(dir, out, &city)?));
    fs::write(
        out.join("manifest.json"),
        serde_json::to_vec_pretty(
            &json!({"region":"Salt Lake City","crs":"EPSG:4326","layers":counts}),
        )?,
    )?;
    fs::rename(out, destination)?;
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("用法：prepare-atlas <原始数据目录> <新输出目录>".into());
    }
    prepare(Path::new(&args[0]), Path::new(&args[1]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_envelope_is_skipped_before_wkb_decoding() {
        for big_endian in [false, true] {
            let mut packed = b"GP".to_vec();
            packed.extend([0, if big_endian { 2 } else { 3 }]);
            packed.extend(if big_endian {
                3857i32.to_be_bytes()
            } else {
                3857i32.to_le_bytes()
            });
            packed.extend([0; 32]);
            packed.extend([1, 1, 0, 0, 0]);
            packed.extend(17f64.to_le_bytes());
            packed.extend(23f64.to_le_bytes());
            let point = geometry(&packed, 3857).unwrap();
            assert_eq!((point.get_x().unwrap(), point.get_y().unwrap()), (17., 23.));
            assert!(geometry(&packed, 4326).is_err());
            assert!(geometry(&packed[..12], 3857).is_err());
        }
    }
}
