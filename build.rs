//! Bundles the project's `.env` into the binary, so an installed `agentcli`
//! (`make install`) has its config no matter which directory it runs in.
//! `src/main.rs` reads the copy through `include_str!`. Without a `.env` the
//! bundle is empty and the build still succeeds.

use std::path::Path;
use std::{env, fs};

fn main() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(".env");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("bundled.env");

    // Rebuild when `.env` is added, edited or removed.
    println!("cargo:rerun-if-changed=.env");

    let contents = fs::read_to_string(&src).unwrap_or_default();
    fs::write(&out, contents).unwrap();
}
