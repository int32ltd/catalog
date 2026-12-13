//! [`Observation`] and [`Retraction`]: what a source says about one resource.

use std::time::SystemTime;

use catalog_client::json;
use catalog_client::pb;

/// What the source currently says about one resource, built fluently.
///
/// Only what is set is written: properties are a patch (set one to
/// `null` to remove it), and each link name given replaces this source's
/// targets for that name; names not given are left alone.
///
/// The observation is timestamped when it is created, which should be just
/// after the feeder read the state from the source. The catalog ignores an
/// observation older than what the source last said about the resource, so
/// a late webhook can't overwrite a newer scan. Use
/// [`observed_at`](Self::observed_at) when the source gives a better time.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation(pb::Observation);

impl Observation {
    /// An observation of the resource `kind:identifier`.
    pub fn new(kind: impl Into<String>, identifier: impl Into<String>) -> Self {
        Self(pb::Observation {
            kind: kind.into(),
            identifier: identifier.into(),
            observed_at: Some(SystemTime::now().into()),
            ..Default::default()
        })
    }

    /// When the state was read, or the source's own modification time.
    pub fn observed_at(mut self, at: SystemTime) -> Self {
        self.0.observed_at = Some(at.into());
        self
    }

    /// The display title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.0.title = title.into();
        self
    }

    /// Sets one property, from anything JSON can hold.
    pub fn property(mut self, key: impl Into<String>, value: impl Into<serde_json::Value>) -> Self {
        let props = self.0.properties.get_or_insert_with(Default::default);
        props
            .fields
            .insert(key.into(), json::to_value(value.into()));
        self
    }

    /// Sets several properties from a JSON object.
    pub fn properties(mut self, map: serde_json::Map<String, serde_json::Value>) -> Self {
        for (k, v) in map {
            self = self.property(k, v);
        }
        self
    }

    /// This source's targets for link `name` become exactly `refs`
    /// (`kind:identifier`). An empty list removes them.
    pub fn link<R: Into<String>>(
        mut self,
        name: impl Into<String>,
        refs: impl IntoIterator<Item = R>,
    ) -> Self {
        let refs = refs.into_iter().map(Into::into).collect();
        self.0.links.insert(name.into(), pb::Targets { refs });
        self
    }

    /// The resource's id in the source system, such as a GraphQL node id or
    /// an ARN.
    pub fn external_id(mut self, id: impl Into<String>) -> Self {
        self.0.external_id = id.into();
        self
    }

    /// The `kind:identifier` ref this observation is about.
    pub fn reference(&self) -> String {
        format!("{}:{}", self.0.kind, self.0.identifier)
    }

    /// The wire form.
    pub fn into_proto(self) -> pb::Observation {
        self.0
    }
}

impl From<Observation> for pb::Observation {
    fn from(o: Observation) -> Self {
        o.0
    }
}

/// The source no longer has a resource. Like an observation, timestamped
/// when created: create it once the source has confirmed the resource is
/// gone.
#[derive(Debug, Clone, PartialEq)]
pub struct Retraction(pb::Retraction);

impl Retraction {
    /// A retraction of `reference` (`kind:identifier`).
    pub fn new(reference: impl Into<String>) -> Self {
        Self(pb::Retraction {
            r#ref: reference.into(),
            reason: String::new(),
            observed_at: Some(SystemTime::now().into()),
        })
    }

    /// Why, for the change log.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.0.reason = reason.into();
        self
    }

    /// When the source confirmed it was gone.
    pub fn observed_at(mut self, at: SystemTime) -> Self {
        self.0.observed_at = Some(at.into());
        self
    }

    /// The wire form.
    pub fn into_proto(self) -> pb::Retraction {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_wire_form() {
        let o = Observation::new("component", "checkout-service")
            .title("Checkout")
            .property("replicas", 3)
            .property("tags", serde_json::json!(["a"]))
            .link("owner", ["team:payments"])
            .link::<String>("dependsOn", [])
            .external_id("R_1");
        assert_eq!(o.reference(), "component:checkout-service");
        let p = o.into_proto();
        assert!(p.observed_at.is_some(), "timestamped at creation");
        assert_eq!(p.title, "Checkout");
        assert_eq!(p.external_id, "R_1");
        assert_eq!(p.links["owner"].refs, ["team:payments"]);
        assert!(p.links["dependsOn"].refs.is_empty());
        let props = json::from_struct(p.properties.unwrap());
        assert_eq!(props["replicas"], 3);
        assert_eq!(props["tags"], serde_json::json!(["a"]));
    }
}
