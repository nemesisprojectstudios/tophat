# Tophat pickup

Checkpoint: `13aac03` plus the lifecycle and active-payload launch work in the current change.

## Completed increments

1. Payload download, verification, preparation, staging, promotion, and active-payload path confinement are implemented and validated with the real Roblox payload pipeline.
2. ELF inspection, sparse loading, executable mapping, relocation, dependency ordering, and guest image iteration are implemented.
3. The JNI core, C ABI tables, host callbacks, pseudo-Java dispatch, Android object graph, and non-sensitive Roblox bridges are implemented.
4. The explicit `runtime initialize` probe replays 2,361 constructors and completes asset-path setup, global/adapter init, client settings, app-bridge app start, V2 init, task scheduler foreground, StartApp, StartLua, and AppReady on Roblox 2.749.1427.
5. Pending JNI exceptions are checked after guest initialization and each startup call. The semaphore waiter decrement and destructor-safe pthread TLS cleanup are fixed.
6. Guest `atexit` and `__cxa_atexit` registrations are owned per mapped guest instead of entering the host process registry. Finalization drains them in LIFO order, runs ELF finalizers, handles optional `JNI_OnUnload`, restores JNI tables, detaches JNI, and is idempotent.
7. The probe and `tophat launch` share one headless startup routine. The probe now finalizes normally instead of calling `_exit`.
8. `tophat launch` resolves and activates the active payload, passes canonical launch JSON for joinable URIs, keeps the guest alive until SIGINT/SIGTERM, and then finalizes it. Home launch uses the default headless parameters.

## Validation of this change

- 233 unit tests pass, including destructor registry, LIFO draining, idempotent finalization, and linker fallback checks.
- `cargo clippy --locked -- -D warnings` and `cargo build --release --locked` pass.
- A release-mode launch smoke test without an active payload returns the expected `no active payload to launch` error.
- The real payload assets were unavailable after the sandbox reset. The previous startup probe passed, but the new real-payload teardown and launch paths still need a live test.

## Remaining increments

1. Re-run the real-payload startup probe and a signal-driven launch/teardown test; fix any destructor or finalizer ordering issues demonstrated there.
2. Add the remaining Nightcap NativeSettings and app-bridge notification-listener startup bridges.
3. Implement windowed surface/lifecycle callbacks and full Android runtime composition.
4. Add owned thread-local destructor handling. Forwarding `__cxa_thread_atexit_impl` to the host remains a known teardown risk.
5. Complete dependency finalizer ownership and full guest lifecycle coverage beyond the root library.
