# The Android client on Windows

Roblox's Android library is x86-64 code for Linux. Windows can run the
instructions, but not what surrounds them. Tophat supplies that itself: no
virtual machine, no Android and no Wine.

## What is different

| Android code expects | On Windows |
|---|---|
| Linux's calling convention | Everything Roblox calls is `extern "sysv64"`. Vulkan functions get a small adapter each (`vulkan_abi.rs`). |
| Bionic, Android's C library | `src/runtime/winlibc/`: files, sockets, epoll, futexes, threads, time, text and math on Win32. |
| Thread data at `%fs` | Windows keeps its own at `%gs` and clears `%fs`. Tophat changes the 2,916 instructions that read it to use a free slot at `%gs:0x28`. |
| The `syscall` instruction | 16 places. Tophat replaces each with an invalid instruction and answers from an exception handler. |
| A stack that is there as a whole | Threads get their whole stack at once, as Android's compiler does not touch it page by page. |
| Links in the file system | Need special rights on Windows, so `bionic_path.rs` redirects those paths instead. |
| Paths such as `/home/me/x` | `C:\Users\me\x` is `/C:/Users/me/x` to Roblox. |
| Linux's own files | `/dev/urandom`, `/proc/meminfo`, `/proc/self/statm` and the overcommit setting are answered with Windows' values. All other Linux folders do not exist, whatever is on the drive. |

Memory is committed when Roblox maps it, not when it is first used. Doing it
later needs an exception, and Windows writes that over the 128 bytes below the
stack pointer, which Linux code uses. Roblox's allocator is told so through the
overcommit setting, or it would ask for a gigabyte at once.

## Requirements

- 64-bit Windows 10 or 11 and a graphics driver with Vulkan.
- WebView2 for Roblox's web pages, such as captchas. Windows 11 and an updated
  Windows 10 have it.

## Testing without Windows

See "Wine" in `pickup.md`. The program built with MinGW needs
`WebView2Loader.dll` next to it; Microsoft's toolchain builds it in.
