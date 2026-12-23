//! Nearest locations on WGS84 point, line and polygon features in the city catalog.
use crate::{catalog::Item, Layer, Result};
use geo::{
    lines_iter::LinesIter, CoordsIter, Distance, Geodesic, Geometry, Intersects, Line, Point, Rect,
};
use std::cmp::Ordering;

#[derive(Clone, Copy)]
pub(crate) struct Location {
    pub point: Point,
    pub meters: f64,
}

fn at(center: Point, point: Point) -> Location {
    Location {
        point,
        meters: Geodesic.distance(center, point),
    }
}

// Lower bound from the spherical chord, using a radius below both WGS84 radii
// of curvature. Separate latitude and longitude minima need not coincide.
fn lower_bound(center: Point, bounds: Rect) -> f64 {
    let (lo, hi) = (bounds.min(), bounds.max());
    let dy = (center.y() - center.y().clamp(lo.y, hi.y)).abs();
    let dx = (center.x() - center.x().clamp(lo.x, hi.x)).abs();
    let dx = dx.min(360. - (center.x() - lo.x).abs().max((center.x() - hi.x).abs()));
    let min_cos = lo.y.abs().max(hi.y.abs()).to_radians().cos();
    let lat = (dy.to_radians() * 0.5).sin();
    let lon = (dx.to_radians() * 0.5).sin();
    2.0 * 6_300_000.0 * (lat * lat + center.y().to_radians().cos() * min_cos * lon * lon).sqrt()
}

// Minimize ellipsoidal distance along a GeoJSON segment, linear in longitude
// and latitude. Endpoints are tested explicitly so shared vertices tie exactly.
fn segment(center: Point, line: Line) -> Location {
    let mut best = at(center, line.start.into());
    let end = at(center, line.end.into());
    if end.meters < best.meters {
        best = end;
    }
    let delta = line.end - line.start;
    let evaluate = |t: f64| at(center, (line.start + delta * t).into());
    let (mut lo, mut hi) = (0., 1.);
    let ratio = 0.618_033_988_749_894_9;
    let mut left = evaluate(1. - ratio);
    let mut right = evaluate(ratio);
    let extent = delta.x.hypot(delta.y) * 112_000.;
    while (hi - lo) * extent > 0.0001 {
        if left.meters < right.meters {
            hi = lo + ratio * (hi - lo);
            right = left;
            left = evaluate(hi - ratio * (hi - lo));
        } else {
            lo = hi - ratio * (hi - lo);
            left = right;
            right = evaluate(lo + ratio * (hi - lo));
        }
    }
    for interior in [left, right] {
        if interior.meters < best.meters {
            best = interior;
        }
    }
    best
}

fn nearest_line(center: Point, lines: impl Iterator<Item = Line>) -> Option<Location> {
    let mut best: Option<Location> = None;
    for line in lines {
        if best
            .is_some_and(|near| lower_bound(center, Rect::new(line.start, line.end)) >= near.meters)
        {
            continue;
        }
        let location = segment(center, line);
        if best.is_none_or(|near| location.meters < near.meters) {
            best = Some(location);
        }
    }
    best
}

fn closest(center: Point, geometry: &Geometry) -> Option<Location> {
    if geometry.intersects(&center) {
        return Some(Location {
            point: center,
            meters: 0.,
        });
    }
    match geometry {
        Geometry::Point(p) => Some(at(center, *p)),
        Geometry::MultiPoint(points) => points
            .iter()
            .map(|p| at(center, *p))
            .min_by(|a, b| a.meters.total_cmp(&b.meters)),
        Geometry::LineString(l) => nearest_line(center, l.lines_iter()),
        Geometry::MultiLineString(l) => nearest_line(center, l.lines_iter()),
        Geometry::Polygon(p) => nearest_line(center, p.lines_iter()),
        Geometry::MultiPolygon(p) => nearest_line(center, p.lines_iter()),
        Geometry::GeometryCollection(c) => c
            .iter()
            .filter_map(|g| closest(center, g))
            .min_by(|a, b| a.meters.total_cmp(&b.meters)),
        _ => None,
    }
}

pub(crate) struct Neighbor<'a> {
    pub item: &'a Item,
    pub location: Location,
}

fn compare(a: &Neighbor, b: &Neighbor) -> Ordering {
    a.location
        .meters
        .total_cmp(&b.location.meters)
        .then_with(|| a.item.id().cmp(&b.item.id()))
}

/// Unfiltered nearest requests use precomputed whole-layer category totals.
/// Stop once the current search window is guaranteed to contain the complete
/// page (including distance ties). The full ranking remains the fallback.
pub(crate) fn indexed(rows: &Layer, center: Point, wanted: usize) -> Result<Vec<Neighbor<'_>>> {
    if wanted == 0 {
        return Ok(Vec::new());
    }
    if wanted < rows.len() / 4 {
        for radius in [60., 240., 960., 3840., 15360.] {
            let Some(rect) = crate::spatial::expanded(Rect::new(center, center), radius) else {
                break;
            };
            if rows.inside(rect) {
                break;
            }
            let subset: Vec<_> = rows.candidates(Some(rect)).collect();
            if subset.len() < wanted {
                continue;
            }
            let (page, _) = rank(subset, center, None, wanted)?;
            if page.last().is_some_and(|n| n.location.meters <= radius) {
                return Ok(page);
            }
        }
    }
    rank(rows.candidates(None).collect(), center, None, wanted).map(|p| p.0)
}

/// Rank the requested page while retaining the full population for category counts.
pub(crate) fn rank(
    items: Vec<&Item>,
    center: Point,
    cap: Option<f64>,
    wanted: usize,
) -> Result<(Vec<Neighbor<'_>>, Vec<&Item>)> {
    if cap.is_none() && wanted == 0 {
        return Ok((Vec::new(), items));
    }
    let mut candidates: Vec<_> = items
        .iter()
        .map(|&item| (lower_bound(center, item.bounds), item))
        .filter(|(d, _)| cap.is_none_or(|m| *d <= m))
        .collect();
    candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut hits: Vec<Neighbor> = Vec::new();
    let mut population = Vec::new();
    let mut stop = if wanted == 0 { 0. } else { f64::INFINITY };
    for (lower, item) in candidates {
        if lower > stop || wanted == 0 {
            let Some(radius) = cap else {
                break;
            };
            // A vertex inside the radius proves membership. A vertex outside
            // proves nothing about a crossing segment or an enclosing polygon.
            if item
                .geometry
                .coords_iter()
                .next()
                .is_some_and(|c| Geodesic.distance(center, c.into()) <= radius)
            {
                population.push(item);
                continue;
            }
        }
        let location = closest(center, &item.geometry).ok_or("无法计算空几何的距离")?;
        if cap.is_some_and(|radius| location.meters > radius) {
            continue;
        }
        if cap.is_some() {
            population.push(item);
        }
        if location.meters <= stop && wanted > 0 {
            hits.push(Neighbor { item, location });
            if hits.len() == wanted {
                stop = hits.iter().map(|v| v.location.meters).fold(0., f64::max);
            }
        }
    }
    hits.sort_unstable_by(compare);
    hits.truncate(wanted);
    Ok((hits, if cap.is_some() { population } else { items }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{point, polygon};
    #[test]
    fn hole_is_outside_and_surface_has_zero_distance() {
        let shape: Geometry = polygon!(
            exterior: [(x:-111.93,y:40.70),(x:-111.84,y:40.70),(x:-111.84,y:40.8),(x:-111.93,y:40.8)],
            interiors:[[(x:-111.91,y:40.73),(x:-111.88,y:40.73),(x:-111.88,y:40.77),(x:-111.91,y:40.77)]]
        ).into();
        let p = point!(x:-111.90,y:40.75);
        let result = closest(p, &shape).unwrap();
        assert!((result.point.x() + 111.91).abs() < 1e-12);
        assert!((result.meters - 844.5).abs() < 1.);
        let inside = point!(x:-111.92,y:40.75);
        assert_eq!(closest(inside, &shape).unwrap().meters, 0.);
    }
    #[test]
    fn projection_can_land_inside_a_segment_or_at_a_vertex() {
        let line = Line::new((-111.90, 40.74), (-111.90, 40.76));
        let p = segment(point!(x:-111.89,y:40.75), line);
        assert!((p.point.y() - 40.75).abs() < 0.000001);
        let q = segment(point!(x:-111.89,y:40.70), line);
        assert_eq!(q.point.0, line.start);
    }
}
