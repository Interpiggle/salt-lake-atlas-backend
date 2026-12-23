//! Symbol sizes use logical pixels, including high-DPI print layouts.
use super::View;
use crate::graphics::{Mark, Marker, Pattern, StrokeStyle};
use geo::Geometry;
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, SpreadMode, Stroke, StrokeDash,
    Transform,
};

fn pattern(kind: Pattern, [r, g, b]: [u8; 3], factor: f32) -> Pixmap {
    let n = (10. * factor).round().max(5.) as u32;
    let mut tile = Pixmap::new(n, n).unwrap();
    for (i, p) in tile.pixels_mut().iter_mut().enumerate() {
        let x = (i as u32 % n) as f32 * 10. / n as f32;
        let y = (i as u32 / n) as f32 * 10. / n as f32;
        let slash = (x + y) % 10. < 1.35;
        let ink = match kind {
            Pattern::Hatch => slash,
            Pattern::Cross => slash || (10. + x - y) % 10. < 1.35,
            Pattern::Horizontal => y < 1.35,
            Pattern::Vertical => x < 1.35,
            Pattern::Dots => (x - 5.).hypot(y - 5.) <= 1.65,
            _ => false,
        };
        *p = Color::from_rgba8(r, g, b, if ink { 192 } else { 25 })
            .premultiply()
            .to_color_u8();
    }
    tile
}
pub(super) fn paint(canvas: &mut Pixmap, view: &View, mark: &Mark<'_>) {
    let s = mark.style;
    let factor = view.dpr as f32;
    let mut b = PathBuilder::new();
    let point = matches!(mark.geometry, Geometry::Point(_));
    let line = matches!(mark.geometry, Geometry::LineString(_));
    match &mark.geometry {
        Geometry::Point(p) => {
            let (x, y) = view.pixel(p.0);
            let r = s.size * factor / 2.;
            let coords: &[(f32, f32)] = match s.marker {
                Marker::Circle => {
                    b.push_circle(x, y, r);
                    &[]
                }
                Marker::Square => &[(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)],
                Marker::Diamond => &[(0., -1.), (1., 0.), (0., 1.), (-1., 0.)],
                Marker::Triangle => &[(0., -1.), (1., 1.), (-1., 1.)],
                Marker::Cross => &[
                    (-0.32, -1.),
                    (0.32, -1.),
                    (0.32, -0.32),
                    (1., -0.32),
                    (1., 0.32),
                    (0.32, 0.32),
                    (0.32, 1.),
                    (-0.32, 1.),
                    (-0.32, 0.32),
                    (-1., 0.32),
                    (-1., -0.32),
                    (-0.32, -0.32),
                ],
            };
            if let Some((first, rest)) = coords.split_first() {
                b.move_to(x + first.0 * r, y + first.1 * r);
                for (dx, dy) in rest {
                    b.line_to(x + dx * r, y + dy * r)
                }
                b.close();
            }
        }
        Geometry::LineString(l) => view.path(&mut b, l, false),
        Geometry::Polygon(p) => view.polygon(&mut b, p),
        _ => return,
    }
    let Some(path) = b.finish() else { return };
    if !line && (point || s.fill != Pattern::None) {
        let tile;
        let mut paint = Paint::default();
        let [r, g, b] = s.color;
        if point || s.fill == Pattern::Solid {
            paint.set_color_rgba8(r, g, b, if point { 255 } else { 64 });
        } else {
            tile = pattern(s.fill, s.color, factor);
            paint.shader = tiny_skia::Pattern::new(
                tile.as_ref(),
                SpreadMode::Repeat,
                FilterQuality::Nearest,
                1.,
                Transform::identity(),
            );
        }
        canvas.fill_path(
            &path,
            &paint,
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
    }
    let mut ink = Paint::default();
    let [r, g, b] = if line {
        s.color
    } else {
        s.outline.unwrap_or(if point { [255; 3] } else { s.color })
    };
    ink.set_color_rgba8(r, g, b, 255);
    let unit = factor * s.width.max(2.);
    let dash = match if point { StrokeStyle::Solid } else { s.stroke } {
        StrokeStyle::Solid => None,
        StrokeStyle::Dash => StrokeDash::new(vec![4. * unit, 2. * unit], 0.),
        StrokeStyle::Dot => StrokeDash::new(vec![unit, 1.6 * unit], 0.),
        StrokeStyle::DashDot => StrokeDash::new(vec![4. * unit, 1.5 * unit, unit, 1.5 * unit], 0.),
    };
    let stroke = Stroke {
        width: if point {
            1.6 * factor
        } else {
            s.width * factor
        },
        dash,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    canvas.stroke_path(&path, &ink, &stroke, Transform::identity(), None);
}
