# Scoping note: a Windows Hypervisor Platform backend

Status: research/scoping only. Nothing here is implemented or committed to.
This note exists so the idea is written down honestly before anyone spends
months on it. The supported paths today are unchanged: Linux is fully
playable; Windows menus work; Windows games that run the in-game integrity
check are kicked with error 304 (see `pickup.md`).

## Why this is even on the table

On Windows the runtime rewrites Roblox's code before running it: 2,916 `%fs`
thread reads become `%gs` reads, and 16 inlined `syscall` instructions become
faulting instructions the handler services (`src/runtime/windows/winlibc/fault.rs`).
Both rewrites are forced, not stylistic:

- `%fs` cannot be avoided. A probe on the GT 720 PC (2026-12-24) set the `%fs`
  base with `wrfsbase` and found Windows zeroes it across context switches, so
  the original `%fs:` reads cannot work in place.
- `syscall` cannot be avoided. User code cannot redirect the SYSCALL MSR, so a
  Linux `syscall` instruction either reaches Windows' kernel with the wrong
  number or must be turned into something that faults.

Roblox's in-game check reads its own code in memory and checksums it. Because
the code genuinely differs, the checksum differs, and error 304 fires. No
in-place trick hides this on the target hardware: fault-emulating the `%fs`
reads means an exception per read (millions per second); execute-only pages
that return the original bytes on read need EPT/PKU control a normal process
does not have. Linux never hits any of this because the Linux kernel gives each
thread a real `%fs` base and services real syscalls, so Roblox's code runs
byte-for-byte unmodified.

The hypervisor route is the one way to give Roblox the same thing on Windows:
run its code as a **guest** with a real `%fs` base in the VCPU and real syscall
traps, so the bytes in memory are the original bytes and the checksum passes.

## What WHP gives us

The Windows Hypervisor Platform (WHP, `WinHvPlatform.dll`) is a user-mode API,
built on the same hypervisor as Hyper-V, that lets a normal process create a VM
partition, map host memory into guest physical space, create virtual
processors, set their registers (including the FS/GS base and CPUID results),
and run them, taking a VMEXIT back to our code on syscalls, memory-access
faults and halts. It is what QEMU's `whpx` accelerator and Elastic's WinVisor
use. It needs SLAT (EPT) and hardware virtualization, is tested from Windows 10
2004 onward, and is enabled through the "Windows Hypervisor Platform" optional
feature.

Prior art for the exact shape we need:

- **Noah** loads a Linux ELF into a VM with no kernel and traps its syscalls out
  to a user-space monitor that emulates them with host calls. Its macOS form is
  real; its Windows port (NoahW) is described as preliminary. This is our
  architecture, on a different hypervisor API.
- **WinVisor** (Elastic) drives Windows user-mode code under WHP with per-syscall
  interception, proving the WHP control loop and single-stepping work.
- **WSL1** did Linux-syscall translation on Windows, in a kernel pico driver,
  and documented the hard cases (`fork`/`clone` have no clean NT mapping).

## The architecture it forces

This is not a layer added under the current runtime. It replaces how guest and
host meet. Today Roblox's code runs **in-process**: it calls winlibc and the JNI
bridge as ordinary function calls in one shared address space, with host
callbacks. A VCPU cannot do that — guest code and the Win32-using host live on
opposite sides of a VMEXIT.

- **All of Roblox runs as guest, or none does.** Control flow cannot straddle
  the VM boundary; you cannot have Roblox's code execute in-process (and so be
  patched) for some functions and as pristine guest code for others. So the
  whole client, and the Bionic libc compiled into it, run in the partition.
- **The monitor replaces winlibc's call interface, not its logic.** winlibc
  already knows what each syscall means (futex, mmap, mprotect, openat, …). That
  semantic code is largely reusable, but it must be driven from a VMEXIT handler
  that reads guest registers and guest memory, instead of being called directly
  with host pointers.
- **Memory.** Map one large host allocation as the guest's RAM and run the guest
  with a flat page layout so a guest address translates to a known host address.
  We own the guest's CR3, GDT and page tables — the low-level job a loader/kernel
  does. The ELF mapper's segment work is partly reusable here.
- **Threads.** Each guest thread is a WHP virtual processor on its own host
  thread. `clone` creates a VCPU; `futex` becomes a host futex on shared guest
  memory. Workable but intricate, and the WSL1 note about `clone` applies.
- **Graphics is the sharp edge.** Rendering is host code (Vulkan on the GT 720)
  and must stay host code. Roblox's render thread would be a guest VCPU that
  needs to reach host Vulkan constantly. That boundary — marshalling draw work
  out of the guest without a VMEXIT per call — is its own sub-project, second in
  difficulty only to performance.
- **Performance is the existential risk.** Every trapped syscall and contended
  futex is a VMEXIT (~1 µs and up). Roblox is heavily threaded and the GT 720 PC
  is already CPU-bound (multi-second main-thread stalls in the logs). VMEXIT cost
  on the hot paths could make it unplayable even when it is correct.

## Two risks that can kill this before any code

1. **Does the anti-cheat tolerate a hypervisor at all?** Enabling WHP turns on
   the Windows hypervisor, which is detectable (the CPUID hypervisor-present
   bit, and more). Anti-cheats react to virtualization. We can spoof the guest's
   CPUID so Roblox-in-the-VM does not see the bit, but host-level presence and
   timing/introspection checks are a live arms race (see the VIC research on VM
   introspection in game cheating). We would be adopting virtualization to beat
   a code check, and virtualization is itself something modern anti-cheats hunt.
2. **Is it fast enough on this class of CPU?** Only a measured prototype answers
   this.

## Phased plan, cheap gates first

- **Gate A — hypervisor tolerance (days, mostly the owner's PC).** Enable the
  "Windows Hypervisor Platform" feature and run the official Roblox PC client in
  a game. If Roblox refuses or kicks merely because the host hypervisor is on,
  the whole route is dead for near-zero cost. (Millions run Roblox with WSL2/VBS,
  so this likely passes — but confirm on the actual PC and Roblox build. The
  Android client's protection may differ from the PC client's.)
- **Gate B — performance probe (weeks).** A minimal WHP VMM that loads a tiny
  static multithreaded Linux ELF, sets a real FS base, traps `write`/`futex`/
  `exit`, and measures VMEXIT throughput under futex contention on the target
  CPU. If a VMEXIT-heavy loop is an order of magnitude too slow, stop.
- **Phase 1 (weeks).** The core loop end to end on a trivial static ELF: long
  mode, flat mapping, single VCPU, real FS base, `write`+`exit` to the console.
- **Phase 2 (months).** Port winlibc's syscall semantics behind the monitor;
  guest page-table management for `mmap`/`mprotect`; `clone`→VCPU and `futex`.
  Target: a multithreaded Linux test program runs correctly.
- **Phase 3 (months).** Load `libroblox.so` unmodified; marshal the JNI bridge
  across the boundary; reach the headless AppReady sequence. Self-test that the
  code pages read back byte-identical.
- **Phase 4 (months, hard).** The graphics boundary: get the render thread's
  Vulkan work from guest to host without a per-call VMEXIT.
- **Phase 5.** Integrate, optimise the VMEXIT hot paths, test real gameplay, and
  confirm error 304 is gone and nothing else flags the VM.

## Gate results (GT 720 PC, 2026-12-24)

- **Gate A passed.** With the Windows Hypervisor Platform feature on and
  `systeminfo` reporting "A hypervisor has been detected," the official Roblox PC
  client played a game normally. So a merely-present host hypervisor does not, by
  itself, make Roblox refuse. (Guest-side VM detection and the Android client's
  own stance are later, untested risks.)
- **Gate B failed for this hardware.** The syscall rate was measured directly by
  counting at `winlibc::syscall` during a real game (the counter is still in the
  build): **43.4 million system calls in 109 s — 398k/s — essentially all futex**
  (14.3M wait, 29.1M wake). That is the VMEXIT rate a hypervisor backend would
  pay, and it is the whole-run average; it spikes far higher during the stalls.
  At even an optimistic ~1 µs per futex VMEXIT, 398k/s is ~40% of a core spent in
  transitions alone, and a futex exit is more than a bare VMEXIT (it wakes
  another VCPU). On a machine already CPU-bound and stuttering (48% of 4 cores,
  multi-second stalls), that overhead makes 304 games unplayable even if they
  connect. The number did not need the Phase-1 VMM to be built.

The deeper finding is a contradiction the route cannot escape. Passing the
checksum **requires** running Bionic's own code unmodified, and Bionic's own
synchronisation is what makes 398k futex calls a second. The current in-process
port is fast precisely because it **replaces** that hot code with winlibc's
Windows-primitive sync — which is exactly the modification error 304 detects. So
the fix for 304 (pristine Bionic in a VM) reintroduces the sync cost the current
port removes, and on weak hardware the VM is slower by construction, on the one
path that matters most.

## Recommendation

Shelve the WHP route for the GT 720-class target. Gate A cleared the cheapest
kill-risk, but Gate B's measured 398k futex calls a second make a VMEXIT-per-
syscall backend too slow to be playable on that CPU, and the pristine-Bionic
contradiction means it would stay slower than the current port by design. Revisit
only if the target is a much faster CPU, and even then the graphics boundary,
months of work, and guest-side VM detection remain open. Keep the current
in-process port as the supported Windows path, with in-game (error-304) titles
documented as unsupported. Linux is unaffected. The `tophat.exe` "Guest system
calls:" line is kept as ongoing telemetry; it also measures the sync pressure
behind the separate GT 720 performance problem.
