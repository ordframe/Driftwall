# Driftwall

Driftwall is a live wallpaper engine for Windows. It draws small shader programs behind your desktop icons, uses very little memory and CPU time, and stops drawing when you cannot see the desktop.

A wallpaper is a folder with two text files. You can write them yourself, or let an AI assistant do it with the [wallpaper prompt](wallpapers/AGENTS.md).

> **Early version.** There is no installer or download yet, so you have to build it yourself. It is tested on one PC with Windows 11 and an AMD graphics card. See [what is missing](#what-is-missing).

## Build it

You need [Rust](https://rustup.rs) (stable, MSVC) and the C++ build tools of Visual Studio, which the Rust installer offers to set up.

```powershell
git clone https://github.com/ordframe/Driftwall.git
cd Driftwall
cargo build --release
```

The program is now at `target\release\driftwall.exe`. It needs no administrator rights.

## Use it

```powershell
target\release\driftwall.exe set wallpapers\quiet-snow
```

This checks the wallpaper and shows it. Driftwall keeps running in the background when you close the terminal.

| Command | What it does |
|---|---|
| `driftwall run [folder]` | Starts in the background, with the last wallpaper if you name none |
| `driftwall set <folder>` | Checks a wallpaper, then uses it |
| `driftwall check <folder>` | Checks a wallpaper and measures its GPU cost |
| `driftwall pause`, `driftwall resume` | Stops and continues the motion |
| `driftwall status` | Shows wallpaper, state, frame rate, memory and GPU time |
| `driftwall stop` | Ends Driftwall. Your normal wallpaper is back, its setting is never changed |

Add `--json` for output that scripts can read.

## Wallpapers

| Folder | Mood |
|---|---|
| `wallpapers\slow-tide` | Soft waves in deep blue, the default |
| `wallpapers\quiet-snow` | Snow falling over dark hills with fir trees |
| `wallpapers\dune-dusk` | Warm dunes under a low sun |
| `wallpapers\slow-aurora` | Northern lights over a dark ridge |

### Make your own with an AI

1. Copy the whole text of [`wallpapers/AGENTS.md`](wallpapers/AGENTS.md) into your AI assistant and describe your idea.
2. Save the two files it returns, `wallpaper.json` and `wallpaper.wgsl`, in a new folder.
3. Run `driftwall set <folder>`.

If something is wrong, Driftwall names the file, the line and the fix. Paste that back to the AI. While a wallpaper is running, saved changes appear within about a second. If a change has a mistake, the last working version stays on screen.

## What it costs

Measured on 2026-12-29 with a Ryzen 7 5800X3D, a Radeon RX 5700 XT (driver 32.0.21045.35002) and Windows 11 build 26200, at 2560x1440 and 30 frames per second. One run of 55 seconds each, with other windows open and drawing kept on.

| | Slow Tide | Quiet Snow |
|---|---|---|
| Memory (private working set) | 17.2 MB | 17.5 MB |
| CPU, share of one core | 0.73% | 0.70% |
| GPU, busy time | 0.51% | 4.23% |
| GPU time per frame | 0.05 ms | 1.28 ms |

When a window has covered the desktop for 30 seconds, Driftwall releases the graphics card. About 2 MB of memory remain.

The work of the Windows desktop compositor, which scales the picture to the screen, is not included. Integrated graphics are not measured yet. [bench/README.md](bench/README.md) has all results, a comparison with other programs, and a script to measure it yourself.

## Safety

Wallpapers from other people are treated as untrusted:

- A wallpaper is only a shader and a few settings. It cannot open files or use the network.
- Every loop must have a fixed limit, and shaders that are too complex are refused.
- A separate process with a time and memory limit compiles the shader.
- If Driftwall or the PC goes down while a wallpaper is new, it is not loaded again automatically.

Driftwall itself uses no network, collects no data, and injects nothing into other programs.

## What is missing

- Only the primary monitor gets a wallpaper.
- Driftwall does not start with Windows, and it does not recover by itself when Explorer or the graphics driver restarts.
- It does not pause yet when the PC is locked or the display is off.
- There is no tray icon and no installer.
- Windows 10, Windows 11 before 24H2, and NVIDIA and Intel graphics are not tested.

## Development

[AGENTS.md](AGENTS.md) explains the structure and the rules, [docs/decisions.md](docs/decisions.md) the reasons behind them.

## License

[MIT](LICENSE)
