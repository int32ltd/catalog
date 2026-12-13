//! Turning API values into text.

use prost_types::value::Kind;
use prost_types::{Struct, Timestamp, Value};

/// A property value as one line of text.
pub fn value(v: &Value) -> String {
    match &v.kind {
        None | Some(Kind::NullValue(_)) => "—".into(),
        Some(Kind::BoolValue(b)) => b.to_string(),
        Some(Kind::NumberValue(n)) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                n.to_string()
            }
        }
        Some(Kind::StringValue(s)) => s.clone(),
        Some(Kind::ListValue(l)) => l.values.iter().map(value).collect::<Vec<_>>().join(", "),
        Some(Kind::StructValue(s)) => object(s),
    }
}

fn object(s: &Struct) -> String {
    let parts: Vec<String> = s
        .fields
        .iter()
        .map(|(k, v)| format!("{k}: {}", value(v)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// "3 min ago", "2 h ago", "5 d ago", relative to `now_ms`.
pub fn ago(t: &Timestamp, now_ms: f64) -> String {
    let secs = (now_ms / 1000.0 - t.seconds as f64).max(0.0) as u64;
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

/// A ref's kind (`team` in `team:payments`).
pub fn kind_of(r: &str) -> &str {
    r.split_once(':').map_or("", |(k, _)| k)
}

/// A stable colour per kind (an HSL hue).
pub fn hue(kind: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in kind.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(16777619);
    }
    h % 360
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_times_read_naturally() {
        let n = Value {
            kind: Some(Kind::NumberValue(3.0)),
        };
        assert_eq!(value(&n), "3");
        let l = Value {
            kind: Some(Kind::ListValue(prost_types::ListValue {
                values: vec![
                    Value {
                        kind: Some(Kind::StringValue("a".into())),
                    },
                    n,
                ],
            })),
        };
        assert_eq!(value(&l), "a, 3");
        let t = Timestamp {
            seconds: 1_000,
            nanos: 0,
        };
        assert_eq!(ago(&t, 1_000_000.0 + 7_200_000.0), "2 h ago");
        assert_eq!(kind_of("identity_group:p:admin"), "identity_group");
        assert_eq!(hue("team"), hue("team"));
    }
}
