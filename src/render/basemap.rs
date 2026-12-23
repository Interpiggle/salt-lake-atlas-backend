//! Symbol hierarchy and scale-dependent generalization for background layers.
//! All thresholds are continuous 256 px XYZ zooms, independent of print DPI.
use super::{mercator_y, Item, Symbol, View};
use crate::Layer;
use geo::{orient::Direction, Geometry, MapCoords, Orient};
use rayon::prelude::*;
use serde::Deserialize;
use tiny_skia::{PathBuilder, Pixmap, PixmapMut};

#[derive(Clone, Copy, Deserialize, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Detail {
    #[default]
    Full,
    Adaptive,
}

pub(super) fn visible(key: &str, zoom: f64, detail: Detail) -> bool {
    detail == Detail::Full
        || match key {
            "buildings" => zoom >= 14.,
            "places" => zoom >= 13.,
            _ => true,
        }
}

fn street_class(item: &Item) -> usize {
    let speed = item
        .feature
        .property("SPEED_LMT")
        .and_then(|s| s.as_f64())
        .unwrap_or(0.);
    if speed >= 50. {
        2
    } else if speed >= 30. {
        1
    } else {
        0
    }
}

pub(super) fn draw_street(item: &Item, detail: Detail, zoom: f64) -> bool {
    detail == Detail::Full || zoom >= [12.5, 11., 0.][street_class(item)]
}

fn projected(item: &Item) -> &Geometry {
    item.projected.get_or_init(|| {
        // Consistent winding makes overlapping opaque footprints additive. A
        // courtyard keeps the opposite orientation and remains transparent.
        let projected = item.geometry.map_coords(|p| geo::Coord {
            x: p.x,
            y: mercator_y(p.y),
        });
        match projected {
            Geometry::Polygon(p) => p.orient(Direction::Default).into(),
            Geometry::MultiPolygon(p) => p.orient(Direction::Default).into(),
            g => g,
        }
    })
}

impl View {
    pub(super) fn zoom(&self) -> f64 {
        let z = (self.scale * 360. / (256. * self.dpr)).log2();
        // The inverse-Mercator round trip for XYZ edges may land just below
        // an integer at high zooms. Adjacent tiles must use the same symbols.
        if (z - z.round()).abs() < 1e-7 {
            z.round()
        } else {
            z
        }
    }
    fn append_projected(&self, path: &mut PathBuilder, g: &Geometry) {
        let mut append_line = |line: &geo::LineString, close: bool| {
            let n = line.0.len().saturating_sub(usize::from(close));
            for (i, p) in line.0.iter().take(n).enumerate() {
                let x = ((p.x - self.left) * self.scale) as f32;
                let y = ((self.top - p.y) * self.scale) as f32;
                if i == 0 {
                    path.move_to(x, y);
                } else {
                    path.line_to(x, y);
                }
            }
            if close {
                path.close();
            }
        };
        let mut append_area = |p: &geo::Polygon| {
            append_line(p.exterior(), true);
            for l in p.interiors() {
                append_line(l, true);
            }
        };
        match g {
            Geometry::Polygon(p) => append_area(p),
            Geometry::MultiPolygon(m) => m.iter().for_each(append_area),
            Geometry::LineString(l) => append_line(l, false),
            Geometry::MultiLineString(lines) => lines.iter().for_each(|l| append_line(l, false)),
            _ => {}
        }
    }
    // Limit the size of each scan conversion. This also bounds memory on a
    // citywide view with tens of thousands of buildings.
    fn batch(&self, canvas: &mut PixmapMut, items: &[&Item], symbol: Symbol) {
        let mut path = PathBuilder::new();
        for item in items {
            if let Geometry::Point(p) = item.geometry {
                let (x, y) = self.pixel(p.0);
                path.push_circle(x, y, symbol.radius * self.dpr as f32);
            } else {
                self.append_projected(&mut path, projected(item));
            }
            if path.len() >= 1024 {
                self.draw_path(canvas, symbol, std::mem::take(&mut path), true);
            }
        }
        self.draw_path(canvas, symbol, path, true);
    }
    pub(super) fn base_layer(
        &self,
        canvas: &mut Pixmap,
        layer: &Layer,
        key: &str,
        detail: Detail,
        muted: bool,
    ) {
        if self.width * self.height < 220_000 || self.height < 384 {
            self.base_band(&mut canvas.as_mut(), layer, key, detail, muted);
            return;
        }
        // The caller keeps layer order. Within one layer each strip owns
        // disjoint rows. A disposable gutter keeps rasterizer clipping outside
        // the visible strip, even on a thick road or a circle crossing a seam.
        let stride = self.width as usize * 4;
        let band = (self.height as usize).div_ceil(12).max(64);
        let gutter = (6. * self.dpr).ceil() as usize;
        canvas
            .data_mut()
            .par_chunks_mut(stride * band)
            .enumerate()
            .for_each_init(Vec::new, |buffer, (index, bytes)| {
                let height = (bytes.len() / stride + 2 * gutter) as u32;
                buffer.resize(stride * height as usize, 0);
                let rows = (gutter * stride)..(gutter * stride + bytes.len());
                buffer[rows.clone()].copy_from_slice(bytes);
                let mut part = PixmapMut::from_bytes(buffer, self.width, height).unwrap();
                let view = View {
                    top: self.top - ((index * band) as f64 - gutter as f64) / self.scale,
                    height,
                    ..*self
                };
                view.base_band(&mut part, layer, key, detail, muted);
                bytes.copy_from_slice(&buffer[rows]);
            });
    }
    fn base_band(
        &self,
        canvas: &mut PixmapMut,
        layer: &Layer,
        key: &str,
        detail: Detail,
        muted: bool,
    ) {
        let zoom = self.zoom();
        let bounds = self.bounds(6.);
        let all = || layer.candidates(Some(bounds));
        let symbol = Symbol {
            rgb: [197, 189, 175],
            alpha: 255,
            outline: false,
            width: 1.,
            radius: 2.4,
        };
        match key {
            "buildings" => {
                self.batch(
                    canvas,
                    &all().collect::<Vec<_>>(),
                    Symbol {
                        rgb: if muted {
                            [217, 215, 205]
                        } else {
                            [194, 186, 173]
                        },
                        ..symbol
                    },
                );
            }
            "roads" => {
                let mut classes: [Vec<&Item>; 3] = Default::default();
                for item in all() {
                    if draw_street(item, detail, zoom) {
                        classes[street_class(item)].push(item);
                    }
                }
                let scale = ((zoom as f32 - 11.) * 0.25 + 0.53).clamp(0.6, 2.5);
                let cased = zoom >= 14. && !muted;
                let widths = if cased {
                    [1.7, 2.4, 3.25]
                } else {
                    [0.8, 1.3, 2.0]
                };
                for casing in [true, false] {
                    if casing && !cased {
                        continue;
                    }
                    for (class, items) in classes.iter().enumerate() {
                        let rgb = if casing {
                            [[186, 191, 185], [153, 168, 167], [169, 145, 105]][class]
                        } else if cased {
                            [[255, 255, 252], [255, 254, 245], [249, 220, 154]][class]
                        } else if muted {
                            [[232, 234, 228], [215, 221, 215], [199, 209, 204]][class]
                        } else {
                            [[183, 191, 188], [143, 160, 160], [109, 131, 136]][class]
                        };
                        let width = widths[class] * scale + if casing { 1.35 } else { 0. };
                        self.batch(
                            canvas,
                            items,
                            Symbol {
                                rgb,
                                width,
                                outline: true,
                                alpha: if muted { 145 } else { 255 },
                                ..symbol
                            },
                        );
                    }
                }
            }
            "places" => {
                let items = all().collect::<Vec<_>>();
                let radius = ((zoom as f32 - 11.) * 0.55 + 0.7).clamp(1.0, 3.8);
                if zoom >= 13. {
                    self.batch(
                        canvas,
                        &items,
                        Symbol {
                            rgb: [255, 255, 255],
                            radius: radius + 0.95,
                            ..symbol
                        },
                    );
                }
                self.batch(
                    canvas,
                    &items,
                    Symbol {
                        rgb: if muted {
                            [142, 142, 131]
                        } else {
                            [165, 73, 43]
                        },
                        radius,
                        ..symbol
                    },
                );
            }
            _ => unreachable!(),
        }
    }
}
