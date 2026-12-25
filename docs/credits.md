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
  and registry, the Bionic sysconf, large-file, stdio, errno, fortify,
  locale, path, pthread, signal and host-libc adapters, headless Android,
  media, system and fail-closed graphics stubs,
  ELF program-header and dynamic-table inspection,
  Android packed relocations, sparse/executable ELF loading, relocated runtime
  metadata, local ELF dependency-ordered mapping, the safe JNI
  class/method/thread, object/reference, field, array and string contracts,
  JNI ABI layouts, the live host-side JNI callback
  runtime and pseudo-Java dispatch, direct-buffer/critical-array adapters,
  Nightcap-compatible display/window size handoff, the non-sensitive Roblox
  JNI constant/singleton bridge, the pseudo-Java Android object graph,
  Bionic program-header iteration, and Nightcap-compatible guest
  startup/constructor policy.
  The suggested fast flags in `src/flag_catalog.rs` are Nightcap's selection.
  Nightcap-specific patches (e.g. RequestFollowUser) are ported as injected
  resolvers.
- The OpenGL backend follows the idea of Nightcap's `opengl` backend; the code is
  Tophat's own.
- **png** (image-rs contributors, MIT or Apache-2.0) reads and writes the
  player's textures. Their names, hash and scaling follow Nightcap's
  texture_override.cc.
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
| Bionic runtime adapters | Rust C ABI shims in `src/runtime/`; only the system C ABI is delegated to the host libc |
| Vulkan loader adapter | `src/runtime/vulkan.rs`, using `ash` for its types; the host `libvulkan.so.1` is opened at run time |
| ETC2/EAC texture emulation | `src/runtime/vulkan_etc2.rs`; the GLSL shaders in `src/runtime/shaders/` are ported from Nightcap and committed with their compiled SPIR-V |
| SDL3 input, utf8proc | `winit` events, `arboard` for the clipboard and `unicode-segmentation` for characters and words |
| SDL3_ttf, fontconfig (typed text) | `epaint`, already used by egui, with the fonts in the Roblox payload; the GLSL shaders in `src/runtime/shaders/text.*` are original and committed with their compiled SPIR-V |
| WebKitGTK 6.0 (kept) | No Rust web engine can show Roblox's captchas. `src/runtime/web_window.rs` opens `libwebkitgtk-6.0.so.4` at run time in its own process; nothing links to it, and only web pages need it |
| libgamemode (kept, optional) | The client of Feral's GameMode daemon. `src/runtime/game_mode.rs` opens it at run time if it is installed |
| SDL gamepads | `src/runtime/gamepads.rs` reads the kernel's input devices directly; on Windows, XInput |
| libpulse-simple (kept) | The system's sound client, which speaks to PulseAudio and PipeWire. `src/runtime/audio.rs` opens it at run time; nothing links to it, and without it Roblox runs silently |
| Linux's C library, on Windows | In-house on Win32 (`src/runtime/windows/winlibc/`), with `windows-sys` for the declarations. `iced-x86` (MIT) decodes instructions before any are changed |
| WebKitGTK, on Windows | WebView2, the browser engine that Windows includes, through `webview2-com` (MIT) and `windows` (MIT or Apache-2.0). It contains Microsoft's WebView2 loader, under the license of the WebView2 SDK |
| PulseAudio, on Windows | WASAPI, called directly (`src/runtime/windows/wasapi.rs`) |
| EGL/GLES/OpenSL ES | fail-closed Rust stubs until a real backend is composed; no native graphics/audio dependency |

All crates are pure Rust (flate2 uses the `rust_backend` miniz_oxide
backend). No third-party C library is linked into the launcher. The runtime
shims use the host system libc only at the explicit C ABI boundary; Android
and guest code is never loaded through `dlopen`.

## mcpelauncher-linker packed relocations

`src/android_reloc.rs` is derived from the Android packed relocation and
SLEB128 decoders in
[Nightcap's mcpelauncher-linker](https://github.com/CoderDayton/nightcap/tree/main/third_party/mcpelauncher-linker).
That project is distributed under the MIT License:

```text
MIT License

Copyright (c) 2024 ChristopherHX and MCMrARM

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## JNI ABI reference

`src/runtime/jni_ffi.rs` contains original Rust declarations of the standard
JNI native/invocation slot ordering and C layouts. Nightcap's bundled Oracle
`jni.h` and `jni_md.h` were used as the ABI reference; no Oracle implementation
code is linked or redistributed here. That header is distributed under GPL-2.0
with Oracle's Classpath exception (see Nightcap's `third_party/jni/LICENSE`).

## Server locations

`config/roblox_compatibility.json` is Nightcap's list of supported Roblox
versions. `src/runtime/server_info.rs` downloads the lists of server locations
by [Nightcap](https://github.com/CoderDayton/nightcap) and
[Maneetbal](https://github.com/Maneetbal/roblox-server-locations) at run time;
Tophat does not contain them.

## Bionic ELF loading reference

`src/runtime/elf_loader.rs` and `src/runtime/elf_mapper.rs` are Rust
implementations of the PT_LOAD mapping, BSS zero-fill and dynamic-relocation
algorithms in Nightcap's bundled Bionic linker (`linker_phdr.cpp` and
`linker_relocate.cpp`). They do not link or execute the C++ linker. The
reference files carry this notice:

```text
Copyright (C) 2012, 2019 The Android Open Source Project
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.
  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS
FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING,
BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS
OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED
AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT
OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
SUCH DAMAGE.
```
