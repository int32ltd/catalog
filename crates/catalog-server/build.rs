//! With the `ui` feature, embeds the UI's built files (`crates/catalog-ui/dist`,
//! or `CATALOG_UI_DIST`) as a table of path → bytes. Without it, the table is
//! empty and the server serves the API only.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, base, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p.clone()));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=CATALOG_UI_DIST");
    let mut table = String::from(
        "/// The UI's files: path under `dist/` and contents.\npub static ASSETS: &[(&str, &[u8])] = &[\n",
    );
    if std::env::var_os("CARGO_FEATURE_UI").is_some() {
        let dist = std::env::var_os("CATALOG_UI_DIST")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("../catalog-ui/dist"));
        let dist = dist.canonicalize().unwrap_or_else(|_| {
            panic!(
                "the `ui` feature needs the built UI in {} (run crates/catalog-ui/build.sh)",
                dist.display()
            )
        });
        println!("cargo:rerun-if-changed={}", dist.display());
        let mut files = Vec::new();
        walk(&dist, &dist, &mut files);
        files.sort();
        assert!(
            files.iter().any(|(n, _)| n == "index.html"),
            "{} has no index.html (run crates/catalog-ui/build.sh)",
            dist.display()
        );
        for (name, path) in files {
            println!("cargo:rerun-if-changed={}", path.display());
            writeln!(
                table,
                "    ({name:?}, include_bytes!({:?})),",
                path.display().to_string()
            )
            .unwrap();
        }
    }
    table.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("ui_assets.rs");
    std::fs::write(out, table).unwrap();
}
