//! Share one layout between SVG and PDF without a PNG round-trip for PDF.
//! The opaque rasters are below all vector text, frames and legend graphics.
use super::{encode_png, font_options, View};
use crate::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{write::ZlibEncoder, Compression};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, TextStr};
use rayon::prelude::*;
use std::{fmt::Write as _, io::Write as _};
use tiny_skia::Pixmap;

pub(super) enum Output {
    Svg,
    Pdf(Vec<Frame>),
}

pub(super) struct Frame {
    canvas: Pixmap,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Output {
    pub(super) fn pdf() -> Self {
        Self::Pdf(Vec::new())
    }

    pub(super) fn background(&self) -> &'static str {
        match self {
            Self::Svg => "white",
            Self::Pdf(_) => "none",
        }
    }

    /// The caller already translated the SVG group to the top-left of the frame.
    pub(super) fn place(
        &mut self,
        svg: &mut String,
        canvas: Pixmap,
        view: &View,
        x: u32,
        y: u32,
    ) -> Result<()> {
        let (w, h) = (view.width, view.height);
        match self {
            Self::Svg => {
                let data = STANDARD.encode(encode_png(&canvas, false)?);
                write!(svg, r#"<image width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{data}"/>"#).unwrap();
            }
            Self::Pdf(frames) => frames.push(Frame { canvas, x, y, w, h }),
        }
        Ok(())
    }

    pub(super) fn finish(self, svg: String) -> Result<Vec<u8>> {
        match self {
            Self::Svg => Ok(svg.into_bytes()),
            Self::Pdf(frames) => pdf(&svg, frames),
        }
    }
}

const PT: f32 = 72. / 96.;

struct Image {
    compressed: Vec<u8>,
    width: i32,
    height: i32,
    transform: [f32; 6],
}

impl Frame {
    fn encode(self) -> Result<Image> {
        let (width, height) = (self.canvas.width() as i32, self.canvas.height() as i32);
        // Print frames have an opaque background. Drop alpha in place, so large
        // 300 dpi maps do not need a second full-size pixel buffer.
        let mut rgb = self.canvas.take();
        let count = rgb.len() / 4;
        for i in 0..count {
            let p = i * 4;
            debug_assert_eq!(rgb[p + 3], 255);
            rgb.copy_within(p..p + 3, i * 3);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&rgb[..count * 3])
            .map_err(|e| e.to_string())?;
        let compressed = encoder.finish().map_err(|e| e.to_string())?;
        Ok(Image {
            width,
            height,
            compressed,
            transform: [
                self.w as f32 * PT,
                0.,
                0.,
                self.h as f32 * PT,
                self.x as f32 * PT,
                -((self.y + self.h) as f32) * PT,
            ],
        })
    }
}

fn pdf(svg: &str, frames: Vec<Frame>) -> Result<Vec<u8>> {
    let (overlay, images) = rayon::join(
        || -> Result<_> {
            let tree =
                svg2pdf::usvg::Tree::from_str(svg, &font_options()).map_err(|e| e.to_string())?;
            let (chunk, id) =
                svg2pdf::to_chunk(&tree, Default::default()).map_err(|e| e.to_string())?;
            Ok((
                chunk,
                id,
                tree.size().width() * PT,
                tree.size().height() * PT,
            ))
        },
        || {
            frames
                .into_par_iter()
                .map(Frame::encode)
                .collect::<Result<Vec<_>>>()
        },
    );
    let (overlay, ink, w, h) = overlay?;
    let mut alloc = Ref::new(overlay.refs().map(Ref::get).max().unwrap_or(0) + 1);
    let (catalog, pages, page, stream) = (alloc.bump(), alloc.bump(), alloc.bump(), alloc.bump());
    let mut doc = Pdf::new();
    doc.extend(&overlay);
    doc.catalog(catalog).pages(pages);
    doc.pages(pages).kids([page]).count(1);
    let mut content = Content::new();
    let mut refs = Vec::new();
    // PDF coordinates start at the lower left; the logical layout starts at the upper left.
    for (i, mut data) in images?.into_iter().enumerate() {
        let id = alloc.bump();
        let mut obj = doc.image_xobject(id, &data.compressed);
        obj.width(data.width)
            .height(data.height)
            .bits_per_component(8);
        obj.color_space().device_rgb();
        obj.filter(Filter::FlateDecode);
        obj.finish();
        data.transform[5] += h;
        let name = format!("Map{i}");
        content
            .save_state()
            .transform(data.transform)
            .x_object(Name(name.as_bytes()))
            .restore_state();
        refs.push((name, id));
    }
    let vector = Name(b"Overlay");
    content.transform([w, 0., 0., h, 0., 0.]).x_object(vector);
    doc.stream(stream, &content.finish());
    let mut sheet = doc.page(page);
    sheet
        .parent(pages)
        .contents(stream)
        .media_box(Rect::new(0., 0., w, h));
    let mut resources = sheet.resources();
    let mut objects = resources.x_objects();
    for (name, id) in refs {
        objects.pair(Name(name.as_bytes()), id);
    }
    objects.pair(vector, ink);
    objects.finish();
    resources.finish();
    sheet.finish();
    doc.document_info(alloc.bump())
        .producer(TextStr("Salt Lake Atlas"));
    Ok(doc.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn printer_preserves_pixel_order_and_logical_dimensions() {
        let mut canvas = Pixmap::new(4, 2).unwrap();
        for (i, pixel) in canvas
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let x = i as u8 * 3;
            pixel.copy_from_slice(&[x, x + 1, x + 2, 255]);
        }
        let frame = Frame {
            canvas,
            x: 28,
            y: 32,
            w: 2,
            h: 1,
        }
        .encode()
        .unwrap();
        let mut decoded = Vec::new();
        flate2::read::ZlibDecoder::new(frame.compressed.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, (0..24).collect::<Vec<u8>>());
        assert_eq!((frame.width, frame.height), (4, 2));
        assert_eq!(frame.transform, [1.5, 0., 0., 0.75, 21., -24.75]);
    }
}
