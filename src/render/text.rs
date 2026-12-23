//! The same font advances drive both map label collisions and print layout.
use super::font_options;
use std::sync::OnceLock;
use svg2pdf::usvg::fontdb::{Family, Query, Weight};

fn advances(bold: bool) -> [f32; 128] {
    let db = font_options().fontdb;
    let id = db.query(&Query {
        families: &[Family::Name("Noto Sans CJK SC"), Family::SansSerif],
        weight: if bold { Weight::BOLD } else { Weight::NORMAL },
        ..Default::default()
    });
    id.and_then(|id| {
        db.with_face_data(id, |data, index| {
            let face = ttf_parser::Face::parse(data, index).ok()?;
            let units = f32::from(face.units_per_em());
            Some(std::array::from_fn(|i| {
                face.glyph_index(i as u8 as char)
                    .and_then(|id| face.glyph_hor_advance(id))
                    .map_or(0.75, |n| f32::from(n) / units)
            }))
        })
    })
    .flatten()
    .unwrap_or([0.8; 128])
}

pub(super) fn width(text: &str, size: f32, bold: bool) -> f32 {
    static REGULAR: OnceLock<[f32; 128]> = OnceLock::new();
    static BOLD: OnceLock<[f32; 128]> = OnceLock::new();
    let advance = if bold { &BOLD } else { &REGULAR }.get_or_init(|| advances(bold));
    // One em is a conservative bound for CJK letters and non-ASCII punctuation.
    text.chars()
        .map(|c| advance.get(c as usize).copied().unwrap_or(1.))
        .sum::<f32>()
        * size
}

pub(super) fn fit(text: &str, size: f32, bold: bool, available: f32) -> String {
    if width(text, size, bold) <= available {
        return text.to_owned();
    }
    let mut result = String::new();
    let mut used = size;
    for c in text.chars() {
        used += width(c.encode_utf8(&mut [0; 4]), size, bold);
        if used > available {
            break;
        }
        result.push(c);
    }
    result.push('…');
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ellipsis_preserves_unicode_boundaries() {
        assert_eq!(fit("盐湖城地图", 12., true, 49.), "盐湖城…");
        assert_eq!(fit("A & B", 12., true, 200.), "A & B");
        assert!(width("WIDE", 12., true) > width("iii", 12., true));
    }
}
