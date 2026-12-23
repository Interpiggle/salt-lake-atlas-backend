//! Borrow features during serialization. Field selection must not allocate or
//! copy a geometry, even for a large multipart building or buffered polygon.
use crate::catalog::Item;
use geojson::Feature;
use serde::{ser::SerializeMap, Serialize, Serializer};

pub(crate) struct Rows<'a> {
    pub items: Vec<&'a Item>,
    pub fields: Option<Vec<&'a str>>,
    pub geometry: bool,
}

impl Serialize for Rows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(
            self.items
                .iter()
                .map(|item| project_feature(item, self.fields.as_deref(), self.geometry)),
        )
    }
}

struct Projection<'a> {
    feature: &'a Feature,
    fields: Option<&'a [&'a str]>,
    geometry: bool,
}

struct Properties<'a> {
    feature: &'a Feature,
    fields: &'a [&'a str],
}

impl Serialize for Properties<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.fields
                .iter()
                .filter_map(|&field| self.feature.property(field).map(|v| (field, v))),
        )
    }
}

impl Serialize for Projection<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.geometry && self.fields.is_none() {
            return self.feature.serialize(serializer);
        }
        let mut out = serializer.serialize_map(None)?;
        out.serialize_entry("type", "Feature")?;
        let shape = self
            .geometry
            .then_some(&self.feature.geometry)
            .and_then(Option::as_ref);
        out.serialize_entry("geometry", &shape)?;
        if let Some(fields) = self.fields {
            out.serialize_entry(
                "properties",
                &Properties {
                    feature: self.feature,
                    fields,
                },
            )?;
        } else {
            out.serialize_entry("properties", &self.feature.properties)?;
        }
        if self.geometry {
            if let Some(bbox) = &self.feature.bbox {
                out.serialize_entry("bbox", bbox)?;
            }
            if let Some(id) = &self.feature.id {
                out.serialize_entry("id", id)?;
            }
            if let Some(extra) = &self.feature.foreign_members {
                for (k, v) in extra {
                    out.serialize_entry(k, v)?;
                }
            }
        }
        out.end()
    }
}

pub(crate) fn project_feature<'a>(
    item: &'a Item,
    fields: Option<&'a [&'a str]>,
    geometry: bool,
) -> impl Serialize + 'a {
    Projection {
        feature: &item.feature,
        fields,
        geometry,
    }
}
