use crate::Result;
use geo::{
    Bearing, BoundingRect, Coord, Densify, Destination, Distance, Euclidean, Geodesic,
    GeodesicArea, Geometry, Length, LineString, MapCoords, Point, Polygon, Rect, Validation,
};
use geos::Geom;
use serde_json::{json, Value};
/// Broad phase for a geodesic search. 109 km per degree is below the
/// meridional rate everywhere on WGS84. Use the most poleward latitude
/// reachable along a path of this length for the longitude bound. A window
/// touching a pole or crossing the date line falls back to the full index.
pub(crate) fn expanded(bounds: Rect, meters: f64) -> Option<Rect> {
    let dy = meters / 109_000.;
    let south = bounds.min().y - dy;
    let north = bounds.max().y + dy;
    let latitude = south.abs().max(north.abs());
    if latitude >= 90. {
        return None;
    }
    let dx = dy / latitude.to_radians().cos();
    let west = bounds.min().x - dx;
    let east = bounds.max().x + dx;
    if west < -180. || east > 180. {
        return None;
    }
    Some(Rect::new((west, south), (east, north)))
}

pub(crate) fn point(v: &Value) -> Result<Point> {
    if !v.as_array().is_some_and(|a| a.len() == 2) {
        return Err("坐标应为两项数组 [经度,纬度]".into());
    }
    let x = v[0].as_f64().ok_or("需要经度")?;
    let y = v[1].as_f64().ok_or("需要纬度")?;
    if x.abs() > 180. || y.abs() > 90. {
        return Err("坐标越界".into());
    }
    Ok(Point::new(x, y))
}
pub(crate) fn path_geometry(args: &Value) -> Result<Geometry> {
    let points = args["vertices"]
        .as_array()
        .filter(|v| (2..=512).contains(&v.len()))
        .ok_or("需要 2–512 个顶点")?;
    let line: LineString = points.iter().map(point).collect::<Result<Vec<_>>>()?.into();
    if line.0.windows(2).all(|p| p[0] == p[1]) {
        return Err("路径至少需要两个不同顶点".into());
    }
    if args["closed"] == true {
        let polygon = Polygon::new(line, vec![]);
        if !polygon.is_valid() {
            return Err("多边形无效".into());
        }
        Ok(polygon.into())
    } else {
        Ok(line.into())
    }
}

pub(crate) fn measure(args: &Value) -> Result<Value> {
    match path_geometry(args)? {
        Geometry::LineString(line) => {
            if let Some(count) = args.get("sampleCount") {
                let n = count
                    .as_u64()
                    .filter(|v| (2..=512).contains(v))
                    .ok_or("sampleCount 应为 2–512 的整数")?;
                return sampled_path(&line, n as usize);
            }
            Ok(json!({"meters":Geodesic.length(&line)}))
        }
        Geometry::Polygon(p) => Ok(
            json!({"meters":Geodesic.length(p.exterior()),"square_meters":p.geodesic_area_signed().abs()}),
        ),
        _ => unreachable!(),
    }
}

// Equal distances along the WGS84 path. Walk the segments once and keep
// the endpoints exact, including when vertices repeat or cross the date line.
fn sampled_path(line: &LineString, count: usize) -> Result<Value> {
    let mut total = 0.;
    let mut segments = Vec::with_capacity(line.0.len() - 1);
    for pair in line.0.windows(2) {
        let (a, b) = (Point(pair[0]), Point(pair[1]));
        let length = Geodesic.distance(a, b);
        if length > 0. {
            segments.push((total, a, Geodesic.bearing(a, b)));
            total += length;
        }
    }
    if segments.is_empty() {
        return Err("路径长度应大于零".into());
    }
    let mut samples = Vec::with_capacity(count);
    let mut current = 0;
    samples.push([line.0[0].x, line.0[0].y]);
    for i in 1..count - 1 {
        let d = total * i as f64 / (count - 1) as f64;
        while current + 1 < segments.len() && segments[current + 1].0 <= d {
            current += 1;
        }
        let (offset, origin, bearing) = segments[current];
        let p = Geodesic.destination(origin, bearing, d - offset);
        samples.push([p.x(), p.y()]);
    }
    let last = line.0[line.0.len() - 1];
    samples.push([last.x, last.y]);
    Ok(json!({"meters":total, "samples":samples}))
}

// Center an azimuthal equidistant projection on the drawn geometry for local buffering.
pub(crate) fn path_buffer(args: &Value) -> Result<Geometry> {
    let g = path_geometry(args)?;
    buffer_geometry(&g, args)
}

/// Azimuthal equidistant projection for local work in meters.
pub(crate) struct LocalFrame(pub Point);

impl LocalFrame {
    pub(crate) fn project(&self, c: Coord) -> Coord {
        let p = Point::from(c);
        let angle = Geodesic.bearing(self.0, p).to_radians();
        let distance = Geodesic.distance(self.0, p);
        Coord {
            x: distance * angle.sin(),
            y: distance * angle.cos(),
        }
    }
    pub(crate) fn unproject(&self, c: Coord) -> Coord {
        Geodesic
            .destination(self.0, c.x.atan2(c.y).to_degrees(), c.x.hypot(c.y))
            .0
    }
}

pub(crate) fn buffer_geometry(g: &Geometry, args: &Value) -> Result<Geometry> {
    let meters = args["meters"]
        .as_f64()
        .filter(|x| (1.0..=50000.0).contains(x))
        .ok_or("半径范围为 1–50000 米")?;
    let shape = buffer_shape(g, meters)?;
    Geometry::try_from(shape).map_err(|e| e.to_string())
}

/// Project each source separately. Thirty segments per quadrant match the
/// 120-vertex point buffers used by the query and graphics APIs.
pub(crate) fn buffer_shape(g: &Geometry, meters: f64) -> Result<geos::Geometry> {
    let frame = LocalFrame(g.bounding_rect().ok_or("空几何")?.center().into());
    let local = g.map_coords(|c| frame.project(c));
    let expanded = geos::Geometry::try_from(&local)
        .and_then(|shape| shape.buffer(meters, 30))
        .map_err(|e| e.to_string())?;
    expanded
        .transform_xy(|x, y| {
            let point = frame.unproject(Coord { x, y });
            Ok::<_, geos::Error>((point.x, point.y))
        })
        .map_err(|e| e.to_string())
}

pub(crate) fn polygon(args: &Value) -> Result<Option<Geometry>> {
    if ["polygon", "bbox", "center"]
        .iter()
        .filter(|k| !args[**k].is_null())
        .count()
        > 1
    {
        return Err("只能指定一个空间范围".into());
    }
    for key in ["polygon", "bbox", "center"] {
        if !args[key].is_null() && !args[key].is_array() {
            return Err(format!("{key} 必须为数组"));
        }
    }
    if let Some(coords) = args["polygon"].as_array() {
        if !(3..=512).contains(&coords.len()) {
            return Err("多边形需要 3–512 个顶点".into());
        }
        let ring: LineString = coords.iter().map(point).collect::<Result<Vec<_>>>()?.into();
        let p = Polygon::new(ring, vec![]);
        if !p.is_valid() {
            return Err("多边形无效，请避免自交或共线".into());
        }
        return Ok(Some(p.into()));
    }
    if !args["center"].is_null() {
        let center = point(&args["center"])?;
        let radius = args["meters"]
            .as_f64()
            .filter(|x| *x >= 1. && *x <= 50000.)
            .ok_or("半径范围为 1–50000 米")?;
        let ring: LineString = (0..120)
            .map(|i| Geodesic.destination(center, i as f64 * 3., radius))
            .collect();
        return Ok(Some(Polygon::new(ring, vec![]).into()));
    }
    if let Some(b) = args["bbox"].as_array() {
        if b.len() != 4 {
            return Err("bbox 需要四个数值".into());
        }
        let a = point(&json!([b[0], b[1]]))?;
        let z = point(&json!([b[2], b[3]]))?;
        if a.x() >= z.x() || a.y() >= z.y() {
            return Err("范围无效".into());
        }
        return Ok(Some(Rect::new(a, z).to_polygon().into()));
    }
    Ok(None)
}
// Overlay edges are linear in geographic coordinates. Subdivide long edges
// before ellipsoidal integration so inserting a clip vertex will not change
// the meaning of the original edge. Bound work on extents larger than the city.
fn polygon_area(p: &Polygon) -> f64 {
    let Some(bounds) = p.bounding_rect() else {
        return 0.;
    };
    let step = (bounds.width().max(bounds.height()) / 1024.).max(0.0005);
    Euclidean.densify(p, step).geodesic_area_signed().abs()
}

pub(crate) fn area(g: &Geometry) -> f64 {
    match g {
        Geometry::Polygon(p) => polygon_area(p),
        Geometry::MultiPolygon(m) => m.iter().fold(0., |sum, p| sum + polygon_area(p)),
        _ => 0.,
    }
}

pub(crate) fn line_meters(g: &Geometry) -> f64 {
    match g {
        Geometry::LineString(line) => Geodesic.length(line),
        Geometry::MultiLineString(lines) => lines.iter().map(|l| Geodesic.length(l)).sum(),
        Geometry::GeometryCollection(parts) => parts.iter().map(line_meters).sum(),
        _ => 0.,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::Intersects;
    #[test]
    fn buffer_radius_is_in_ground_meters() {
        let p = Point::new(-111.89, 40.76);
        let region = polygon(&json!({"center":[p.x(),p.y()],"meters":500}))
            .unwrap()
            .unwrap();
        for bearing in [0., 45., 90., 180., 270.] {
            assert!(region.intersects(&Geodesic.destination(p, bearing, 495.)));
            assert!(!region.intersects(&Geodesic.destination(p, bearing, 505.)));
        }
    }
    #[test]
    fn line_buffer_uses_segments_between_vertices() {
        let region =
            path_buffer(&json!({"vertices":[[-111.9,40.76],[-111.88,40.76]],"meters":100}))
                .unwrap();
        assert!(region.intersects(&Point::new(-111.89, 40.7605)));
        assert!(!region.intersects(&Point::new(-111.89, 40.762)));
    }
    #[test]
    fn reject_crossing_ring_and_negative_radius() {
        assert!(polygon(&json!({"polygon":[[0,0],[1,1],[1,0],[0,1]]})).is_err());
        assert!(polygon(&json!({"center":[0,0],"meters":-1})).is_err());
    }
    #[test]
    fn local_area_does_not_depend_on_drawing_direction() {
        let mut vertices = vec![
            [-111.90, 40.75],
            [-111.89, 40.75],
            [-111.89, 40.76],
            [-111.90, 40.76],
        ];
        let forward = measure(&json!({"vertices":vertices,"closed":true})).unwrap();
        vertices.reverse();
        let backward = measure(&json!({"vertices":vertices,"closed":true})).unwrap();
        for result in [forward, backward] {
            let area = result["square_meters"].as_f64().unwrap();
            assert!((area - 937765.37).abs() < 0.02)
        }
    }
    #[test]
    fn length_agrees_with_equatorial_degree() {
        let v = measure(&json!({"vertices":[[0,0],[1,0]]})).unwrap();
        assert!((v["meters"].as_f64().unwrap() - 111319.49).abs() < 0.1);
    }

    #[test]
    fn sample_chainage_follows_the_bend_and_skips_repeated_vertices() {
        let req = json!({"vertices":[[0.,0.],[1.,0.],[1.,0.],[1.,0.25]],"sampleCount":6});
        let response = measure(&req).unwrap();
        let line = response["samples"].as_array().unwrap();
        assert_eq!(line.len(), 6);
        assert_eq!(line[0], json!([0., 0.]));
        assert_eq!(line[5], json!([1., 0.25]));
        let step = response["meters"].as_f64().unwrap() / 5.;
        for (i, sample) in line.iter().enumerate().take(5) {
            let p = point(sample).unwrap();
            assert!(p.y().abs() < 1e-8);
            assert!((Geodesic.distance(Point::new(0., 0.), p) - i as f64 * step).abs() < 0.001);
        }
        for count in [0, 1, 513] {
            assert!(measure(&json!({"vertices":[[0.,0.],[1.,1.]],"sampleCount":count})).is_err());
        }
        let date_line =
            measure(&json!({"vertices":[[179.,0.],[-179.,0.]],"sampleCount":3})).unwrap();
        assert!((point(&date_line["samples"][1]).unwrap().x().abs() - 180.).abs() < 1e-8);
    }
}

#[cfg(test)]
mod bounds_tests {
    use super::*;
    use geo::Intersects;
    #[test]
    fn broad_phase_contains_every_geodesic_bearing() {
        for latitude in [-80., -10., 0., 40.76, 80.] {
            let p = Point::new(-111.89, latitude);
            for m in [1., 60., 500., 50_000.] {
                let r = expanded(Rect::new(p, p), m).unwrap();
                for angle in (0..360).step_by(3) {
                    assert!(r.intersects(&Geodesic.destination(p, angle as f64, m)));
                }
            }
        }
        for p in [Point::new(179.99, 30.), Point::new(10., -89.9)] {
            assert!(expanded(Rect::new(p, p), 50_000.).is_none());
        }
    }
}
