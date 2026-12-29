# Decisions

Newest first. Each entry says what was decided and why.

## 2026-12-29: Milestone 1

**wgpu 31 stays for now.** Memory is just below the 50 MB goal, see `bench/README.md`. A bare Direct3D 12 device already takes 28 MB on the test PC, so removing wgpu alone would not change the picture much. Direct3D 11 starts at 17 MB and would be the real alternative. Two settings matter: `max_non_sampler_bindings` is 256, because wgpu reserves 32 bytes for each one up front so the default of one million would reserve 32 MB. `MemoryHints::MemoryUsage` keeps the allocation blocks small.

**`windows` 0.62 instead of the newest version.** wgpu 31 uses 0.62 itself. A second version would only add build time.

**FXC compiles the shaders.** It is part of Windows. DXC would mean shipping extra DLLs.

**Two threads.** A window inside Explorer's window tree shares its input queue with Explorer, so a blocked window thread can freeze the desktop. The main thread only handles messages and the pause rule. The render thread owns the GPU and may wait for it.

**The manifest is required.** `CreateWindowEx` refuses layered child windows unless the program declares support for Windows 8 or later, and reports no error code. The raised desktop of Windows 11 24H2 needs a layered child. The linker embeds the manifest, so no resource crate is needed.

**A plain window swap chain.** On the raised desktop it was compared with DirectComposition: same picture, same cost. The simpler one stays.

**The pause rule looks at all windows, not at the focused one.** The wallpaper is below everything else, so any opaque window that covers a monitor hides it. Click-through and translucent windows do not count, otherwise a snow or performance overlay would stop the wallpaper.

**WinEvent notifications plus a check once per second.** The notifications are delivered to our own message queue (`WINEVENT_OUTOFCONTEXT`), so nothing is loaded into other programs. Maximizing a window sends no suitable event, the check covers that. The timer is coalescable.

**GPU time is measured only with `--gpu-time`, on every 15th frame.** The query and readback buffers added about 9 MB of memory in a direct comparison, so measuring all the time would distort the memory result.

**CPU use comes from cycle counts.** `GetProcessTimes` only looks at timer ticks. It reported 0.17% of one core where the cycle counter shows about 1.5%.

**The memory report has two numbers.** "In use" is the private working set, which Task Manager shows. Windows can shrink it by moving pages out of RAM, so "committed" is reported as well.

## Open

**Shader time after long runs.** `time` is a 32-bit float in seconds. After about three days its steps are 1/32 s, after about six days 1/16 s, which is longer than a frame at 30 fps. Motion then becomes uneven. This follows from the format in `wallpapers/AGENTS.md` and needs a decision in milestone 2.
