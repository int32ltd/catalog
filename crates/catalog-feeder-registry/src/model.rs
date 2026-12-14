//! Registry answers → catalog resources: pure functions.

use catalog_feeder::Observation;
use serde_json::Value;

/// One tagged image: what the scan learnt about a digest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Image {
    /// `sha256:…`
    pub digest: String,
    /// Every tag pointing at it.
    pub tags: Vec<String>,
    /// The image config (`created`, `architecture`, `config.Labels`).
    pub config: Value,
    /// The manifest's media type.
    pub media_type: String,
}

/// `oci_repository:<host>/<repo>`.
pub fn repository(host: &str, repo: &str, images: &[Image]) -> Observation {
    let mut tags: Vec<&str> = images
        .iter()
        .flat_map(|i| i.tags.iter().map(String::as_str))
        .collect();
    tags.sort_unstable();
    Observation::new("oci_repository", format!("{host}/{repo}"))
        .title(repo)
        .property("url", format!("https://{host}/{repo}"))
        .property("tags", tags)
        .property("imageCount", images.len())
}

/// `oci_image:<host>/<repo>@<digest>`.
pub fn image(host: &str, repo: &str, img: &Image) -> Observation {
    let labels = &img.config["config"]["Labels"];
    let label = |k: &str| labels[k].as_str().map(str::to_owned);
    let revision = label("org.opencontainers.image.revision").or_else(|| {
        img.tags
            .iter()
            .find_map(|t| t.strip_prefix("git-").map(str::to_owned))
    });
    let source = label("org.opencontainers.image.source");
    let git = source.as_deref().and_then(github_repository);
    let mut tags = img.tags.clone();
    tags.sort();
    let title = format!(
        "{repo}:{}",
        tags.first()
            .map_or_else(|| img.digest.chars().take(19).collect(), Clone::clone)
    );
    let mut o = Observation::new("oci_image", format!("{host}/{repo}@{}", img.digest))
        .title(title)
        .property("digest", img.digest.as_str())
        .property("tags", tags)
        .property("mediaType", img.media_type.as_str())
        .link("repository", [format!("oci_repository:{host}/{repo}")])
        .link("sourceRepository", git.into_iter().collect::<Vec<_>>());
    for (key, value) in [
        ("created", img.config["created"].as_str().map(str::to_owned)),
        (
            "architecture",
            img.config["architecture"].as_str().map(str::to_owned),
        ),
        ("os", img.config["os"].as_str().map(str::to_owned)),
        ("revision", revision),
        ("source", source),
    ] {
        if let Some(v) = value {
            o = o.property(key, v);
        }
    }
    o
}

/// `git_repository:github.com/<owner>/<name>` for a GitHub URL.
pub fn github_repository(url: &str) -> Option<String> {
    let rest = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    (!owner.is_empty() && !name.is_empty() && parts.next().is_none()).then(|| {
        format!(
            "git_repository:github.com/{}/{}",
            owner.to_lowercase(),
            name.to_lowercase()
        )
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn images_carry_revision_and_source() {
        let img = Image {
            digest: "sha256:abc".into(),
            tags: vec!["git-24a3aa9".into(), "latest".into()],
            config: json!({"created": "2026-12-13T18:00:00Z", "architecture": "amd64",
                "config": {"Labels": {"org.opencontainers.image.source": "https://github.com/int32ltd/catalog"}}}),
            media_type: "application/vnd.oci.image.manifest.v1+json".into(),
        };
        let o = image("registry.dev.test", "catalog", &img);
        assert_eq!(
            o.reference(),
            "oci_image:registry.dev.test/catalog@sha256:abc"
        );
        let p = o.clone().into_proto();
        assert_eq!(
            p.links["repository"].refs,
            ["oci_repository:registry.dev.test/catalog"]
        );
        assert_eq!(
            p.links["sourceRepository"].refs,
            ["git_repository:github.com/int32ltd/catalog"]
        );
        let props = catalog_client::json::from_struct(p.properties.unwrap());
        assert_eq!(props["revision"], "24a3aa9");
        assert_eq!(p.title, "catalog:git-24a3aa9");
    }

    #[test]
    fn only_github_urls_name_a_repository() {
        assert_eq!(
            github_repository("https://github.com/Int32Ltd/Catalog.git").as_deref(),
            Some("git_repository:github.com/int32ltd/catalog")
        );
        assert_eq!(github_repository("https://gitlab.com/a/b"), None);
        assert_eq!(github_repository("https://github.com/a/b/tree/main"), None);
    }
}
