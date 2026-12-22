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

## Validation of this change

- 240 unit tests pass in debug and optimized builds, including race tests that hung on the previous code.
- A C stand-in library with the same entry points and live workers exits cleanly from `runtime initialize`; the previous code crashed with SIGSEGV every time.
- Benchmarks (4-core cloud VM; run with `cargo test --release -- --ignored bench --nocapture --test-threads 1`):

| Call | Before | After |
|---|---|---|
| `pthread_getspecific`, 4 threads | 995 ns | 5 ns |
| rwlock read lock and unlock | 157 ns | 22 ns |
| recursive mutex lock and unlock | 205 ns | 26 ns |
| JNI environment lookup, 4 threads | 834 ns | 11 ns |
| JNI `ExceptionCheck`, 4 threads | 1430 ns | 762 ns |

- The real payload has not been run with these changes.

## Remaining increments

1. Run the real-payload startup probe and a signal-driven `tophat launch` on the owner's machine.
2. Measure the single JNI `Vm` lock under real startup before redesigning it. It is what remains of the `ExceptionCheck` cost above.
3. Add the remaining Nightcap NativeSettings and app-bridge notification-listener startup bridges.
4. Implement the window, surface and lifecycle callbacks, and replace the blocking wait in `tophat launch` with the main-thread message pump.
5. Continue in this order: Vulkan rendering, input, login and web views, joining games, audio, then the remaining Nightcap features.
