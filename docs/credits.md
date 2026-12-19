# Third-Party Credits

Tophat ports and reuses code from the following projects. This file records
the origin of reused code and the pure-Rust replacements chosen for C
dependencies.

## Ported source projects

- **Nightcap** (https://github.com/CoderDayton/nightcap), a fork of
  **Mocktail** (https://github.com/komaruworld/mocktail), both Apache-2.0.
  Tophat ports Nightcap's update/payload chain and runtime foundations:
  payload store, payload integrity, APKPure provider, APK signature
  verification, APK bundle preparation, compatibility catalog, candidate
  approval, ZIP archive handling, Android manifest parsing, runtime paths,
  launch URI parsing, the experience launch contract, linker symbol policy
  and registry, the Bionic sysconf and large-file adapters, and runtime
  command-line parsing and ELF program-header validation. Nightcap-specific patches (e.g.
  RequestFollowUser) are ported as injected resolvers.
- **Ruststrap** (Ruststrap contributors, MPL-2.0). Foundation modules keep
  their original MPL-2.0 SPDX headers: logger, memory, lock, progress, http,
  gamejoin, yamlcfg, paths, state. New Tophat code is Apache-2.0, matching
  upstream Mocktail. See README.md "Licensing".

## Pure-Rust replacements for C dependencies

When a Nightcap component depends on a C library, Tophat uses a pure-Rust
crate or an in-house parser instead, preferring crates already in the
dependency tree:

| Nightcap dependency | Tophat replacement |
|---|---|
| OpenSSL (APK signatures) | `rsa`, `p256`, `p384`, `sha2`, `x509-parser`, `subtle` crates |
| libelf (build IDs, ELF inspection) | in-house offset-based ELF parser (`src/elfid.rs`) |
| minizip (ZIP archives) | `flate2` (raw DEFLATE) + `crc32fast`, central directory parsed in-house (`src/ziparchive.rs`) |
| libcurl (URL parsing) | in-house strict parsers (`src/provider.rs`, `src/runtime/launch_uri.rs`); the `url` crate is used where normalization is acceptable |
| nlohmann/json | `serde_json` |

All crates are pure Rust (flate2 uses the `rust_backend` miniz_oxide
backend). No C library is linked into the launcher.
