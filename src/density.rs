//! Repeatable, area-weighted samples inside a city-scale polygon, excluding holes.
use geo::{Area, Geometry, MultiPoint, Point, Polygon, TriangulateEarcut};

pub(crate) fn points(geometry: &Geometry, count: usize, seed: u64) -> MultiPoint {
    let mut result = Vec::with_capacity(count);
    if count == 0 {
        return MultiPoint(result);
    }
    let mut triangles = Vec::new();
    let mut area = 0.;
    let mut add = |polygon: &Polygon| {
        for t in polygon.earcut_triangles_iter() {
            let weight = t.unsigned_area();
            if weight > 0. {
                area += weight;
                triangles.push((area, t));
            }
        }
    };
    match geometry {
        Geometry::Polygon(p) => add(p),
        Geometry::MultiPolygon(polygons) => polygons.iter().for_each(add),
        _ => return MultiPoint(result),
    }
    if triangles.is_empty() {
        return MultiPoint(result);
    }
    // SplitMix64 with one stream per source feature keeps point locations stable across views.
    let mut state = seed;
    let mut uniform = || {
        state = state.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        ((z ^ (z >> 31)) >> 11) as f64 / ((1u64 << 53) as f64)
    };
    for _ in 0..count {
        let target = uniform() * area;
        let idx = triangles
            .partition_point(|(end, _)| *end <= target)
            .min(triangles.len() - 1);
        let t = &triangles[idx].1;
        let (a, b, c) = (t.v1(), t.v2(), t.v3());
        let s = uniform().sqrt();
        let u = uniform();
        result.push(Point::from(
            a + (b - a) * (s * (1. - u)) + (c - a) * (s * u),
        ));
    }
    MultiPoint(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{polygon, Contains, MultiPolygon};
    #[test]
    fn samples_respect_holes_components_and_seed() {
        let p = polygon!(exterior:[(x:0.,y:0.),(x:10.,y:0.),(x:10.,y:10.),(x:0.,y:10.)],
            interiors:[[(x:2.,y:2.),(x:8.,y:2.),(x:8.,y:8.),(x:2.,y:8.)]]);
        let q = polygon![(x:20.,y:0.),(x:28.,y:0.),(x:28.,y:8.),(x:20.,y:8.)];
        let g: Geometry = MultiPolygon(vec![p, q.clone()]).into();
        let drawn = points(&g, 1000, 17);
        assert_eq!(drawn.0.len(), 1000);
        assert!(drawn.iter().all(|p| g.contains(p)));
        assert!((400..600).contains(&drawn.iter().filter(|p| q.contains(*p)).count()));
        assert_eq!(drawn, points(&g, 1000, 17));
        assert_ne!(drawn, points(&g, 1000, 18));
    }
}
