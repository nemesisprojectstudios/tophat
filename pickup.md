Here's the cleaned text with numbered tags removed:

---

# Tophat pickup

Checkpoint: Roblox renders its login screen. DNS, certificates, and mouse, keyboard and text input need a live test.

## Owner decisions

- Done means: log in, join a game and play with video, sound, mouse and keyboard. After that, full Nightcap feature parity.
- Optimize for stutter and FPS first, then RAM. Record a before and after measurement for each optimization. `opt-level` may change if benchmarks support it.
- Prefer Rust and Rust alternatives to C libraries. Assembly and larger C libraries may stay, but must be documented in `docs/credits.md`.
- Graphics: Vulkan first. Test machine: up-to-date Arch Linux x86_64, RTX 2060, Hyprland (Wayland).
- On Windows, Tophat runs only the Android version, like on Linux. It no longer installs or starts Roblox's own Windows app. This lives on its own branch for now.
- Each milestone ends with a live test on the owner's machine. Do not call real-payload behavior working before that.

## Completed increments

- Payload download, verification, preparation, staging, promotion, and active-payload path confinement are implemented and validated with the real Roblox payload pipeline.
- ELF inspection, sparse loading, executable mapping, relocation, dependency ordering, and guest image iteration are implemented.
- The JNI core, C ABI tables, host callbacks, pseudo-Java dispatch, Android object graph, and non-sensitive Roblox bridges are implemented.
- The explicit `runtime initialize` probe replays 2,361 constructors and completes asset-path setup, global/adapter init, client settings, app-bridge app start, V2 init, task scheduler foreground, StartApp, StartLua, and AppReady on Roblox 2.749.1427.
- Pending JNI exceptions are checked after guest initialization and each startup call. The semaphore waiter decrement and destructor-safe pthread TLS cleanup are fixed.
- Guest `atexit` and `__cxa_atexit` registrations are owned per mapped guest instead of entering the host process registry. `GuestLibrary::finalize` drains them in LIFO order, runs ELF finalizers, handles optional `JNI_OnUnload`, restores JNI tables, detaches JNI, and is idempotent. It is only safe for a guest without running threads.
- The probe and `tophat launch` share one headless startup routine. Like Nightcap, both end with `_exit` once the guest has started: Roblox's workers cannot be joined, so destroying statics or unmapping code under them crashes.
- `tophat launch` resolves and activates the active payload, passes canonical launch JSON for joinable URIs, keeps the guest alive until SIGINT/SIGTERM, and then exits. A second signal quits a stuck launch. Home launch uses the default headless parameters.
- Guest `thread_local` destructors are owned by Tophat (`src/runtime/bionic_pthread.rs`): they run newest first, before pthread key destructors, on return and on `pthread_exit`, and are skipped if their guest was unloaded.
- Failed compare-and-swap calls in the once, rwlock, semaphore, mutex and condition-variable shims refresh the expected value. Before, racing threads could spin forever.
- The startup bridges in `src/runtime/startup_bridges.rs` run in Nightcap's order: NativeSettings (reapplied after client settings), asset manager, storage manager, base-URL protocol and `setIsFirstInstall`. Missing entry points are logged and skipped. `tophat launch` publishes the payload's real version to the guest.
- `src/runtime/android_assets.rs` serves `AAssetManager` from the payload, with `TOPHAT_ASSET_OVERLAY_DIR` on top. Before, every open failed.
- App-bridge and data-model notifications reach their listeners and are logged by type and size only, because payloads can hold account data.
- `tophat launch` opens a window (`src/runtime/window.rs`, winit: Wayland and X11) unless `runtime.headless` is true. Roblox's constructors and `JNI_OnLoad` run on the main thread and the rest of startup on its own thread, while the main thread serves the window, the task-scheduler foreground call and `nativeCallMessagesFromMainThread` (`src/runtime/windowed.rs`). Closing the window or Ctrl+C runs pause, background and destroy, limited to 5 seconds.
- `src/runtime/guest_dl.rs` answers Roblox's `dlopen`, `dlsym`, `dlclose` and `dlerror` from the shim registry. Before, they reached glibc, so Roblox could have loaded host libraries with a different ABI. Unknown libraries fail and are logged.
- `src/runtime/vulkan.rs` is Android's `libvulkan.so` on top of the host loader. It swaps the surface extension names, creates the surface from the winit window, fills in Wayland's undefined extent, chooses the present mode and image count from `graphics.vsync` and `graphics.frame_rate_limit`, and accepts suboptimal swapchains. Every other call is the driver's own function.
- With a window, Roblox starts with windowed parameters, `setActive`, `nativeOnFragmentStart` and the display refresh rate. A resize that has settled for 100 ms is sent through `nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams`. Shader compilation on several threads is disabled for NVIDIA, as in Nightcap.
- `src/runtime/vulkan_etc2.rs` emulates ETC2 and EAC textures on GPUs without them. A compute shader decodes each upload in a companion command buffer submitted right before Roblox's own, so there is no CPU decoding, copying or waiting, and Roblox's compute state is untouched. Transfer-only queues are hidden, because they cannot run the shader. GPUs with ETC2 use the driver's functions directly.
- `src/runtime/bionic_dns.rs` converts `getaddrinfo` results to Bionic's layout, flags and error numbers, as Nightcap does. Before, glibc's layout reached Roblox, which then read no address for any server. Crash-upload hosts do not resolve. Roblox's certificate paths lead to the system's CA bundle (`src/runtime/bionic_path.rs`).
- Closing the window logs the frame count, average CPU use and peak RAM.
- `src/runtime/input.rs` sends mouse, wheel and keyboard input to Roblox from the main thread, locks the mouse when Roblox asks, and releases held input when the window loses focus. `src/runtime/jni_text_box.rs` queues Roblox's keyboard requests, and `src/runtime/text_editor.rs` edits the focused text box, including selection, word movement and the clipboard. Texts are never logged.
- `src/runtime/client_settings.rs` downloads Roblox's current GoogleAndroidApp settings at launch, keeps the last good copy, and applies Nightcap's overrides with the user's `fflags.json` on top. Before, Roblox ran on built-in defaults.
- `src/runtime/browser_tracker.rs` gets a browser ID from Roblox once per installation, and passes it as a cookie and in `appStorage.json`.
- `src/runtime/message_bus.rs` answers requests from Roblox's scripts: permissions, call state, web views and device integrity. Integrity is reported as unsupported and must never be faked.
- `src/runtime/text_overlay.rs` lays out the focused text box's text, selection and cursor with Roblox's font. `src/runtime/vulkan_text.rs` draws them on the finished frame as instanced rectangles. Without a focused box a frame costs one atomic load.
- Java objects now keep their own field values. Before, all objects of a class shared them. Array arguments of Java calls are read as whole handles; before, a `byte[]` handle above 255 was cut to its lowest byte, so no text box could open with the real Roblox.
- `src/runtime/web_pages.rs` opens the web pages Roblox asks for (verification, captcha, custom pages, profiles) and reports closing, focus and page messages back. `src/runtime/web_window.rs` shows them in a separate `tophat web-window` process with WebKitGTK, which is opened at run time. Only HTTPS pages open, only roblox.com pages reach Roblox, and addresses, messages and cookies are never logged. `src/runtime/web_protocol.rs` keeps Roblox's web protocol alive.
- `src/runtime/session.rs` keeps the user signed in. It stores Roblox's session cookie in `auth/roblox.cookie` (mode 0600), checks it with Roblox at launch, removes it once it expired or the user signs out, and gives Roblox the account's ID and names.
- `src/runtime/games.rs` joins and leaves games. Requests come from Roblox's app, from a Play button inside a web page, or from a `roblox://` link given to `tophat launch`, which waits for a signed-in user. Joining and leaving run on their own thread while the main thread keeps serving Roblox. Resizes go to the game while one runs, and quitting leaves it first. Holding the right mouse button in a game locks the mouse to turn the camera.
- `src/runtime/audio.rs` plays Roblox's sound. FMOD writes finished blocks to a Java `AudioDevice`; Tophat passes them to PulseAudio's simple client, which PipeWire also serves. Its blocking write paces FMOD as Android's AudioTrack does, so there is no queue or extra thread. Without a server the writes still take their time, and it reconnects every 2 seconds. FMOD's mixing threads flush denormal numbers, as in Nightcap.
- Emulated textures stay compressed on GPUs with BC formats: colour as BC7, EAC as BC4 or BC5, encoded by `src/runtime/shaders/etc2_transcode.comp`. They take a quarter of the memory of decoded ones (EAC half). Images with other uses than sampling and copying are still decoded. A budget of about a million blocks a second switches to a quicker encoder while many textures load. The encoder compiles in the background, and the first texture waits for it. Closing the window logs the peak texture memory.
- `src/runtime/gamepads.rs` reads controllers from the kernel's `/dev/input`, without a library or thread, and sends Roblox the differences. Controllers can come and go, and let go of everything when the window loses focus. `input.controller_deadzone` is a percentage.
- `src/runtime/links.rs` finds the game behind links that follow a friend and private server share links, also from a Play button in a web page. `window.close_on_leave` works.
- `src/runtime/performance.rs` and `client_settings_overrides.json` give Roblox desktop settings instead of a phone's: worker threads by CPU core, texture memory by RAM, and the values Roblox serves its desktop app. `graphics.frame_rate_limit` up to 240 is passed on.
- `src/runtime/game_mode.rs` uses Feral's GameMode if it is installed (`performance.gamemode`). `overlay.fps` shows a frame counter. `audio.output_device` takes a PulseAudio sink name.
- `src/runtime/browser_service.rs` opens the web windows Roblox asks for through its BrowserService. Its scripts only run on roblox.com pages.
- `src/runtime/voice_chat.rs` answers WebRTC's Java recorder and player. The microphone is open only between Roblox's start and stop, and `audio.input_device: disabled` turns it off. Method handlers are found by class too: classes share a method's number, so one class's handler used to replace another's.
- `src/runtime/discord.rs` shows the current game in Discord if `integrations.discord_rpc.enabled` is on. It has no join button, because Nightcap's leads through a third-party page.
- `src/runtime/app_policy.rs` gives Roblox's app the desktop policy instead of the phone's and compiles all scripts in the menus, not in games.
- `src/runtime/vulkan_keep.rs` keeps the instance, device, surface and swapchain when Roblox destroys them between its app and games, and destroys replaced ones in the background. Textures no longer wait for the BC compressor to compile.
- The frame rate limit follows the display (up to 240) unless `graphics.frame_rate_limit` says otherwise; higher limits and `unlimited` go into Roblox's own settings file. The log tells menus and games apart, with the slowest hundredth of frames, and warns if no picture is drawn for 5 seconds.
- F11 and Roblox's own requests (`src/runtime/fullscreen.rs`) switch to fullscreen. The desktop's cursor is hidden once Roblox draws, unless `input.system_cursor` is on. The mouse is only locked in games. Menus are not throttled while idle. Slow startup steps are logged, and `TOPHAT_ROBLOX_LOG=1` prints Roblox's own log to the terminal.
- `src/ui.rs` installs (`src/install.rs`), updates and starts Roblox and edits every setting. The settings are one table in `src/settings.rs`; add a setting there and it shows up, is searchable and is saved. Edits are applied to what is in the file at that moment. `src/roblox_settings.rs` edits Roblox's own XML file as text and keeps it read-only if it was.
- `src/runtime/server_info.rs` shows the server's city and ping. Both start from Roblox's `UDMUX Address` log line. The ping goes to STUN servers next to the game server; ipinfo.io is not used on purpose.
- `input.raw_mouse`, `performance.multithreaded_rendering`, `performance.memory_limit_mb` and `assets.overlay` work as in Nightcap. `games.auto_rejoin` is from Ruststrap, but does not rejoin after kicks, moderation or idling.
- `src/runtime/stats_overlay.rs` draws the performance overlay: frame rate and frame time (now, average, 1% low, 0.1% low, each with its own switch), a graph, ping, processor, RAM and video memory. The lows average the slowest hundredth and thousandth of the last 30 seconds. It rereads config.yaml twice a second, so changes apply while Roblox runs.
- `src/elfid.rs` reads all dynamic symbols at once and looks names up in a map. Before, each of about 50 lookups walked the file and reread its string table for every symbol. Startup in the cloud container (debug build, real Roblox, current settings) fell from 11 to 2 seconds, and the first frame came after 4 seconds instead of 13.
- Text boxes: Roblox reads typed text with `text.getClass().getMethod("getBytes")`. The JNI layer had no class for strings and no `getBytes`, so every text arrived empty. `nativePassText` ignores everything but the final text.
- `FIntRenderThrottleTimeout` is 0. Roblox otherwise draws its menus once a second until its scripts report ready or 10 seconds pass, at startup and probably again after each game.
- The unreadable overlay at the top left was Roblox's own hint that its menu moved. It is marked as seen in `appStorage.json`.
- After a game Roblox's app draws but ignores input until it is paused and started again (`NativeCalls::restart_app`). Starting it alone, updating its surface, cycling the task scheduler and `setActive` do not help. Reproduced with a refused join on the stand-in server: press Cancel in the error window.
- `dispatch_method` gives handlers the object itself. Roblox opened its sound device through one reference and wrote through another, so all sound was dropped and FMOD spun; the voice chat had the same fault.
- `__android_log_print` formats its line. Roblox logs almost everything through it, so the ping, the server's city and rejoining never saw anything before.
- The settings window has egui's `clipboard` feature, for copy and paste.
- The Fast flags page (`src/ui/flags.rs`, logic in `src/flags.rs`) edits flags in a table and marks invalid, unknown and allowlisted ones. A flag exists if Roblox publishes it or its library has the name without the type; neither list is complete. The allowlist is Ruststrap's of September 2025 and was not compared with Roblox's post.
- "Load from" finds other launchers in their usual folders, in Wine and in Windows' uninstall list. Only the folders of Fishstrap, Bloxstrap, Sober, Nightcap and Roblox have tests, with made-up files; nothing was checked on Windows or with a real launcher.
- Profiles (`src/profiles.rs`) keep flags and settings in `profiles/*.json` next to `config.yaml`. Loading one only edits; the user still saves.
- `memory::tune_allocator` has its own values for `launch`. The window's (2 arenas, blocks over 256 KiB mapped one by one) applied to Roblox too. Eight runs of the sign-in page: the slowest 1 in 100 frames took 51 instead of 62 ms on average, for 43 MB more RAM. Four threads allocating at once are 4 times faster with small blocks and over 100 times with large ones.
- A profile of real Roblox (`perf record -e cpu-clock`) shows Tophat's own code at 0.3 to 0.6% of the processor time with a software driver, so `opt-level` and its hot paths are not worth more work now.
- `src/history.rs` remembers the last 20 servers from Roblox's `! Joining game` log line. Codes of private servers are only in that file (mode 0600); a command line names a server as `recent:<place>/<job>`. That Roblox still writes the line like this was not seen, because it needs a real join.
- A second `tophat launch` or `tophat open` hands its link to the running one through `tophat.sock` in the runtime folder (`src/runtime/instance.rs`), so there is never a second Roblox.
- `src/desktop.rs` adds an app menu entry and makes it open `roblox:` and `roblox-player:` links with `xdg-mime`. The user presses a button for it.
- Input methods show their preview in the text box, underlined (`TextEditor::compose`). Checked with unit tests only.
- The main loop's 100 µs rest must stay short: Nightcap found that Roblox posts a step to the main thread for every frame, and a late one costs a frame. Without GameMode, Nightcap also spins to keep the processor's clock up. Tophat logs the governor instead; decide after a log from the RTX 2060.
- `src/runtime/vulkan_slow.rs` times the Vulkan calls that can hold up a frame (pipelines, memory, fences, acquire and present) and logs what frames over twice the usual time were spent in. Calls on other threads count too, so the parts can add up to more than the frame.
- Not the cause of slow frames, checked on real Roblox: Roblox saves and loads `shadercachevk.bin` itself, but only on a clean exit. Java objects barely grow in the menus (2 strings in 18 seconds).
- NVIDIA's shader cache may grow to 2 GB, as in Nightcap. The effect is not measured.
- Touch goes to `nativePassInput`. Checked on real Roblox with clicks sent as taps, not with a touch screen. `isTouchDevice` stays false, so games do not show their phone controls.
- `network.proxy` is one HTTP proxy for Tophat's own requests, Roblox's websites (`nativeSetHttpClientProxy`) and web pages. Checked on real Roblox, except the web pages. Games use UDP and go without it. Nightcap's SOCKS5, passwords and system proxy are not ported.
- `src/runtime/store.rs` opens Roblox's page for Robux in the browser when a game asks Google Play, and ends the game's prompt with `nativeInGamePurchaseFinishedV2`. The call was checked on real Roblox with a made-up purchase, the request from a game was not seen.
- Text boxes use the system's fonts, found with `fc-match`, for characters that Roblox's and egui's fonts lack. Checked on real Roblox with Chinese, Korean and Thai.
- Confirmed on the RTX 2060: joining a past server, links from the browser, the menus after a game, sound, ping and GameMode. GameMode hardly changed the frame rate there.
- The Windows tests run on Linux with Wine: build them for `x86_64-pc-windows-gnu` with `gcc-mingw-w64-x86-64` and start the test program with `/usr/lib/wine/wine64` in an empty environment (`env -i`), because Wine 9 aborts otherwise. Empty `Temp` in the Wine prefix first: read-only test files stay behind and Wine reuses process numbers. 379 tests pass that way.
- A 10-minute game on the RTX 2060 (`955787f` or older) ran at 327 frames per second, 1 in 100 frames over 6.75 ms, with at most 1,438 MB of RAM. That is no more RAM than one-minute games take.
- The sandbox replaces TLS certificates, so downloads from Tophat fail there. Test them in a throwaway copy with the addresses pointed at a local relay, and leave the checks in the product alone.
- On the RTX 2060, 1 in 100 frames of a 7-minute game took 16.6 ms on average, with 0.2 ms of that in Vulkan calls (`249a840`). Slow frames come from the processor side.
- The slow frame line now also has the main thread's work and gaps, the overlay and the drawing thread's processor time, each next to its usual value. "Main thread's work" includes waiting for the picture, so compare it with the usual value. On the software GPU, slow frames only came from startup, with or without the overlay.
- `src/updates.rs` looks for updates on request. A copy built in a Git checkout asks `origin` for `main`; others ask GitHub's releases, which a private repository does not show.
- On the RTX 2060 (`d0f5d86`), 1,005 slow frames of 16.7 ms had 4.9 ms of processor time on the drawing thread, so it mostly waited. Roblox's own locks wait through libc's `syscall`, not `pthread_*`. `bionic_syscall_ffi` passes every call on unchanged and times the futex ones. The slow frame line now names the threads that ended the long waits. Look there before changing anything about rendering.
- Windows no longer empties Tophat's working set every minute, which made the next click load the whole program again. It does so once, when Roblox starts. "Set to fastest" sets every slow-card switch and a 240 fps limit, on Linux too.
- The Android client runs on Windows; `docs/windows.md` explains how. Checked under Wine 9 with the real 2.749.1427: installing from the APK, all 2,361 constructors, the headless startup, the login screen through Vulkan, mouse, typing, copy and paste, resizing, fullscreen, closing, and Roblox's own HTTPS with certificate checks. Sound was checked with a test tone, not with Roblox. Never run on real Windows, on a real Windows graphics driver, in a game, or with WebView2, which Wine lacks. Controllers and Discord only have unit tests there.
- Real Windows (GT 720, 4 cores, 16 GB): with the first fixes the owner signed in, the sign-in was kept, and a game (place 2753915549) ran with a picture for two minutes, at 28 frames per second with freezes of 5 to 20 seconds. Sound opened; whether it was heard is not known. The first test copy had aborted because `/dev/urandom` is missing on Windows. Wine hid that: it leads `/dev` and `/proc` to the real Linux ones from any drive. `host_path` now keeps Linux paths from reaching Windows, so Wine fails like Windows does.
- The memory fixes helped on that PC: loading fell from 13 seconds to under one, the longest freeze from 20.9 to 3.8 seconds, and the game rose from 28 to 65 frames per second. 76,012 memory calls took 3.0 s of an 83-second game, so the remaining slow frames come from elsewhere: the drawing thread asks the main thread tens of thousands of times in them.
- Web pages closed at once on that PC: `http::proxy` reads the config, but the web window's process had not called `paths::init`. It does now, on Linux too. A crash there is logged. WebView2 itself has still not shown a page.
- Never call `VirtualQuery` in a path that Roblox uses often. Real Windows walks all equal pages around the address, up to a millisecond in a large area; Wine answers at once. The loader's page-by-page `mprotect` lost 13 seconds that way (33,000 calls), and `madvise`, which Roblox's allocator calls for each freed block, did the same walk in areas of up to a gigabyte. That may explain the freezes, which is not confirmed. The log now ends with the number and time of all memory calls on Windows.
- `WINEDEBUG=-all,+relay` lists every Windows call, which shows costs that Wine itself hides.
- If Roblox ends itself on Windows, the log has its last words from `stderr` and the free memory.
- To see Roblox draw without a graphics card, Mesa's lavapipe has to report another device type and name, as Roblox skips software drivers ("is emulated, skipping" in its own log under `android/data/files/appData/logs`). A small wrapper driver outside the repository did that. A local HTTPS server that answers `{}` to everything is enough for the login screen; Roblox only accepts its certificate with `DFFlagHttpUseEmbeddedCaCerts` off.
- GitHub Actions does not start: the account has a payment or spending limit problem. So nothing was built with Microsoft's toolchain yet; a type check for `x86_64-pc-windows-msvc` passes.
- RTX 2060, `1e6fe2b`, one game each: with Multithreaded rendering 227 fps and 984 slow frames of 20.2 ms (15.1 ms waiting for other threads); without it 304 fps and 2,118 of 11.5 ms (8.0 ms waiting). The games differed in length, so this is a hint, not proof. The line now adds up the waits by the thread that ended them and counts frames over 33 ms.
- In some frames the drawing thread asks the main thread over a hundred times in a row, one answer per turn, and the 100 us rest came after each answer. On real Roblox's menus here a round trip took 208 us and now takes 44 us. Two parts do that: a waiting drawing thread rings a doorbell that ends the rest (`ring`), and the main thread stays alert for 50 us after an answer (`MainTurns::serve`). Whether this is what slows frames in games has to be confirmed on the RTX 2060. Never leave the doorbell unread: the main thread would spin.

## Validation of this change

- 372 unit tests pass, including race tests that hung on the previous code.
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
- Owner test at `6e2e60d` on Arch Linux with Roblox 2.749.1427: headless `tophat launch` ran 2,361 constructors, reported `APP_STARTED` and `APP_READY` about 3 seconds after launch, found every bridge entry point, ran for 38 seconds and exited with code 0 on Ctrl+C.
- Owner test at `8987f7d` on Hyprland: the window opened and tiled, Roblox reached `APP_READY` in 3 seconds behind it, and closing it exited with code 0. CPU use was not measured.
- Input was checked with a stand-in library on X11 through `xdotool`: movement, clicks, wheel, keys, typing, paste, Enter, mouse lock and focus loss. Wayland input is untested, because the headless compositor has no input devices.
- Vulkan was checked with a stand-in library that clears the window through the adapter, on Mesa's software driver under Weston (Wayland) and Xvfb (X11): colour, X11 resize, close, Ctrl+C and clean teardown. NVIDIA's driver is untested.
- Owner test at `59e91cc` with Roblox 2.749.1427 on an Intel ADL-N GPU: the login screen rendered through Vulkan with correct textures (that GPU has native ETC2) and exited with code 0. Roblox showed a connection error, which led to item 19. It averaged 7.5 frames per second over 97 seconds; whether that is idle pacing or slowness is unknown.
- Owner test at `40008c7` on the same GPU: no connection error, 53.6 frames per second, 23% of one core, 406 MB of RAM and exit code 0. Roblox then stayed on a loading screen after `ACTION_LOG_IN`. Items 22 to 24 are the likely causes, unconfirmed.
- Text drawing and the message bus were checked with a stand-in library on X11 and Mesa's software driver: typing, selection, a moving box, passwords, resizing while typing, and every request with both of its reply paths. Vulkan's validation layer reported only the stand-in's own leaks.
- Web pages were checked with a stand-in library and a local HTTPS server in place of www.roblox.com: the page bridge, a captcha that solves itself, hidden verification, changes, closing from both sides, the session cookie, a bad certificate and a foreign address. WebKit's sandbox was off, because the container cannot run it.
- Games were checked with a stand-in library that only returns once the main thread serves it: joining, a duplicate request, switching, resizing, returning to the app, a request made while leaving, and quitting in a game. Saved sessions were checked against a local server in place of users.roblox.com: a new, a valid, an expired and a signed-out session, and a link. No cookie reached the log.
- Sound was checked with a stand-in library that plays a tone through a Java `AudioDevice` into PulseAudio: the recording had no gap or irregular wave in 7 seconds. It also ran without a server and across a server restart. The first write waited 0.9 seconds on PulseAudio's null sink; check the delay on real hardware.
- Controllers were checked with a stand-in library and a shim that imitates a kernel Xbox controller: connecting, buttons, hat, stick, trigger, and focus loss. No real controller was tested, and no other family beyond unit tests.
- The browser service was checked with a stand-in library and a local HTTPS server: opening, a foreign address, a script and its answer, changes and closing. Resolving friend and share links was only unit-tested, because it needs a signed-in Roblox user.
- ETC2: 1,200 subresources of random blocks in all ten formats matched Nightcap's CPU decoder exactly (odd sizes, mips, layers, padded rows, secondary and resubmitted command buffers, both copy and submit variants). Vulkan's validation layer reported nothing about the emulation.
- BC textures: the same 1,200 subresources of random blocks, sampled through the driver, came within 28.9 dB (RGB), 25.2 dB (cutout) and 25.7 dB (RGBA) of Nightcap's CPU decoder, which matches Nightcap's published figures; EAC reached 37.2 dB. The quick encoder loses under 1 dB, and no cutout edge changed. Random noise is the worst case. Speed on real GPUs is unmeasured.
- Real Roblox 2.749.1427 also runs in the cloud container with Mesa's software driver, if a throwaway build reports it as a discrete GPU; Roblox refuses CPU devices. It got to its first screen, obeyed a `FramerateCap` written by Tophat (20 gave 18.9 frames per second) and left the settings file alone on exit.
- The window was checked on X11 with screenshots: every page, editing, undo, search, saving, the question when closing, starting Roblox, and a failed download. A whole installation was not, because the container's network needs a proxy. The overlay and its live changes were checked on real Roblox in its menus. The city was checked with a stand-in library; ping and rejoining only by unit tests.

## Remaining increments

- Read the `slow frame(s)` line of a game on the RTX 2060 and fix the largest part.
- Measure the single JNI `Vm` lock under real startup before redesigning it. It is what remains of the `ExceptionCheck` cost above.
- Measure how long the texture encoder takes on the RTX 2060, and adjust `BLOCKS_PER_SECOND` in `vulkan_etc2.rs`.
- Continue with the remaining Nightcap features, except VR: the project decided on 2026-12-22 to skip it. Texture replacement waits until the slow frames are fixed, because it has to check textures as they load.

## Testing with real Roblox without an account

Map the Roblox hosts to a local HTTPS server that answers 401 for `users.roblox.com/v1/users/authenticated/app-launch-info`, set `DFFlagHttpUseEmbeddedCaCerts` to `False` in `fflags.json` so that Roblox trusts the system's certificates, and save current settings and a `browser_tracker.cookie`. Roblox then shows its sign-in page with working text boxes.

## Known gaps

- Voice chat was only checked with a stand-in library and a virtual microphone.
- Only Roblox's session cookie is kept between launches, not Nightcap's whole cookie jar. Without a connection at launch, Roblox starts signed out.
- Nightcap reads Roblox's memory to learn whether a game turns its camera with the right mouse button. Tophat always assumes so, which is Nightcap's fallback.
- Java objects and strings are never freed (few in the menus, not measured in a long game), except the text box descriptions Tophat asks for itself. Measure the growth in a long session.
- Web pages: the page after a failed load is WebKit's own.
- Two runs on an RTX 2060 (Hyprland, 240 Hz): sign-in, saved session, joining, sound and leaving worked, with 235 frames per second in a game. Their problems were slow startup (item 47), text boxes (item 48), slow menus before and after a game (item 49) and a stray overlay (item 50). The first two and the last are reproduced and fixed on real Roblox. The menus after a game are not reproduced, because that needs an account; the frame count of the second run fits item 49.
- Haptics exist only for VR in Nightcap.
- On X11, synthetic wheel clicks and locked movement arrived twice from winit. Check with a real mouse.
- The Vulkan adapter assumes one instance and one device at a time. Nightcap also keeps swapchains alive in the background because NVIDIA can take seconds to destroy one; port that if resizing stalls.
- Copying an ETC2 image to a buffer is skipped with a warning, and ETC2 copies to or from other formats are not translated. Nightcap handles both.
- Copying between a compressed and a decoded emulated image is not translated. Both only exist for one format if Roblox creates images with different uses.
- The main loop always rests by sleeping. Nightcap spins or uses TPAUSE without a performance governor to keep the CPU clock up. Port that with rendering, when frame times can be measured.
- JNI exceptions are stored per VM, not per thread, so one thread can see another's.
- winit panics if `libxkbcommon-x11` is missing on X11. GNOME on Wayland shows no title bar.
