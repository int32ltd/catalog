//! Store rows to protobuf messages.

use catalog_proto::v1 as pb;
use catalog_store as store;
use chrono::{DateTime, Utc};
use prost_types::value::Kind;

pub(crate) fn timestamp(t: DateTime<Utc>) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: t.timestamp(),
        nanos: t.timestamp_subsec_nanos() as i32,
    }
}

pub(crate) fn value(v: serde_json::Value) -> prost_types::Value {
    use serde_json::Value as J;
    let kind = match v {
        J::Null => Kind::NullValue(0),
        J::Bool(b) => Kind::BoolValue(b),
        // Struct numbers are doubles; very large integers lose precision, as
        // they would in any JSON client.
        J::Number(n) => Kind::NumberValue(n.as_f64().unwrap_or_default()),
        J::String(s) => Kind::StringValue(s),
        J::Array(a) => Kind::ListValue(prost_types::ListValue {
            values: a.into_iter().map(value).collect(),
        }),
        J::Object(o) => Kind::StructValue(structure(o)),
    };
    prost_types::Value { kind: Some(kind) }
}

pub(crate) fn structure(map: serde_json::Map<String, serde_json::Value>) -> prost_types::Struct {
    prost_types::Struct {
        fields: map.into_iter().map(|(k, v)| (k, value(v))).collect(),
    }
}

/// A protobuf `Value` as JSON. Whole numbers become JSON integers, so
/// `replicas: 3` is stored as `3`, not `3.0`. `None` for NaN or infinity,
/// which JSON can't hold.
pub(crate) fn json(v: prost_types::Value) -> Option<serde_json::Value> {
    use serde_json::Value as J;
    Some(match v.kind? {
        Kind::NullValue(_) => J::Null,
        Kind::BoolValue(b) => J::Bool(b),
        Kind::NumberValue(n) => {
            if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                J::from(n as i64)
            } else {
                J::from(serde_json::Number::from_f64(n)?)
            }
        }
        Kind::StringValue(s) => J::String(s),
        Kind::ListValue(l) => J::Array(l.values.into_iter().map(json).collect::<Option<_>>()?),
        Kind::StructValue(s) => J::Object(json_map(s)?),
    })
}

/// A protobuf `Struct` as a JSON object; `None` if a number isn't finite.
pub(crate) fn json_map(
    s: prost_types::Struct,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    s.fields
        .into_iter()
        .map(|(k, v)| Some((k, json(v)?)))
        .collect()
}

pub(crate) fn resource(r: store::Resource) -> pb::Resource {
    pb::Resource {
        kind: r.reference.kind().to_owned(),
        identifier: r.reference.identifier().to_owned(),
        r#ref: r.reference.to_string(),
        title: r.title,
        properties: Some(structure(r.properties)),
        redacted: r.redacted,
        sensitive_visible: r.sensitive_visible,
        owners: r.owners.iter().map(ToString::to_string).collect(),
        provenance: r.provenance.into_iter().collect(),
        freshness: r
            .freshness
            .into_iter()
            .map(|(source, f)| {
                (
                    source,
                    pb::Freshness {
                        last_seen_at: Some(timestamp(f.last_seen_at)),
                        stale: f.stale,
                    },
                )
            })
            .collect(),
        unmatched: r.unmatched,
        version: r.version,
        created_at: Some(timestamp(r.created_at)),
        updated_at: Some(timestamp(r.updated_at)),
    }
}

pub(crate) fn path(p: store::OwnershipPath) -> pb::OwnershipPath {
    pb::OwnershipPath {
        owner: p.owner.to_string(),
        steps: p
            .steps
            .into_iter()
            .map(|s| pb::PathStep {
                hidden: s.reference.is_none(),
                r#ref: s.reference.map(|r| r.to_string()).unwrap_or_default(),
                via: s.via.unwrap_or_default(),
            })
            .collect(),
    }
}

pub(crate) fn link(l: store::Link) -> pb::Link {
    pb::Link {
        from: l.from.to_string(),
        name: l.name,
        to: l.to.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_maps_onto_struct_values() {
        let s = structure(
            json!({"tier": "critical", "replicas": 3, "multiAZ": true, "tags": ["a", null], "nested": {"k": 1.5}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(
            s.fields["tier"].kind,
            Some(Kind::StringValue("critical".into()))
        );
        assert_eq!(s.fields["replicas"].kind, Some(Kind::NumberValue(3.0)));
        assert_eq!(s.fields["multiAZ"].kind, Some(Kind::BoolValue(true)));
        let Some(Kind::ListValue(l)) = &s.fields["tags"].kind else {
            panic!()
        };
        assert_eq!(l.values[1].kind, Some(Kind::NullValue(0)));
        let Some(Kind::StructValue(n)) = &s.fields["nested"].kind else {
            panic!()
        };
        assert_eq!(n.fields["k"].kind, Some(Kind::NumberValue(1.5)));
    }

    #[test]
    fn struct_round_trips_through_json() {
        let original = json!({"tier": "critical", "replicas": 3, "ratio": 0.25, "multiAZ": true,
                              "tags": ["a", null], "nested": {"k": -7}});
        let s = structure(original.as_object().unwrap().clone());
        assert_eq!(serde_json::Value::Object(json_map(s).unwrap()), original);
        let nan = prost_types::Struct {
            fields: [(
                "x".to_owned(),
                prost_types::Value {
                    kind: Some(Kind::NumberValue(f64::NAN)),
                },
            )]
            .into(),
        };
        assert_eq!(json_map(nan), None);
    }

    #[test]
    fn timestamps_keep_nanoseconds() {
        let t = DateTime::from_timestamp(1_765_000_000, 123_456_789).unwrap();
        let ts = timestamp(t);
        assert_eq!((ts.seconds, ts.nanos), (1_765_000_000, 123_456_789));
    }
}
