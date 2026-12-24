# The Android client on Windows

Roblox's Android library is x86-64 code for Linux. Windows can run the
instructions, but not what surrounds them. Tophat supplies that itself: no
virtual machine, no Android and no Wine.

## What is different

| Android code expects | On Windows |
|---|---|
| Linux's calling convention | Everything Roblox calls is `extern "sysv64"`. Vulkan functions get a small adapter each (`windows/vulkan_abi.rs`). |
| Bionic, Android's C library | `src/runtime/windows/winlibc/`: files, sockets, epoll, futexes, threads, time, text and math on Win32. |
| Thread data at `%fs` | Windows keeps its own at `%gs` and clears `%fs`. Tophat changes the 2,916 instructions that read it to use a free slot at `%gs:0x28`. |
| The `syscall` instruction | 16 places. Tophat replaces each with an invalid instruction and answers from an exception handler. |
| A stack that is there as a whole | Roblox's threads get the size they ask for at once, as Android's compiler does not touch it page by page. The main thread gets 8 MB (`build.rs`). |
| Links in the file system | Need special rights on Windows, so `bionic_path.rs` redirects those paths instead. |
| Paths such as `/home/me/x` | `C:\Users\me\x` is `/C:/Users/me/x` to Roblox. |
| Linux's own files | `/dev/urandom`, `/proc/meminfo`, `/proc/self/statm`, `/proc/self/maps` and the overcommit setting are answered with Windows' values. `/proc/self/maps` is built from a direct `NtQueryVirtualMemory` walk, with the loaded ELF segments named from the guest-image registry (`winlibc/maps.rs`), because Windows commits guest code anonymously. All other Linux folders do not exist, whatever is on the drive. |
| A window that always has a size | Windows gives a minimized one none. Roblox then draws to a hidden window (`windows/vulkan_minimized.rs`), and a game goes on. |
| A main thread that never stops | Windows holds it while somebody moves or resizes the window. A timer keeps Roblox's work going (`pump_and` in `window.rs`). |

Memory is committed when Roblox maps it, not when it is first used. Doing it
later needs an exception, and Windows writes that over the 128 bytes below the
stack pointer, which Linux code uses. Roblox's allocator is told so through the
overcommit setting, or it would ask for a gigabyte at once.

## Requirements

- 64-bit Windows 10 or 11 and a graphics driver with Vulkan. There is no OpenGL
  here, because Windows has no OpenGL ES.
- WebView2 for Roblox's web pages, such as captchas. Windows 11 and an updated
  Windows 10 have it.

## Keeping Linux changes from breaking it

- Code for one system is left out of the other's program, by `#[cfg]` or by a file
  of its own in `src/runtime/windows/`.
- Functions that Roblox calls are `extern "sysv64"`. `extern "C"` works on Linux
  and crashes on Windows, so a test fails on both when one slips in.
- `scripts/check-windows.sh` lints and tests both systems from Linux. Run it
  before pushing.

## If it crashes

The log (`%APPDATA%\Tophat\Logs\latest.log`) names the place. "Roblox crashed"
is in Roblox's own code, with its last words. "Crashed outside of Roblox" names
the library, which is often the graphics driver.

## Testing without Windows

See "Wine" in `pickup.md`. The program built with MinGW needs
`WebView2Loader.dll` next to it; Microsoft's toolchain builds it in.
