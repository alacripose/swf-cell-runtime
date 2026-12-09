//! The build's own identity, derived from the source it was built from.
//!
//! A time stamp identifies when, not what: any later rebuild of unchanged code
//! produces a new stamp and silently invalidates every receipt. This hashes the
//! crate's sources, probes and manifest, so two builds of the same code carry
//! the same identity and a change to any of them changes it.

use std::fs;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            files.push(path);
        }
    }
}

fn main() {
    let mut files = Vec::new();
    collect(Path::new("src"), &mut files);
    collect(Path::new("probes"), &mut files);
    files.push(PathBuf::from("Cargo.toml"));
    files.sort();

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    println!("cargo:rerun-if-changed=build.rs");
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let bytes = fs::read(file).unwrap_or_default();
        // One separator form, so the identity is a function of the path as
        // written, not of the platform's directory syntax.
        let path = file.to_string_lossy().replace('\\', "/");
        for byte in path.as_bytes().iter().copied().chain(bytes) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    println!(
        "cargo:warning=identity {hash:016x} over {} file(s)",
        files.len()
    );
    println!("cargo:rustc-env=SWF_BUILD_ID=swf-cell-runtime src {hash:016x}");
}
