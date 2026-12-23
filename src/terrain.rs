//! The two local 3DEP grids serve both height sampling and an optional XYZ
//! overlay. Sampling a coordinate never constructs a shaded or tinted image.
use serde::Deserialize;
use std::{fs, path::Path};

const SIZE: usize = 256;
const EARTH_WIDTH: f64 = 40_075_016.685_578_49;

#[derive(Deserialize)]
struct Metadata {
    dem: Header,
    overview: Option<Header>,
}

#[derive(Deserialize)]
struct Header {
    width: usize,
    height: usize,
    bounds: [f64; 4],
    units: f64,
    #[serde(default)]
    offset: usize,
}

pub struct Elevation {
    detail: Grid,
    overview: Option<Grid>,
}

struct Grid {
    width: usize,
    height: usize,
    // World fractions (top-left origin) of the first sample and the pixel pitch.
    origin: [f64; 2],
    pixel: [f64; 2],
    units: f64,
    heights: Vec<i16>,
}

fn project([lng, lat]: [f64; 2]) -> [f64; 2] {
    [
        (lng + 180.) / 360.,
        (1. - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.,
    ]
}

impl Grid {
    fn decode(header: Header, bytes: &[u8]) -> Result<Self, String> {
        let Header {
            width,
            height,
            bounds: [w, s, e, n],
            units,
            offset,
        } = header;
        if width < 4
            || height < 4
            || !(w < e && s < n && w >= -180. && e <= 180. && s > -86. && n < 86. && units > 0.)
        {
            return Err("高程网格参数无效".into());
        }
        let end = width
            .checked_mul(height)
            .and_then(|v| v.checked_mul(2))
            .and_then(|v| offset.checked_add(v))
            .ok_or("高程网格尺寸过大")?;
        let payload = bytes.get(offset..end).ok_or("高程数据不完整")?;
        let mut heights = Vec::with_capacity(width * height);
        for row in payload.chunks_exact(width * 2) {
            let mut sample: i16 = 0;
            for &p in row.as_chunks::<2>().0 {
                sample = sample.wrapping_add(i16::from_le_bytes(p));
                heights.push(sample);
            }
        }
        let [x, y] = project([w, n]);
        let [right, bottom] = project([e, s]);
        let pixel = [(right - x) / width as f64, (bottom - y) / height as f64];
        Ok(Self {
            width,
            height,
            origin: [x + pixel[0] / 2., y + pixel[1] / 2.],
            pixel,
            units,
            heights,
        })
    }

    fn coords(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [
            (x - self.origin[0]) / self.pixel[0],
            (y - self.origin[1]) / self.pixel[1],
        ]
    }

    fn inside(&self, [x, y]: [f64; 2], margin: f64) -> bool {
        x >= margin
            && y >= margin
            && x + margin < (self.width - 1) as f64
            && y + margin < (self.height - 1) as f64
    }

    // Callers check the support of the complete interpolation stencil first.
    fn at(&self, x: f64, y: f64) -> f64 {
        let (i, j) = (x as usize, y as usize);
        let (fx, fy) = (x - i as f64, y - j as f64);
        let row = |j| {
            let k: usize = j * self.width + i;
            self.heights[k] as f64 * (1. - fx) + self.heights[k + 1] as f64 * fx
        };
        self.units * (row(j) * (1. - fy) + row(j + 1) * fy)
    }

    fn height(&self, world: [f64; 2]) -> Option<f64> {
        let [x, y] = self.coords(world);
        self.inside([x, y], 0.).then(|| self.at(x, y))
    }

    // Use derivatives on the original raster, including at XYZ tile edges.
    // Each pixel samples at least one full DEM cell to avoid accentuating
    // quantisation at large map scales. Y increases towards the south.
    fn surface(&self, world: [f64; 2], row_scale: f64, pixel: f64) -> Option<[f64; 3]> {
        let [x, y] = self.coords(world);
        let h = (pixel / self.pixel[0]).max(1.);
        let v = (pixel / self.pixel[1]).max(1.);
        if !self.inside([x, y], h.max(v)) {
            return None;
        }
        let dx = (self.at(x + h, y) - self.at(x - h, y)) / (2. * h * self.pixel[0] * row_scale);
        let dy = (self.at(x, y + v) - self.at(x, y - v)) / (2. * v * self.pixel[1] * row_scale);
        Some([self.at(x, y), dx, dy])
    }
}

// Independent hypsometric ramps for the existing day and night palettes.
// Both start below the valley floor. The old 1,310 m transparency cutoff
// removed most of the terrain in the centre of Salt Lake City.
const STOPS: [(f64, [u8; 3], [u8; 3]); 10] = [
    (1240., [173, 205, 191], [18, 45, 55]),
    (1280., [190, 216, 190], [19, 54, 62]),
    (1300., [205, 224, 191], [24, 64, 67]),
    (1340., [225, 233, 197], [34, 76, 74]),
    (1460., [222, 225, 176], [54, 84, 72]),
    (1650., [222, 210, 155], [76, 88, 70]),
    (1900., [220, 190, 139], [96, 91, 75]),
    (2250., [201, 164, 131], [102, 83, 80]),
    (2700., [196, 177, 161], [112, 98, 99]),
    (3450., [243, 242, 236], [156, 159, 173]),
];

fn tint([z, dx, dy]: [f64; 3], dark: bool) -> [u8; 4] {
    let upper = STOPS.partition_point(|v| v.0 < z).clamp(1, STOPS.len() - 1);
    let lo = STOPS[upper - 1];
    let hi = STOPS[upper];
    let f = ((z - lo.0) / (hi.0 - lo.0)).clamp(0., 1.);
    let (a, b) = if dark { (lo.2, hi.2) } else { (lo.1, hi.1) };
    // Northwest illumination at 45 degrees. Remove the flat-ground
    // component so a horizontal surface reproduces the altitude ramp.
    let vertical = std::f64::consts::FRAC_1_SQRT_2;
    let exaggeration = 1.65;
    let light = (vertical + 0.5 * exaggeration * (dx + dy))
        / (1. + exaggeration * exaggeration * (dx * dx + dy * dy)).sqrt()
        - vertical;
    let strength = if dark { 57. } else { 103. };
    let channel = |i: usize| {
        (a[i] as f64 * (1. - f) + b[i] as f64 * f + light * strength)
            .round()
            .clamp(0., 255.) as u8
    };
    [channel(0), channel(1), channel(2), 255]
}

impl Elevation {
    pub fn open(folder: &Path) -> Result<Self, String> {
        let meta: Metadata = serde_json::from_slice(
            &fs::read(folder.join("context.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let bytes = fs::read(folder.join("relief.bin")).map_err(|e| e.to_string())?;
        Ok(Self {
            detail: Grid::decode(meta.dem, &bytes)?,
            overview: meta
                .overview
                .map(|hdr| Grid::decode(hdr, &bytes))
                .transpose()?,
        })
    }
    pub fn sample(&self, point: [f64; 2]) -> Option<f64> {
        let world = project(point);
        self.detail
            .height(world)
            .or_else(|| self.overview.as_ref()?.height(world))
    }

    fn surface(&self, world: [f64; 2], row_scale: f64, pixel: f64) -> Option<[f64; 3]> {
        let coarse = || self.overview.as_ref()?.surface(world, row_scale, pixel);
        if pixel > 2.5 * self.detail.pixel[0] && self.overview.is_some() {
            return coarse();
        }
        // Feather the two resolutions along the outside of the city grid.
        let [x, y] = self.detail.coords(world);
        let edge = x
            .min(y)
            .min(self.detail.width as f64 - 1. - x)
            .min(self.detail.height as f64 - 1. - y);
        let Some(fine) = self.detail.surface(world, row_scale, pixel) else {
            return coarse();
        };
        if edge < 18. {
            if let Some(other) = coarse() {
                let f = ((edge - 3.) / 15.).clamp(0., 1.);
                return Some(std::array::from_fn(|i| fine[i] * f + other[i] * (1. - f)));
            }
        }
        Some(fine)
    }

    pub fn tile(&self, dark: bool, z: u32, x: u32, y: u32) -> Result<Vec<u8>, String> {
        if !(10..=19).contains(&z) || x >= 1 << z || y >= 1 << z {
            return Err("地形瓦片坐标超出范围".into());
        }
        let pixel = 1. / (SIZE as f64 * (1u32 << z) as f64);
        let mut rgba = vec![0; 4 * SIZE * SIZE];
        for (j, row) in rgba
            .as_chunks_mut::<{ SIZE * 4 }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let wy = ((y as usize * SIZE + j) as f64 + 0.5) * pixel;
            let row_scale = EARTH_WIDTH / ((1. - 2. * wy) * std::f64::consts::PI).cosh();
            for (i, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let wx = ((x as usize * SIZE + i) as f64 + 0.5) * pixel;
                if let Some(surface) = self.surface([wx, wy], row_scale, pixel) {
                    dst.copy_from_slice(&tint(surface, dark));
                }
            }
        }
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, SIZE as u32, SIZE as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Up);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Header {
        Header {
            width: 4,
            height: 4,
            bounds: [-112., 40., -111., 41.],
            offset: 2,
            units: 0.5,
        }
    }

    #[test]
    fn samples_row_deltas_half_units_and_pixel_centres() {
        let mut bytes = vec![0x55, 0xaa];
        for row in 0..4 {
            for delta in [2500i16 + row * 10, 2, 2, -4] {
                bytes.extend_from_slice(&delta.to_le_bytes());
            }
        }
        let grid = Grid::decode(header(), &bytes).unwrap();
        assert_eq!(grid.at(1., 0.), 1251.);
        assert_eq!(grid.at(2.5, 1.), 1256.);
        assert_eq!(grid.at(0.5, 0.5), 1253.);
        assert_eq!(grid.height(grid.origin), Some(1250.));
        assert_eq!(grid.height(project([0., 0.])), None);
        assert!(Grid::decode(header(), &bytes[..bytes.len() - 1]).is_err());
        assert!(Grid::decode(
            Header {
                width: usize::MAX,
                ..header()
            },
            &bytes
        )
        .is_err());
    }

    #[test]
    fn valley_and_highlands_have_continuous_colour_in_both_palettes() {
        for dark in [true, false] {
            let flat = |z| tint([z, 0., 0.], dark);
            assert_eq!(flat(1280.)[3], 255);
            assert_ne!(flat(1280.), flat(1300.));
            assert_ne!(flat(1290.), flat(2250.));
            // A channel that crosses a half-integer rounds to adjacent
            // 8-bit values. The overlay must stay opaque across the old cutoff.
            let below = flat(1309.9999);
            let above = flat(1310.0001);
            assert_eq!((below[3], above[3]), (255, 255));
            assert!(below
                .into_iter()
                .zip(above)
                .all(|(u, v)| u.abs_diff(v) <= 1));
            let lit = tint([1750., 0.3, 0.2], dark);
            let shadow = tint([1750., -0.3, -0.2], dark);
            for c in 0..3 {
                assert!(lit[c] > flat(1750.)[c] && flat(1750.)[c] > shadow[c]);
                assert!(tint([1750., 0., 0.], true)[c] < tint([1750., 0., 0.], false)[c]);
            }
        }
    }

    #[test]
    fn reads_the_existing_atlas_with_detail_and_overview_fallback() {
        let dem = Elevation::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("web/geo")).unwrap();
        for (point, expected) in [
            ([-111.883, 40.7585], 1299.3963),
            ([-111.898, 40.758], 1292.1461),
            ([-111.813, 40.78], 1671.1858),
        ] {
            assert!((dem.sample(point).unwrap() - expected).abs() < 0.001);
        }
        let far = [-112.44, 40.73];
        assert!(dem.detail.height(project(far)).is_none());
        assert!(dem.sample(far).is_some());
        assert!(dem.sample([0., 0.]).is_none());
        assert!(dem.tile(false, 63, 0, 0).is_err());
        assert!(dem.tile(false, 13, 8192, 0).is_err());
        assert!(dem.tile(false, 13, 0, 8192).is_err());
    }
}
