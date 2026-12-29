//! Bundles the docs site's pages, in the order of its sidebar.

use std::fmt::Write;
use std::path::Path;
use std::{env, fs};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let navigation = root.join("sites/www/src/lib/navigation.ts");
    println!("cargo:rerun-if-changed={}", navigation.display());
    let sidebar = fs::read_to_string(navigation).expect("read navigation.ts");
    let mut pages = String::from("&[\n");
    for entry in sidebar.split("{ id: \"").skip(1) {
        let (id, _) = entry.split_once('"').expect("a quoted id");
        // The one page outside its section's folder.
        let file = if id == "reference/spec" { "spec" } else { id };
        let file = root.join(format!("docs/{file}.md"));
        println!("cargo:rerun-if-changed={}", file.display());
        let file = file.display().to_string();
        writeln!(pages, "    ({id:?}, include_str!({file:?})),").expect("written");
    }
    pages.push(']');
    let out = env::var("OUT_DIR").expect("OUT_DIR");
    fs::write(Path::new(&out).join("pages.rs"), pages).expect("write pages.rs");
}
