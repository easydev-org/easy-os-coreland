#!/usr/bin/env python3
# miniz_rlib.py — write a MINIMAL standalone Cargo.toml for a copied miniz_oxide
# subcrate: only [package]+[lib] and the one real dep (adler2). Drop benches, tests,
# the multi-line authors array, and the optional std-only rustc-std-workspace deps.
# Usage: miniz_rlib.py <path-to-Cargo.toml>
import sys
p = sys.argv[1]
# Ignore the original entirely; emit a known-good minimal manifest. The crate source
# in ./src is the upstream miniz_oxide; it needs only adler2 (default-features=false).
out = '''[package]
name = "miniz_oxide"
version = "0.8.9"
edition = "2021"
license = "MIT OR Zlib OR Apache-2.0"

[lib]
name = "miniz_oxide"
path = "src/lib.rs"

[dependencies]
adler2 = { version = "2.0", default-features = false }

[workspace]
'''
open(p, "w").write(out)
print("wrote minimal miniz Cargo.toml")
