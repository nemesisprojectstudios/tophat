# Roadmap

Goal: a Rust port of the Mocktail/Nightcap launcher that runs Roblox's
Android client on Linux without an external launcher. Built minimal and
light on resources (see [memory.md](memory.md)). Foundations are reused from
Ruststrap wherever possible.

## Milestone 1 — Launcher shell + config

- [x] Crate skeleton, CI (check/test on main, PRs, dispatch), release
  workflow (all platforms on `v*` tags, `-experimental` tags are
  pre-releases), first tag `v0.0.1-beta-experimental`.
- [x] Foundations reused from Ruststrap: logging, memory hygiene, paths,
  JSON state, instance lock, progress slot, HTTP agent, launch-URI parsing,
  YAML config editor — with unit tests.
- [x] CLI: subcommands for config get/set/remove against the launcher's
  `config.yaml` (using `src/yamlcfg.rs`), state init.
- [x] Config schema: the launcher's own `config.yaml` defaults (Nightcap-based
  schema), written once and never overwritten (comments preserved by
  `yamlcfg`).
- [x] egui UI shell reusing Ruststrap's layout: Home (status + log),
  Fast Flags (fflags.json editor), Settings (Nightcap config options),
  About. Launch buttons disabled until the runtime lands.
- [x] Minimal headless run mode: `tophat launch [uri]` parses a launch URI
  and logs the join data.

## Milestone 2 — Payload management (done except the readiness canary)

- [x] Payload store (`src/payload.rs`, ported from Nightcap's
  `payload_store.cc`/`state_file.cc`): hardened manifest reads, atomic
  writes, crash-safe publish with recovery markers, rollback, garbage
  collection, store lock. CLI: `tophat payload status|garbage`.
- [x] APK download with signature and ABI checks: `src/apksig.rs` ports
  Nightcap's `apk_signature.cc` (v2/v3 verification, pure-Rust crypto,
  pinned Roblox certificates); `src/provider.rs` ports
  `apkpure_provider.cc` (metadata parsing, trusted-URL policy, verified
  downloads). CLI: `tophat provider latest|urls|fetch`. Live-verified
  against api.pureapk.com.
- [x] Payload integrity verification (`src/integrity.rs`, ported from
  Nightcap's `payload_integrity.cc`): layout and metadata schema checks,
  SHA-256 of libraries/APKs/asset tree. CLI `tophat payload verify <dir>`.
- [x] Candidate approval receipts (`src/approval.rs` + pure-Rust ELF build-ID
  reader `src/elfid.rs`, ported from Nightcap's `candidate_approval.cc`):
  immutable generations, canary attestations, activation validation.
  CLI `tophat approval create|validate`.
- [ ] Readiness canary spawn (Nightcap's `readiness_canary.cc`): deferred
  until the Android runtime exists (milestone 3) — it spawns the runtime
  binary and validates its graphics logs, and depends on the compatibility
  catalog / host ABI deriver.
- [x] Roblox version/channel resolution (ported from Ruststrap's
  `deployment.rs`; CLI `tophat version [channel]`). Uses the public
  WindowsPlayer deployment info because the Android endpoint is not
  publicly readable; the Android payload guid still comes from the APK.

## Milestone 3 — Android runtime (current)

Roblox is playable on Linux with video, sound, mouse and keyboard (RTX 2060).
On Windows, the one game tested disconnects with error 304. Items below stay
open until every part of them is checked with the real payload.

- [x] ZIP archive reading and safe extraction (`src/ziparchive.rs`, ported
  from Nightcap's `zip_archive.cc`; flate2 + crc32fast, no minizip).
  CLI `tophat zip list|read|extract|extract-prefix`. Validated on the real
  Roblox APK.
- [x] Android manifest parsing (`src/androidmanifest.rs`) and APK bundle
  assembly (`src/bundle.rs` + libelf-free ELF inspection in `src/elfid.rs`).
  CLI `tophat apk identity`, `tophat payload prepare`. Validated end-to-end
  on the real Roblox APK: payload 24086-b058394e… prepared and re-verified.
- [x] Payload store staging (`PayloadStore::stage` in `src/payload.rs`):
  immutable read-only store trees, re-verification after copy, quarantine
  on collision. CLI `tophat payload stage`. Validated on the real payload.
- [x] Activation manifest, exact-supported check, promote and import
  (`PayloadStore::promote`/`import` in `src/payload.rs`). CLI
  `tophat payload promote|import`. The full pipeline — download, signature
  verify, prepare, stage, promote — is validated on the real Roblox APK.
- [x] Runtime paths and active-payload confinement (`src/runtime/paths.rs`):
  resolve the active payload, export runtime paths and publish the
  `rbx_bin` asset/library links. CLI `tophat runtime paths|activate`.
  Validated with the real Roblox payload.
- [x] Launch contract and URI parsing (`src/runtime/launch.rs`,
  `src/runtime/launch_uri.rs`): parse modern, direct, classic and WebView
  `launchGame` requests, enforce origin policy and inject user resolvers.
  CLI `tophat runtime launch-uri|launch-game`.
- [x] Linker symbol policy and registry (`src/runtime/linker.rs`): keep
  host-incompatible Bionic exports out of other SONAMEs, block Roblox
  Crashpad JNI entry points, and merge per-SONAME exports. Dynamic ELF
  loading and synthetic-library handles remain pending.
- [x] Bionic sysconf adapter (`src/runtime/bionic_sysconf.rs`): translate the
  observed Android names to host values, keep Android's 100 Hz clock ticks,
  and reject unknown names without calling the host.
- [x] Bionic large-file adapter (`src/runtime/bionic_large_file.rs`): preserve
  signed 64-bit offsets for pread, pwrite and lseek, with host errors returned
  as `io::Result` and C ABI wrappers that preserve errno.
- [x] Startup symbol resolution (`src/runtime/linker.rs`, `src/runtime/errno.rs`):
  register per-SONAME sysconf/large-file shims, resolve registered exports before
  an injected host fallback, apply legacy export filtering, and keep blocked
  Roblox Crashpad JNI entry points unresolved. Bionic-only imports fall back only
  to explicit synthetic shims, never legacy host entries. `GuestLibrary` accepts
  this resolver; no process-global symbols are registered.
- [x] ELF program-header inspection (`src/elfid.rs`): bounded ELF32/ELF64
  program-header reads and `PT_GNU_EH_FRAME` validation. CLI
  `tophat elf validate <library.so>`; validated on the real Roblox library.
- [x] ELF dynamic tables, symbols and Android APS2 packed relocations
  (`src/elfid.rs`, `src/android_reloc.rs`): bounded dynamic entries,
  virtual-address mapping, plain RELA/REL readers, bounded dynamic-string and
  symbol lookups, and callback-based packed decoding. CLI
  `tophat elf relocations <library.so>` resolves symbol names; validated on the
  real Roblox library (591,255 packed relocations and `__cxa_finalize` as the
  first PLT symbol). Executable memory mapping remains pending.
- [x] Sparse ELF memory images and dynamic relocation
  (`src/runtime/elf_loader.rs`): copy PT_LOAD data, zero-fill BSS, enforce a
  512 MiB image cap and checked virtual addresses, cache symbol resolution,
  and apply common x86, x86-64 and AArch64 relocations. CLI
  `tophat elf load <library.so> [load-bias]` inspects the non-executable
  image. The real payload loaded as three segments (135,839,464 bytes); a
  validation probe applied all 591,816 dynamic relocations with stubbed
  external addresses. Entry-point calls remain pending.
- [x] Executable ELF mapping (`src/runtime/elf_mapper.rs`): reserve a
  private span, relocate against the actual load bias, drop the sparse image,
  map file-backed segments, apply bounded logged writes, zero BSS/partial
  pages, reject shared or writable-executable pages, and unmap on drop.
  The real payload mapped
  successfully and every mapped segment matched the relocated sparse-image
  hashes. No entry point is called.
- [x] Relocated ELF runtime metadata (`RuntimeMetadata` in
  `src/runtime/elf_mapper.rs`): ELF entry/type, dependencies, SONAME, legacy
  init/fini functions, and init/fini arrays read after relocation. The real
  payload exposed 10 dependencies, `libroblox.so`, 2,361 initializers and three
  finalizers; initializer pointers were verified inside the mapping.
- [x] Guest startup composition (`src/runtime/guest.rs`, `src/elfid.rs`):
  bounded named dynamic-symbol lookup, executable-address and host-CPU
  validation, Nightcap's default constructor skip, explicit constructor replay,
  main-thread attachment, `JNI_OnLoad` invocation with JNI-version validation,
  VM/environment table restoration afterward, and reverse finalization. A
  synthetic x86-64 guest verified the calls and deliberate table replacement.
  The explicit live probe replays constructors and runs asset-path setup, global
  and adapter init, client settings init, post-client settings, app-bridge app
  start, V2 initialization, task scheduler foreground, StartApp, Lua startup, and
  AppReady for the real Roblox 2.749.1427 payload; `JNI_OnLoad` returned JNI 1.6.
  Pthread key cleanup supports destructor-time key access without re-entering
  destroyed Rust TLS. Pending JNI exceptions are rejected after guest
  initialization and each startup call. Guest process-destructor ownership,
  thread-local destructor ownership and idempotent finalization are implemented.
  The probe and launch end with `_exit`, because Roblox's worker threads cannot
  be joined. This was validated with the real payload.
- [x] Bionic program-header iteration (`src/runtime/guest_images.rs`):
  stable guest image registration, ELF program-header snapshots, callback
  iteration without registry-lock re-entrancy, and automatic unregistration on
  unmap. The linker resolves `dl_iterate_phdr` to this shim instead of glibc,
  allowing Roblox's own symbol lookup to see privately mapped guest libraries.
- [x] Local ELF dependency composition (`src/runtime/dependency.rs`): map
  regular local `DT_NEEDED` libraries dependency-first, resolve their exported
  symbols into later mappings, retain filtered host/synthetic fallback for
  system libraries, and reject cycles, links, unsafe names and incompatible
  ELF identities. `GuestLibrary::load_with_dependencies` keeps this opt-in and
  preserves the default constructor-skip policy; the explicit
  `tophat runtime initialize <library.so>` probe selects constructor replay
  before the headless startup sequence. A synthetic end-to-end test covers dependency
  construction, initialization and finalization, including the explicit replay
  policy. The real payload passed the probe as described above.
- [x] Safe JNI core model (`src/runtime/jnivm.rs`, `src/runtime/jni_string.rs`):
  opaque VM/environment/object/method/string handles, class and method
  interning, stable class/string storage, native-method registration,
  per-thread attach/detach state, object/reference and field storage, boxed
  array storage, pending exceptions, JNI status/version constants, and
  Nightcap-compatible modified UTF-8/UTF-16 conversion.
- [x] Live host-side JNI callbacks (`src/runtime/jni_runtime.rs`): stable
  C-compatible VM/environment tables, weak pointer registries, per-thread
  attachment, class/method lookup, native registration, object allocation,
  local/global/weak references, primitive and object fields, primitive and
  object arrays with stable element pointers and bounded region copies, string
  access and regions, pending exceptions, `GetJavaVM`, direct buffers,
  critical arrays, reflected handles, and explicit argument/version
  validation. Host-registered pseudo-Java handlers support instance, static,
  nonvirtual and constructor dispatch in plain/`V`/`A` forms, with getter and
  field fallback. Unsupported slots retain inspection stubs; no Android guest
  code is executed yet.
- [x] JNI C ABI layouts and inspection stubs (`src/runtime/jni_ffi.rs`): exact
  234-slot native and 8-slot invocation tables, C handle/record/value layouts,
  bounds-checked slot access, and 64-bit zero-return fallback stubs with JNI
  1.6 `GetVersion`. Byte offsets were checked against a C `offsetof` probe.
  Plain, `V` and `A` dispatch is implemented; x86-64 Linux variadic decoding
  is tested with register and stack arguments, while unsupported targets and
  malformed signatures fail closed.
- [x] Nightcap display handoff and non-sensitive Roblox JNI bridge
  (`src/runtime/display_size.rs`, `src/runtime/jni_roblox.rs`): parse
  `WIDTHxHEIGHT` overrides with the 1920x1080 fallback, use them in Android
  window/configuration stubs, and provide stable pseudo-Java singleton objects,
  common package/URL/locale constants, display dimensions and safe primitive
  results. Existing field values and registered handlers retain priority;
  exact-signature argument handling covers service selection, feature queries,
  identity hashes, native-helper lookup and dialog IDs, and numeric getter
  results are coerced to the JNI return type. Identity, attestation, audio,
  graphics and unsupported calls remain fail-closed. Synthetic tests cover
  constants, singleton identity, display results and stateful argument handling
  without executing Roblox code.
- [x] Pseudo-Java Android object graph (`src/runtime/jni_roblox_graph.rs`):
  initialize Nightcap's context/activity/window/surface/package/display links
  and non-sensitive scalar/string state once per JNI VM. Named instance and
  static field storage in `src/runtime/jnivm.rs` lets normal field IDs retrieve
  those values across object signatures while preserving primitive type checks.
  Identity, attestation, audio and graphics fields remain unset. Synthetic
  tests cover graph links, field-ID lookup and display values.
- [x] Startup bridges (`src/runtime/startup_bridges.rs`,
  `src/runtime/android_assets.rs`): NativeSettings, storage, base-URL and
  first-install calls in Nightcap's order, a payload-backed `AAssetManager`
  with an overlay folder, and notification listeners. Validated
  with the real Roblox 2.749.1427 payload.
- [x] Game window and main loop (`src/runtime/window.rs`,
  `src/runtime/windowed.rs`): a winit window on Wayland or X11, startup on its
  own thread, Roblox's main-thread message pump, and the stop sequence on close.
  Validated with the real payload on Hyprland.
- [ ] Vulkan presentation (`src/runtime/vulkan.rs`, `src/runtime/guest_dl.rs`):
  Android's Vulkan loader on the host's, the window surface, present-mode
  policy and resizes. ETC2/EAC textures are decoded by a compute shader
  (`src/runtime/vulkan_etc2.rs`). Works with a stand-in library on a software
  driver. The real login screen renders on an Intel GPU; NVIDIA is pending.
- [ ] Input (`src/runtime/input.rs`, `src/runtime/text_editor.rs`,
  `src/runtime/jni_text_box.rs`): mouse, keyboard, mouse lock, text boxes and
  the clipboard, with the typed text drawn by `src/runtime/text_overlay.rs`
  and `src/runtime/vulkan_text.rs`. Works with a stand-in library on X11; the
  real payload and touch are pending. Controllers (`src/runtime/gamepads.rs`)
  work with an imitated kernel device.
- [ ] Signing in (`src/runtime/client_settings.rs`,
  `src/runtime/browser_tracker.rs`, `src/runtime/message_bus.rs`): current
  settings, a browser ID and answers to Roblox's app requests. Verification
  and captcha pages open through `src/runtime/web_pages.rs`. The session is
  kept between launches by `src/runtime/session.rs`. The real payload is pending.
- [ ] Sound (`src/runtime/audio.rs`): FMOD's output through PulseAudio or
  PipeWire. Game sound works with the real payload; voice chat
  (`src/runtime/voice_chat.rs`) works with a stand-in library.
- [ ] Games (`src/runtime/games.rs`): joining from Roblox's app, web pages and
  links, switching, resizing and leaving. Works with a stand-in library; the
  real payload is pending.
- [ ] Runtime composition: spawn the Android runtime against a staged
  payload. `tophat runtime load <library.so>` maps and relocates the real
  Roblox payload with the filtered host resolver and reports metadata without
  calling guest code. Import resolution, mapping and relocation pass for the
  inspected payload. The opt-in dependency loader and explicit `runtime
  initialize` command replays constructors and completes the headless startup
  sequence through app-bridge app start, V2 initialization, task scheduler
  foreground, StartApp, Lua startup, and AppReady on the real payload.
  `tophat launch` now activates the active payload and keeps the guest alive until
  SIGINT/SIGTERM and then exits without tearing down the running guest.
  Full guest lifecycle ownership, guest JNI dispatch and the remaining host bridges are
  still being completed.

## Milestone 3 — Android runtime (the hard part)

Incremental ports, each behind tests and benchmarks:

1. [x] Runtime paths, active-payload activation and launch URI parsing
2. [x] libc/Bionic shim pieces needed by the inspected payload (sysconf,
   large-file, stdio, errno, fortify, locale, path, pthread, signal and
   host-libc adapters plus filtered registry resolution are implemented)
3. [ ] JNI dispatch surface the client touches (generic safe model, ABI
   layouts, host callbacks, dispatch, the non-sensitive Roblox bridge and
   Android object graph are implemented; identity/attestation and remaining
   host bridges are pending)
4. [ ] ELF entry-point and initialization composition for `libroblox.so`
   (guest startup and synthetic calls are implemented; real payload validation
   and the remaining runtime bridges are pending)
5. [ ] Graphics presentation (Vulkan/OpenGL), audio, input, webview

Mocktail is ~3,600 C/C++ files plus ~400 assembly (`.S`) files; expect this
milestone to take the longest. Do not start it before milestones 1–2 are
usable.

Porting rule: the target is the **C, C++ and Python code**. Assembly (`.S`)
files may stay in the codebase where needed — they are not part of the port
scope.

## Milestone 4 — Desktop experience

- [x] Window (egui/glow): install, play and all settings (`src/ui.rs`,
  `src/settings.rs`).
- [x] Fast flags editor and profiles (`src/ui/flags.rs`, `src/ui/profiles.rs`).
- [x] Roblox settings editor (`src/roblox_settings.rs`).
- [x] App menu entry that opens Roblox links on Linux (`src/desktop.rs`).
- [x] The same on Windows.
- [x] The Android client on Windows (`docs/windows.md`), checked under Wine.
- [x] A live test on a Windows PC: a real graphics driver (GT 720), the saved
  sign-in, joining a game and the web pages (WebView2).

## Explicitly out of scope

- Multi-instance launching (Roblox's terms prohibit it; Mocktail agrees).
- A plugin/ecosystem system, custom asset packs, theming engines.
- macOS or mobile targets; Linux and Windows x64 only. Everything Roblox calls
  is declared `sysv64`, which other processors do not have.
