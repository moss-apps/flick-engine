//! Boundary guards for the extracted playback core.
//!
//! These tests fail if the Flutter adapter, Flick Player application code or
//! scanner concerns leak back into the reusable engine crate.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read source directory") {
        let entry = entry.expect("read source entry");
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn assert_absent(needles: &[&str]) {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut sources = Vec::new();
    rust_sources(&manifest.join("src"), &mut sources);
    assert!(!sources.is_empty());

    for path in sources {
        let text = fs::read_to_string(&path).expect("read Rust source");
        for needle in needles {
            assert!(
                !text.contains(needle),
                "forbidden core coupling `{needle}` in {}",
                path.display()
            );
        }
    }

    let cargo_toml = fs::read_to_string(manifest.join("Cargo.toml")).expect("read Cargo.toml");
    for needle in ["flutter_rust_bridge", "rust_lib_flick_player"] {
        assert!(
            !cargo_toml.contains(needle),
            "forbidden crate dependency `{needle}` in core/Cargo.toml"
        );
    }
}

#[test]
fn core_has_no_flutter_bridge_or_application_api_dependency() {
    assert_absent(&[
        "flutter_rust_bridge",
        "frb_generated",
        "crate::api",
        "crate::library_scan",
        "Java_com_mossapps",
        "com/mossapps/flick",
    ]);
}
