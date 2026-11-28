//! Embeds the web UI: lists every file under `ui/` at the workspace root
//! so that `assets.rs` can include them in the binary.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        // Not what the file manager leaves behind (.DS_Store and the like).
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let ui = manifest.join("../../ui");
    let ui = ui.canonicalize().unwrap_or(ui);
    println!("cargo:rerun-if-changed={}", ui.display());

    let mut files = Vec::new();
    collect(&ui, &mut files);
    files.sort();

    let mut source = String::from("pub static EMBEDDED: &[(&str, &[u8])] = &[\n");
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let name = file.strip_prefix(&ui).expect("file is under ui/").to_string_lossy().replace('\\', "/");
        let _ = writeln!(source, "    ({name:?}, include_bytes!({:?})),", file.display().to_string());
    }
    source.push_str("];\n");

    // The guide: the documents under docs/ and the tenants' guide, in the
    // order the interface lists them.
    let root = manifest.join("../..");
    let root = root.canonicalize().unwrap_or(root);
    // (id, group, file). The id is the file's name, which is how pages
    // link to each other. docs/index.md and docs/reference/ belong to the
    // Sphinx site only (see docs/conf.py).
    source.push_str("pub static GUIDE: &[(&str, &str, &str)] = &[\n");
    for (id, group, path) in [
        ("getting-started", "Start", "docs/getting-started.md"),
        ("first-request", "Tutorials", "docs/tutorials/first-request.md"),
        ("first-tenant", "Tutorials", "docs/tutorials/first-tenant.md"),
        ("lab-with-people", "Tutorials", "docs/tutorials/lab-with-people.md"),
        ("process", "Tutorials", "docs/tutorials/process.md"),
        ("large-files", "Tutorials", "docs/tutorials/large-files.md"),
        ("people-and-labs", "Guides", "docs/people-and-labs.md"),
        ("transport", "Guides", "docs/transport.md"),
        ("records-and-replay", "Guides", "docs/records-and-replay.md"),
        ("nomad-export", "Guides", "docs/nomad-export.md"),
        ("clients", "Guides", "docs/clients.md"),
        ("tenants", "Guides", "examples/tenants/README.md"),
        ("finales2-parity", "Reference", "docs/finales2-parity.md"),
        ("architecture", "Background", "docs/architecture.md"),
    ] {
        let file = root.join(path);
        println!("cargo:rerun-if-changed={}", file.display());
        if file.is_file() {
            let _ = writeln!(source, "    ({id:?}, {group:?}, include_str!({:?})),", file.display().to_string());
        }
    }
    source.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo")).join("assets.rs");
    std::fs::write(out, source).expect("can write to OUT_DIR");
}
