//! Convert user-drawn marks into style-bearing GeoJSON, including geodesic circles.
use crate::{spatial, Result};
use geo::{Geometry, Point};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum Graphic {
    Point {
        position: [f64; 2],
        #[serde(default)]
        style: Style,
        #[serde(default)]
        attributes: serde_json::Map<String, Value>,
    },
    Text {
        position: [f64; 2],
        text: String,
        #[serde(default)]
        style: Style,
        #[serde(default)]
        attributes: serde_json::Map<String, Value>,
    },
    Line {
        vertices: Vec<[f64; 2]>,
        #[serde(default)]
        style: Style,
        #[serde(default)]
        attributes: serde_json::Map<String, Value>,
    },
    Polygon {
        vertices: Vec<[f64; 2]>,
        #[serde(default)]
        style: Style,
        #[serde(default)]
        attributes: serde_json::Map<String, Value>,
    },
    Circle {
        center: [f64; 2],
        meters: f64,
        #[serde(default)]
        style: Style,
        #[serde(default)]
        attributes: serde_json::Map<String, Value>,
    },
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum StrokeStyle {
    #[default]
    Solid,
    Dash,
    Dot,
    DashDot,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Pattern {
    #[default]
    Solid,
    None,
    Hatch,
    Cross,
    Dots,
    Horizontal,
    Vertical,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Marker {
    #[default]
    Circle,
    Square,
    Diamond,
    Triangle,
    Cross,
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Style {
    pub color: [u8; 3],
    pub width: f32,
    pub size: f32,
    pub angle: f32,
    pub stroke: StrokeStyle,
    pub marker: Marker,
    pub fill: Pattern,
    pub outline: Option<[u8; 3]>,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            color: [170, 72, 41],
            width: 2.,
            size: 10.,
            angle: 0.,
            stroke: StrokeStyle::Solid,
            fill: Pattern::Solid,
            marker: Marker::Circle,
            outline: None,
        }
    }
}
pub(crate) struct Mark<'a> {
    pub geometry: Geometry,
    pub style: Style,
    pub text: Option<(&'a str, Point)>,
}
impl Graphic {
    fn attributes(&self) -> &serde_json::Map<String, Value> {
        match self {
            Self::Point { attributes, .. }
            | Self::Line { attributes, .. }
            | Self::Polygon { attributes, .. }
            | Self::Text { attributes, .. }
            | Self::Circle { attributes, .. } => attributes,
        }
    }
    pub(crate) fn mark(&self) -> Result<Mark<'_>> {
        let (geometry, style, text) = match self {
            Self::Point {
                position, style, ..
            } => (spatial::point(&json!(position))?.into(), style, None),
            Self::Text {
                position,
                text,
                style,
                ..
            } => {
                if text.trim().is_empty() || text.chars().count() > 128 {
                    return Err("文字标注需 1–128 字".into());
                }
                let p = spatial::point(&json!(position))?;
                (p.into(), style, Some((text.as_str(), p)))
            }
            Self::Line {
                vertices, style, ..
            }
            | Self::Polygon {
                vertices, style, ..
            } => {
                let closed = matches!(self, Self::Polygon { .. });
                (
                    spatial::path_geometry(&json!({"vertices":vertices,"closed":closed}))?,
                    style,
                    None,
                )
            }
            Self::Circle {
                center,
                meters,
                style,
                ..
            } => (
                spatial::polygon(&json!({"center":center,"meters":meters}))?.ok_or("无效圆")?,
                style,
                None,
            ),
        };
        if !(0.5..=16.).contains(&style.width) || !(1.0..=64.).contains(&style.size) {
            return Err("width 应为 0.5–16 像素，size 应为 1–64 像素".into());
        }
        if !(-360.0..=360.0).contains(&style.angle) {
            return Err("文字角度范围为 -360° 至 360°".into());
        }
        let attrs = self.attributes();
        if attrs.len() > 12
            || attrs.iter().any(|(k, v)| {
                k.trim().is_empty()
                    || k.chars().count() > 32
                    || v.is_array()
                    || v.is_object()
                    || v.as_str().is_some_and(|s| s.chars().count() > 256)
            })
        {
            return Err("标绘属性最多 12 项，名称 1–32 字，属性值最多 256 字".into());
        }
        Ok(Mark {
            geometry,
            style: *style,
            text,
        })
    }
}
pub fn features(graphics: &[Graphic]) -> Result<Value> {
    if graphics.len() > 64 {
        return Err("一次最多处理 64 个标注".into());
    }
    let mut features = vec![];
    for g in graphics {
        let m = g.mark()?;
        features.push(json!({"type":"Feature","geometry":geojson::Geometry::from(&m.geometry),"properties":{"style":m.style,"text":m.text.map(|v|v.0),"attributes":g.attributes()}}));
    }
    Ok(json!({"type":"FeatureCollection","features":features}))
}
