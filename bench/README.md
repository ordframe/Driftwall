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

### Milestone 2, 2026-12-29

Same PC, 2560x1440, 30 fps, desktop covered, "visible" measured with `--no-pause`. 8 seconds warm-up, one 55-second run each.

| | Slow Tide, scale 0.5 | Quiet Snow, scale 0.75 |
|---|---|---|
| Private memory, average | 17.2 MB | 17.5 MB |
| Committed memory, maximum | 25.9 MB | 26.5 MB |
| CPU, share of one core | 0.73% | 0.70% |
| GPU, busy time | 0.51% | 4.23% |
| Graphics memory | 10.3 MB | 19.8 MB |
| GPU time per frame, median | 0.05 ms | 1.28 ms |

- The background process with a desktop that was covered from the start: 1.3 MB in use, 1.9 MB committed (one reading of `driftwall status`).
- `driftwall check` showed 0.51 ms for Quiet Snow, less than here. It keeps the GPU busy, so the GPU runs at a higher clock. In another short run at a lower clock the same picture took 2.27 ms.

### Direct3D 11, 2026-12-29

Same PC, scene and settings as milestone 1 below. The desktop was covered, "visible" was measured with `--no-pause`.

| | Visible | Paused for more than 30 s | wgpu before, visible |
|---|---|---|---|
| Private memory, average | 16.1 MB | 2.0 MB | 46.3 MB |
| Committed memory, maximum | 24.9 MB | 3.1 MB | 65.7 MB |
| CPU, share of one core | 0.59% | 0.08% | 1.51% |
| GPU, busy time | 0.51% | not measured | 1.34% |
| Graphics memory | 10.3 MB | not measured | 41.4 MB |
| GPU time per frame, median | 0.05 ms | none | 0.29 ms |

- The paused values come from Driftwall's own report and one sample, the CPU value covers the whole pause including the first 30 seconds.
- Memory stayed at 16.1 MB for 300 seconds and 9,000 frames. Longer runs are not tested.
- Releasing and restarting the GPU leaves roughly 50 KB behind each time (41 cycles, committed memory while released from 8.0 to 10.0 MB).
- GPU time per frame no longer contains an upscale pass. The desktop compositor scales now, and its cost is not included.
- Only this one AMD card was tested.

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

### Comparison, 2026-12-29

Same PC, 2560x1440, one 60-second run each. All but the last show the same scene at render scale 0.5.

| | Private memory, average | Committed, maximum | CPU, share of one core | GPU, busy time |
|---|---|---|---|---|
| Driftwall with Direct3D 11 (later the same day, covered desktop) | 16.1 MB | 24.9 MB | 0.6% | 0.51% |
| Driftwall with wgpu | 46.2 MB | 67.0 MB | 1.4% | 1.32% |
| frame-rust 3.7.0, web page | 36.4 MB | 169.6 MB | 7.7% | 1.54% |
| Lively 2.2.1.0, web page | 223.0 MB | 347.3 MB | 8.9% | 1.68% |
| frame-rust 3.7.0, built-in color shader, **different scene** | 44.3 MB | 69.8 MB | 1.2% | 0.52% |

How to read this (the text is about the wgpu version, the reason for the change to Direct3D 11):

- Against web wallpapers Driftwall needs about a fifth of the CPU time. frame-rust still shows less private memory, because it hands pages back to Windows. Its committed memory is 2.5 times as high.
- Against frame-rust's own native renderer there is no real difference in memory and CPU. That run drew about 24 instead of 30 frames per second and a simpler picture, so its GPU value is not comparable.
- frame-rust was started with its `frame-tools` program, without its tray manager. The web run used `--no-pause`, because a first run was paused by a window and had to be thrown away. Lively ran complete, with its window closed.
- Drawing for the web runs is limited to 30 fps by the page. The real rate was not measured.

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
target\release\driftwall.exe run wallpapers\slow-tide --seconds 150
```

In a second one:

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name driftwall -Label driftwall-visible
```

### Lively Wallpaper

1. Add `bench\slow-tide-web\index.html` to the library in its window (the command line only accepts project folders) and set it on the primary monitor only.
2. Close the Lively window. It keeps running in the tray.
3. Measure. The web player and its browser processes are children of `Lively.exe` and are counted.

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name Lively -Label lively-visible
```

### frame-rust

Its `frame-tools.exe` starts a wallpaper without the interface. Put `index.html` in a folder together with this `project.json`:

```json
{"type":"web","file":"index.html","title":"Slow Tide benchmark"}
```

```powershell
bin\frame-tools.exe run-wallpaper <folder> --monitor \\.\DISPLAY1 --fps 30 --no-tray --mute --seconds 150
```

```powershell
powershell -ExecutionPolicy Bypass -File bench\measure.ps1 -Name frame-tools -Label frame-rust-web
```

### Check before trusting a result

- The summary lists the process names. For a web wallpaper there must be browser processes such as `msedgewebview2.exe` or `CefSharp.BrowserSubprocess.exe`. If they are missing, they were started by another process: pass their ids with `-Id` as well.
- "GPU, busy time" must be above zero in every row of the CSV. Otherwise the program was paused for a while and the averages look too good. The script warns about this.
- For the paused case, maximize a window on the primary monitor and measure again.
