# Measuring

`measure.ps1` measures any program together with all of its child processes. It waits 30 seconds, samples for 60 seconds, prints a summary and writes a CSV to `bench/results/`. It needs no administrator rights.

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name driftwall -Label driftwall-visible
```

| Value | Meaning |
|---|---|
| Private memory | Private working set, the "Memory" column of Task Manager |
| Committed memory | Everything reserved, including what Windows has moved out of RAM. Compare this too: a program can make the first number small by handing pages back. |
| CPU | From cycle counts. Windows' usual CPU time only looks at timer ticks and misses programs that work in short bursts. |
| GPU, busy time | Sum over all GPU engines. It depends on the current GPU clock, so compare only runs on the same PC. |

The cost of the desktop compositor (`dwm.exe`) is not included for any program.

## Results

### Milestone 1, 2026-12-29

Ryzen 7 5800X3D, Radeon RX 5700 XT (driver 32.0.21045.35002), Windows 11 build 26200, 2560x1440, 30 fps, render scale 0.5, built-in example shader. One 60-second run each. A browser, Discord and a snow overlay were open.

| | Goal | Visible | Paused |
|---|---|---|---|
| Private memory, average | under 50 MB | 46.3 MB | 27.8 MB |
| Committed memory, maximum | | 65.7 MB | 46.4 MB |
| CPU, share of one core | | 1.51% | 0.10% |
| CPU, share of the PC | under 1% | 0.094% | 0.006% |
| GPU, busy time | | 1.34% | 0.00% |
| GPU time per frame (`--gpu-time`) | under 2 ms | 0.29 ms median, 0.44 ms p95 | none |

What these numbers do not show:

- **The goals are meant for integrated graphics.** This PC has none, so they are not confirmed yet.
- **The desktop was covered by other windows.** "Visible" was measured with `--no-pause`, which keeps rendering anyway.
- **Memory is at the limit.** It started at 45.1 MB and rose in small steps to 48.9 MB within 12 minutes at 60 fps. A stress test with 85,765 frames stayed level at 50.8 MB, so there is no leak per frame. Runs of several hours are not tested.

Where the memory goes, measured on the same PC:

| Step | Private memory |
|---|---|
| Program start | 0.8 MB |
| Bare Direct3D 12 device without wgpu, for comparison | 28.0 MB |
| Bare Direct3D 11 device without wgpu, for comparison | 17.1 MB |
| Driftwall, everything set up, no frame drawn yet | 27.8 MB |
| Driftwall while rendering | 45 to 49 MB |

Most of it is the Direct3D 12 runtime and the graphics driver, not wgpu's setup.

## Comparing with Lively Wallpaper and frame-rust

Use the same scene, resolution and frame rate for all three. `slow-tide-web/index.html` is the Driftwall example shader as a web page, with the same math, 30 fps and render scale 0.5. Both programs can play web pages. Neither runs WGSL files, so this compares complete programs and not only their renderers.

For every run:

1. Install the program from its official release page: [Lively](https://github.com/rocksdanister/lively/releases), [frame-rust](https://github.com/aliumutidiz/frame-rust/releases).
2. Exit all other wallpaper programs, overlays and heavy applications. Plug in a laptop.
3. Open a terminal in this folder, **not maximized**. Minimize everything else, so that the desktop of the primary monitor stays visible. A covered desktop pauses all three programs.
4. Start the measurement and leave the PC alone for 90 seconds.
5. Repeat three times and use the median.

### Driftwall

In one terminal:

```powershell
target\release\driftwall.exe --seconds 150
```

In a second one:

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name driftwall -Label driftwall-visible
```

### Lively Wallpaper

1. Add `bench\slow-tide-web\index.html` to the library and set it on the primary monitor only.
2. Close the Lively window. It keeps running in the tray.
3. Measure. The web player and its browser processes are children of `Lively.exe` and are counted.

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name Lively -Label lively-visible
```

### frame-rust

1. Add the same page as a web wallpaper on the primary monitor only, with a limit of 30 fps.
2. Close its window. According to its README that frees the interface.
3. Look up the process name, then measure with that name.

```powershell
Get-Process *frame* | Select-Object ProcessName, Id
```

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name frame-rust -Label frame-rust-visible
```

### Check before trusting a result

- The summary lists the process names. For a web wallpaper there must be browser processes such as `msedgewebview2.exe` or `CefSharp.BrowserSubprocess.exe`. If they are missing, they were started by another process: pass their ids with `-Id` as well.
- "GPU, busy time" must be above zero. Otherwise the program was paused.
- For the paused case, maximize a window on the primary monitor and measure again.
