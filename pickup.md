# Tophat pickup

Checkpoint: Roblox renders its login screen. DNS, certificates, and mouse, keyboard and text input need a live test.

## Owner decisions

- Done means: log in, join a game and play with video, sound, mouse and keyboard. After that, full Nightcap feature parity.
- Optimize for stutter and FPS first, then RAM. Record a before and after measurement for each optimization. `opt-level` may change if benchmarks support it.
- Prefer Rust and Rust alternatives to C libraries. Assembly and larger C libraries may stay, but must be documented in `docs/credits.md`.
- Graphics: Vulkan first. Test machine: up-to-date Arch Linux x86_64, RTX 2060, Hyprland (Wayland).
- On Windows, Tophat installs, sets up and starts Roblox's own app (item 77). It never changes the app.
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
15. `src/runtime/guest_dl.rs` answers Roblox's `dlopen`, `dlsym`, `dlclose` and `dlerror` from the shim registry. Before, they reached glibc, so Roblox could have loaded host libraries with a different ABI. Unknown libraries fail and are logged.
16. `src/runtime/vulkan.rs` is Android's `libvulkan.so` on top of the host loader. It swaps the surface extension names, creates the surface from the winit window, fills in Wayland's undefined extent, chooses the present mode and image count from `graphics.vsync` and `graphics.frame_rate_limit`, and accepts suboptimal swapchains. Every other call is the driver's own function.
17. With a window, Roblox starts with windowed parameters, `setActive`, `nativeOnFragmentStart` and the display refresh rate. A resize that has settled for 100 ms is sent through `nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams`. Shader compilation on several threads is disabled for NVIDIA, as in Nightcap.
18. `src/runtime/vulkan_etc2.rs` emulates ETC2 and EAC textures on GPUs without them. A compute shader decodes each upload in a companion command buffer submitted right before Roblox's own, so there is no CPU decoding, copying or waiting, and Roblox's compute state is untouched. Transfer-only queues are hidden, because they cannot run the shader. GPUs with ETC2 use the driver's functions directly.
19. `src/runtime/bionic_dns.rs` converts `getaddrinfo` results to Bionic's layout, flags and error numbers, as Nightcap does. Before, glibc's layout reached Roblox, which then read no address for any server. Crash-upload hosts do not resolve. Roblox's certificate paths lead to the system's CA bundle (`src/runtime/bionic_path.rs`).
20. Closing the window logs the frame count, average CPU use and peak RAM.
21. `src/runtime/input.rs` sends mouse, wheel and keyboard input to Roblox from the main thread, locks the mouse when Roblox asks, and releases held input when the window loses focus. `src/runtime/jni_text_box.rs` queues Roblox's keyboard requests, and `src/runtime/text_editor.rs` edits the focused text box, including selection, word movement and the clipboard. Texts are never logged.
22. `src/runtime/client_settings.rs` downloads Roblox's current GoogleAndroidApp settings at launch, keeps the last good copy, and applies Nightcap's overrides with the user's `fflags.json` on top. Before, Roblox ran on built-in defaults.
23. `src/runtime/browser_tracker.rs` gets a browser ID from Roblox once per installation, and passes it as a cookie and in `appStorage.json`.
24. `src/runtime/message_bus.rs` answers requests from Roblox's scripts: permissions, call state, web views and device integrity. Integrity is reported as unsupported and must never be faked.
25. `src/runtime/text_overlay.rs` lays out the focused text box's text, selection and cursor with Roblox's font. `src/runtime/vulkan_text.rs` draws them on the finished frame as instanced rectangles. Without a focused box a frame costs one atomic load.
26. Java objects now keep their own field values. Before, all objects of a class shared them. Array arguments of Java calls are read as whole handles; before, a `byte[]` handle above 255 was cut to its lowest byte, so no text box could open with the real Roblox.
27. `src/runtime/web_pages.rs` opens the web pages Roblox asks for (verification, captcha, custom pages, profiles) and reports closing, focus and page messages back. `src/runtime/web_window.rs` shows them in a separate `tophat web-window` process with WebKitGTK, which is opened at run time. Only HTTPS pages open, only roblox.com pages reach Roblox, and addresses, messages and cookies are never logged. `src/runtime/web_protocol.rs` keeps Roblox's web protocol alive.
28. `src/runtime/session.rs` keeps the user signed in. It stores Roblox's session cookie in `auth/roblox.cookie` (mode 0600), checks it with Roblox at launch, removes it once it expired or the user signs out, and gives Roblox the account's ID and names.
29. `src/runtime/games.rs` joins and leaves games. Requests come from Roblox's app, from a Play button inside a web page, or from a `roblox://` link given to `tophat launch`, which waits for a signed-in user. Joining and leaving run on their own thread while the main thread keeps serving Roblox. Resizes go to the game while one runs, and quitting leaves it first. Holding the right mouse button in a game locks the mouse to turn the camera.
30. `src/runtime/audio.rs` plays Roblox's sound. FMOD writes finished blocks to a Java `AudioDevice`; Tophat passes them to PulseAudio's simple client, which PipeWire also serves. Its blocking write paces FMOD as Android's AudioTrack does, so there is no queue or extra thread. Without a server the writes still take their time, and it reconnects every 2 seconds. FMOD's mixing threads flush denormal numbers, as in Nightcap.
31. Emulated textures stay compressed on GPUs with BC formats: colour as BC7, EAC as BC4 or BC5, encoded by `src/runtime/shaders/etc2_transcode.comp`. They take a quarter of the memory of decoded ones (EAC half). Images with other uses than sampling and copying are still decoded. A budget of about a million blocks a second switches to a quicker encoder while many textures load. The encoder compiles in the background, and the first texture waits for it. Closing the window logs the peak texture memory.
32. `src/runtime/gamepads.rs` reads controllers from the kernel's `/dev/input`, without a library or thread, and sends Roblox the differences. Controllers can come and go, and let go of everything when the window loses focus. `input.controller_deadzone` is a percentage.
33. `src/runtime/links.rs` finds the game behind links that follow a friend and private server share links, also from a Play button in a web page. `window.close_on_leave` works.
34. `src/runtime/performance.rs` and `client_settings_overrides.json` give Roblox desktop settings instead of a phone's: worker threads by CPU core, texture memory by RAM, and the values Roblox serves its desktop app. `graphics.frame_rate_limit` up to 240 is passed on.
35. `src/runtime/game_mode.rs` uses Feral's GameMode if it is installed (`performance.gamemode`). `overlay.fps` shows a frame counter. `audio.output_device` takes a PulseAudio sink name.
36. `src/runtime/browser_service.rs` opens the web windows Roblox asks for through its BrowserService. Its scripts only run on roblox.com pages.
37. `src/runtime/voice_chat.rs` answers WebRTC's Java recorder and player. The microphone is open only between Roblox's start and stop, and `audio.input_device: disabled` turns it off. Method handlers are found by class too: classes share a method's number, so one class's handler used to replace another's.
38. `src/runtime/discord.rs` shows the current game in Discord if `integrations.discord_rpc.enabled` is on. It has no join button, because Nightcap's leads through a third-party page.
39. `src/runtime/app_policy.rs` gives Roblox's app the desktop policy instead of the phone's and compiles all scripts in the menus, not in games.
40. `src/runtime/vulkan_keep.rs` keeps the instance, device, surface and swapchain when Roblox destroys them between its app and games, and destroys replaced ones in the background. Textures no longer wait for the BC compressor to compile.
41. The frame rate limit follows the display (up to 240) unless `graphics.frame_rate_limit` says otherwise; higher limits and `unlimited` go into Roblox's own settings file. The log tells menus and games apart, with the slowest hundredth of frames, and warns if no picture is drawn for 5 seconds.
42. F11 and Roblox's own requests (`src/runtime/fullscreen.rs`) switch to fullscreen. The desktop's cursor is hidden once Roblox draws, unless `input.system_cursor` is on. The mouse is only locked in games. Menus are not throttled while idle. Slow startup steps are logged, and `TOPHAT_ROBLOX_LOG=1` prints Roblox's own log to the terminal.

43. `src/ui.rs` installs (`src/install.rs`), updates and starts Roblox and edits every setting. The settings are one table in `src/settings.rs`; add a setting there and it shows up, is searchable and is saved. Edits are applied to what is in the file at that moment. `src/roblox_settings.rs` edits Roblox's own XML file as text and keeps it read-only if it was.
44. `src/runtime/server_info.rs` shows the server's city and ping. Both start from Roblox's `UDMUX Address` log line. The ping goes to STUN servers next to the game server; ipinfo.io is not used on purpose.
45. `input.raw_mouse`, `performance.multithreaded_rendering`, `performance.memory_limit_mb` and `assets.overlay` work as in Nightcap. `games.auto_rejoin` is from Ruststrap, but does not rejoin after kicks, moderation or idling.

46. `src/runtime/stats_overlay.rs` draws the performance overlay: frame rate and frame time (now, average, 1% low, 0.1% low, each with its own switch), a graph, ping, processor, RAM and video memory. The lows average the slowest hundredth and thousandth of the last 30 seconds. It rereads config.yaml twice a second, so changes apply while Roblox runs.

47. `src/elfid.rs` reads all dynamic symbols at once and looks names up in a map. Before, each of about 50 lookups walked the file and reread its string table for every symbol. Startup in the cloud container (debug build, real Roblox, current settings) fell from 11 to 2 seconds, and the first frame came after 4 seconds instead of 13.

48. Text boxes: Roblox reads typed text with `text.getClass().getMethod("getBytes")`. The JNI layer had no class for strings and no `getBytes`, so every text arrived empty. `nativePassText` ignores everything but the final text.
49. `FIntRenderThrottleTimeout` is 0. Roblox otherwise draws its menus once a second until its scripts report ready or 10 seconds pass, at startup and probably again after each game.
50. The unreadable overlay at the top left was Roblox's own hint that its menu moved. It is marked as seen in `appStorage.json`.

51. After a game Roblox's app draws but ignores input until it is paused and started again (`NativeCalls::restart_app`). Starting it alone, updating its surface, cycling the task scheduler and `setActive` do not help. Reproduced with a refused join on the stand-in server: press Cancel in the error window.
52. `dispatch_method` gives handlers the object itself. Roblox opened its sound device through one reference and wrote through another, so all sound was dropped and FMOD spun; the voice chat had the same fault.
53. `__android_log_print` formats its line. Roblox logs almost everything through it, so the ping, the server's city and rejoining never saw anything before.
54. The settings window has egui's `clipboard` feature, for copy and paste.

55. The Fast flags page (`src/ui/flags.rs`, logic in `src/flags.rs`) edits flags in a table and marks invalid, unknown and allowlisted ones. A flag exists if Roblox publishes it or its library has the name without the type; neither list is complete. The allowlist is Ruststrap's of September 2025 and was not compared with Roblox's post.
56. "Load from" finds other launchers in their usual folders, in Wine and in Windows' uninstall list. Only the folders of Fishstrap, Bloxstrap, Sober, Nightcap and Roblox have tests, with made-up files; nothing was checked on Windows or with a real launcher.
57. Profiles (`src/profiles.rs`) keep flags and settings in `profiles/*.json` next to `config.yaml`. Loading one only edits; the user still saves.

58. `memory::tune_allocator` has its own values for `launch`. The window's (2 arenas, blocks over 256 KiB mapped one by one) applied to Roblox too. Eight runs of the sign-in page: the slowest 1 in 100 frames took 51 instead of 62 ms on average, for 43 MB more RAM. Four threads allocating at once are 4 times faster with small blocks and over 100 times with large ones.
59. A profile of real Roblox (`perf record -e cpu-clock`) shows Tophat's own code at 0.3 to 0.6% of the processor time with a software driver, so `opt-level` and its hot paths are not worth more work now.

60. `src/history.rs` remembers the last 20 servers from Roblox's `! Joining game` log line. Codes of private servers are only in that file (mode 0600); a command line names a server as `recent:<place>/<job>`. That Roblox still writes the line like this was not seen, because it needs a real join.
61. A second `tophat launch` or `tophat open` hands its link to the running one through `tophat.sock` in the runtime folder (`src/runtime/instance.rs`), so there is never a second Roblox.
62. `src/desktop.rs` adds an app menu entry and makes it open `roblox:` and `roblox-player:` links with `xdg-mime`. The user presses a button for it.
63. Input methods show their preview in the text box, underlined (`TextEditor::compose`). Checked with unit tests only.
64. The main loop's 100 µs rest must stay short: Nightcap found that Roblox posts a step to the main thread for every frame, and a late one costs a frame. Without GameMode, Nightcap also spins to keep the processor's clock up. Tophat logs the governor instead; decide after a log from the RTX 2060.

65. `src/runtime/vulkan_slow.rs` times the Vulkan calls that can hold up a frame (pipelines, memory, fences, acquire and present) and logs what frames over twice the usual time were spent in. Calls on other threads count too, so the parts can add up to more than the frame.
66. Not the cause of slow frames, checked on real Roblox: Roblox saves and loads `shadercachevk.bin` itself, but only on a clean exit. Java objects barely grow in the menus (2 strings in 18 seconds).
67. NVIDIA's shader cache may grow to 2 GB, as in Nightcap. The effect is not measured.
68. Touch goes to `nativePassInput`. Checked on real Roblox with clicks sent as taps, not with a touch screen. `isTouchDevice` stays false, so games do not show their phone controls.

69. `network.proxy` is one HTTP proxy for Tophat's own requests, Roblox's websites (`nativeSetHttpClientProxy`) and web pages. Checked on real Roblox, except the web pages. Games use UDP and go without it. Nightcap's SOCKS5, passwords and system proxy are not ported.
70. `src/runtime/store.rs` opens Roblox's page for Robux in the browser when a game asks Google Play, and ends the game's prompt with `nativeInGamePurchaseFinishedV2`. The call was checked on real Roblox with a made-up purchase, the request from a game was not seen.
71. Text boxes use the system's fonts, found with `fc-match`, for characters that Roblox's and egui's fonts lack. Checked on real Roblox with Chinese, Korean and Thai.
72. Confirmed on the RTX 2060: joining a past server, links from the browser, the menus after a game, sound, ping and GameMode. GameMode hardly changed the frame rate there.
73. `libroblox.so` (x86-64) uses `%fs` almost only for stack protector checks at `%fs:0x28` (2,909 loads), which matters for Windows, where programs do not own `%fs`.

74. Running the Android client on Windows is stopped, not started. Its x86-64 library makes 16 direct Linux system calls. Seven are plain (`gettid`, `getpid`, `futex`). The other nine hide their numbers and read a file past the C library, which looks like tamper protection. Windows would take those numbers for its own calls, so a port has to replace that code and answer for it. This project does not touch integrity checks.
75. The Windows tests run on Linux with Wine: build them for `x86_64-pc-windows-gnu` with `gcc-mingw-w64-x86-64` and start the test program with `/usr/lib/wine/wine64` in an empty environment (`env -i`), because Wine 9 aborts otherwise. Empty `Temp` in the Wine prefix first: read-only test files stay behind and Wine reuses process numbers. 199 tests pass that way.
76. A 10-minute game on the RTX 2060 (`955787f` or older) ran at 327 frames per second, 1 in 100 frames over 6.75 ms, with at most 1,438 MB of RAM. That is no more RAM than one-minute games take.

77. `src/windows_client.rs` installs the official Windows Roblox from its servers (every package is checked against the list's MD5), writes `ClientAppSettings.json`, and starts it. Direct3D 11 is the default and Vulkan a choice, both through flags on Roblox's allowlist. Checked under Wine with the real download of 0.751.0.7511602 and a stand-in for `RobloxPlayerBeta.exe`. Starting the real app and WebView2 needs a Windows PC.
78. The sandbox replaces TLS certificates, so downloads from Tophat fail there. Test them in a throwaway copy with the addresses pointed at a local relay, and leave the checks in the product alone.
79. On the RTX 2060, 1 in 100 frames of a 7-minute game took 16.6 ms on average, with 0.2 ms of that in Vulkan calls (`249a840`). Slow frames come from the processor side.

80. The slow frame line now also has the main thread's work and gaps, the overlay and the drawing thread's processor time, each next to its usual value. "Main thread's work" includes waiting for the picture, so compare it with the usual value. On the software GPU, slow frames only came from startup, with or without the overlay.
81. `src/updates.rs` looks for updates on request. A copy built in a Git checkout asks `origin` for `main`; others ask GitHub's releases, which a private repository does not show.
82. On Windows 10 (19045) with a GeForce GT 720, Tophat downloaded and installed 0.751.0.7511602 and started the real app twice with Direct3D 11 requested (91 s and 191 s, exit code 0). The log does not show the frame rate, whether a game was joined, or which renderer Roblox used. Vulkan and Roblox links are not tested there yet.
83. On the RTX 2060 (`d0f5d86`), 1,005 slow frames of 16.7 ms had 4.9 ms of processor time on the drawing thread, so it mostly waited. Roblox's own locks wait through libc's `syscall`, not `pthread_*`. `bionic_syscall_ffi` passes every call on unchanged and times the futex ones. The slow frame line now names the threads that ended the long waits. Look there before changing anything about rendering.
84. Windows no longer empties Tophat's working set every minute, which made the next click load the whole program again. It does so once, when Roblox starts. "Set to fastest" sets every slow-card switch and a 240 fps limit.
85. RTX 2060, `1e6fe2b`, one game each: with Multithreaded rendering 227 fps and 984 slow frames of 20.2 ms (15.1 ms waiting for other threads); without it 304 fps and 2,118 of 11.5 ms (8.0 ms waiting). The games differed in length, so this is a hint, not proof. The line now adds up the waits by the thread that ended them and counts frames over 33 ms.
86. In some frames the drawing thread asks the main thread over a hundred times in a row, one answer per turn, and the 100 us rest came after each answer. On real Roblox's menus here a round trip took 208 us and now takes 44 us. Two parts do that: a waiting drawing thread rings a doorbell that ends the rest (`ring`), and the main thread stays alert for 50 us after an answer (`MainTurns::serve`). Whether this is what slows frames in games has to be confirmed on the RTX 2060. Never leave the doorbell unread: the main thread would spin.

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

1. Read the `slow frame(s)` line of a game on the RTX 2060 and fix the largest part.
2. Measure the single JNI `Vm` lock under real startup before redesigning it. It is what remains of the `ExceptionCheck` cost above.
3. Measure how long the texture encoder takes on the RTX 2060, and adjust `BLOCKS_PER_SECOND` in `vulkan_etc2.rs`.
4. Continue with the remaining Nightcap features, except VR: the project decided on 2026-12-22 to skip it. Texture replacement waits until the slow frames are fixed, because it has to check textures as they load.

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
