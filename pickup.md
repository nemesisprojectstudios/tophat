# Tophat pickup

Checkpoint: guest thread, lock and exit fixes on top of `dc57917`.

## Owner decisions

- Done means: log in, join a game and play with video, sound, mouse and keyboard. After that, full Nightcap feature parity.
- Optimize for stutter and FPS first, then RAM. Record a before and after measurement for each optimization. `opt-level` may change if benchmarks support it.
- Prefer Rust and Rust alternatives to C libraries. Assembly and larger C libraries may stay, but must be documented in `docs/credits.md`.
- Graphics: Vulkan first. Test machine: up-to-date Arch Linux x86_64, RTX 2060, Hyprland (Wayland).
- Windows only has to build and pass tests until Linux works.
- Each milestone ends with a live test on the owner's machine. Do not call real-payload behavior working before that.

## Completed increments

1. Payload download, verification, preparation, staging, promotion, and active-payload path confinement are implemented and validated with the real Roblox payload pipeline.
2. ELF inspection, sparse loading, executable mapping, relocation, dependency ordering, and guest image iteration are implemented.
3. The JNI core, C ABI tables, host callbacks, pseudo-Java dispatch, Android object graph, and non-sensitive Roblox bridges are implemented.
4. The explicit `runtime initialize` probe replays 2,361 constructors and completes asset-path setup, global/adapter init, client settings, app-bridge app start, V2 init, task scheduler foreground, StartApp, StartLua, and AppReady on Roblox 2.749.1427.
5. Pending JNI exceptions are checked after guest initialization and each startup call. The semaphore waiter decrement and destructor-safe pthread TLS cleanup are fixed.
6. Guest `atexit` and `__cxa_atexit` registrations are owned per mapped guest instead of entering the host process registry. `GuestLibrary::finalize` drains them in LIFO order, runs ELF finalizers, handles optional `JNI_OnUnload`, restores JNI tables, detaches JNI, and is idempotent. It is only safe for a guest without running threads.
7. The probe and `tophat launch` share one headless startup routine. Like Nightcap, both end with `_exit` once the guest has started: Roblox's workers cannot be joined, so destroying statics or unmapping code under them crashes.
8. `tophat launch` resolves and activates the active payload, passes canonical launch JSON for joinable URIs, keeps the guest alive until SIGINT/SIGTERM, and then exits. A second signal quits a stuck launch. Home launch uses the default headless parameters.
9. Guest `thread_local` destructors are owned by Tophat (`src/runtime/bionic_pthread.rs`): they run newest first, before pthread key destructors, on return and on `pthread_exit`, and are skipped if their guest was unloaded.
10. Failed compare-and-swap calls in the once, rwlock, semaphore, mutex and condition-variable shims refresh the expected value. Before, racing threads could spin forever.
11. The startup bridges in `src/runtime/startup_bridges.rs` run in Nightcap's order: NativeSettings (reapplied after client settings), asset manager, storage manager, base-URL protocol and `setIsFirstInstall`. Missing entry points are logged and skipped. `tophat launch` publishes the payload's real version to the guest.
12. `src/runtime/android_assets.rs` serves `AAssetManager` from the payload, with `TOPHAT_ASSET_OVERLAY_DIR` on top. Before, every open failed.
13. App-bridge and data-model notifications reach their listeners and are logged by type and size only, because payloads can hold account data.
14. `tophat launch` opens a window (`src/runtime/window.rs`, winit: Wayland and X11) unless `runtime.headless` is true. Roblox's constructors and `JNI_OnLoad` run on the main thread and the rest of startup on its own thread, while the main thread serves the window, the task-scheduler foreground call and `nativeCallMessagesFromMainThread` (`src/runtime/windowed.rs`). Closing the window or Ctrl+C runs pause, background and destroy, limited to 5 seconds.

## Validation of this change

- 245 unit tests pass in debug and optimized builds, including race tests that hung on the previous code.
- A C stand-in library with the same entry points and live workers exits cleanly from `runtime initialize`; the previous code crashed with SIGSEGV every time. An extended one confirmed the startup order, string and field values, an asset read and a notification.
- Benchmarks (4-core cloud VM; run with `cargo test --release -- --ignored bench --nocapture --test-threads 1`):

| Call | Before | After |
|---|---|---|
| `pthread_getspecific`, 4 threads | 995 ns | 5 ns |
| rwlock read lock and unlock | 157 ns | 22 ns |
| recursive mutex lock and unlock | 205 ns | 26 ns |
| JNI environment lookup, 4 threads | 834 ns | 11 ns |
| JNI `ExceptionCheck`, 4 threads | 1430 ns | 762 ns |

- The window was checked with a stand-in payload on Weston (native Wayland) and X11: open, resize, close, Ctrl+C and a hung shutdown.
- The main loop makes about 8,000 polls a second and used 14% of a core on the cloud VM, where a bare 100 us sleep loop alone costs 11.5%. Measure it on real hardware.
- Owner test at `6e2e60d` on Arch Linux with Roblox 2.749.1427: headless `tophat launch` ran 2,361 constructors, reported `APP_STARTED` and `APP_READY` about 3 seconds after launch, found every bridge entry point, ran for 38 seconds and exited with code 0 on Ctrl+C. The window has not been tested with the real payload.

## Remaining increments

1. Test the window on Hyprland: open, tile, resize, close.
2. Measure the single JNI `Vm` lock under real startup before redesigning it. It is what remains of the `ExceptionCheck` cost above.
3. Vulkan: `ANativeWindow` and `vkCreateAndroidSurfaceKHR` on the winit window. Then start Roblox with windowed parameters, and pass surface changes and the display refresh rate.
4. Continue in this order: input, login and web views, joining games, audio, then the remaining Nightcap features.

## Known gaps

- Cookies, the user ID and platform headers are not passed to NativeSettings until login exists.
- `Vm::set_instance_field_named` stores values per class, not per object. This is only correct for classes with a single live object; fix it before starting games, which allocates parameter objects repeatedly.
- Roblox still gets headless start parameters behind the window, because the graphics stubs cannot render. `JNIAppLifecycleNativeAdapter.setActive`, `nativeOnFragmentStart` and the display refresh rate belong to the switch.
- The main loop always rests by sleeping. Nightcap spins or uses TPAUSE without a performance governor to keep the CPU clock up. Port that with rendering, when frame times can be measured.
- JNI exceptions are stored per VM, not per thread, so one thread can see another's.
- winit panics if `libxkbcommon-x11` is missing on X11. GNOME on Wayland shows no title bar.
