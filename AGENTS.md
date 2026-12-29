# Working on Driftwall

Driftwall is a live wallpaper engine for Windows 10 and 11 that runs WGSL fragment shaders behind the desktop icons. Its point is very low resource use.

This file is for people and agents who change the engine. To make a wallpaper, read [wallpapers/AGENTS.md](wallpapers/AGENTS.md) instead. That file is the source of truth for the wallpaper format: never change it without the maintainer's approval.

## Commands

```text
cargo build --release                           the real build, slow to link
cargo build --profile quick                     optimized and quick to link, for trying things out
cargo run --profile quick -- run --seconds 20   run it here, then print what it cost
cargo test
cargo test previews -- --ignored                draw all wallpapers to target/preview, needs a GPU
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Run test, clippy and fmt before every commit. `bench/README.md` explains measuring, `docs/manual-tests.md` lists what tests cannot cover.

## Structure

| Path | Content |
|---|---|
| `src/main.rs` | Command line, starts the background process |
| `src/app.rs` | The running wallpaper: window, render, loader and pipe threads |
| `src/wallpaper.rs` | Reads a wallpaper folder, checks `wallpaper.json`, the `Problem` type |
| `src/rules.rs` | The shader rules: interface, loops, work per pixel |
| `src/loader.rs` | Compiles wallpapers in a helper process with a time and memory limit |
| `src/pipe.rs` | Named pipe between the commands and the background process |
| `src/state.rs` | Last wallpaper and the mark for dangerous ones, in `%LOCALAPPDATA%\Driftwall` |
| `src/desktop.rs` | Finds the desktop's windows, places ours behind the icons |
| `src/cover.rs` | Decides whether a window hides the wallpaper |
| `src/pacing.rs` | Frame timing and shader time, pure logic |
| `src/gpu.rs` | Direct3D 11: device, swap chain, the one render pass, GPU timing |
| `src/shader.rs` | Checks WGSL and compiles it: naga to HLSL, then FXC to bytecode |
| `src/stats.rs` | Self-reported memory, CPU and GPU cost |
| `driftwall.manifest` | Windows compatibility and DPI awareness. Layered child windows fail without it. |
| `docs/decisions.md` | Why things are the way they are |

## Hard requirements

**Desktop**
- Icons stay visible and clickable. Detect the window layout at runtime and support both the classic and the 24H2 one.
- Recover from an Explorer restart, display changes and GPU device loss.
- Restore the normal wallpaper on exit. Never write the user's wallpaper setting.
- Per-monitor DPI aware (V2).
- The window thread must never block: its input queue is tied to Explorer's.

**Efficiency**
- Render only when a frame is due. Sleep in between, never busy-wait.
- Render at `renderScale` into a swap chain of that size. The desktop compositor scales it up, there is no upscale pass of our own.
- Pause a covered monitor. Pause everything when locked or the display is off, optionally on battery.
- While paused, submit no GPU work and wake only for events or a slow safety check. Shader time stands still. Release the GPU completely after a long pause.

**Safety**
- No code injection, input hooks, drivers or administrator rights. Read the mouse with `GetCursorPos`, only when rendering.
- No network access, no telemetry.
- Wallpapers are untrusted: limit file sizes, validate JSON and WGSL, allow only the documented binding and entry point, enforce the loop rules.
- Never load a wallpaper again automatically after it hung the GPU or crashed the app.
- The background process never parses or compiles WGSL itself. Only the helper process does.

## Rules

- Stack: stable Rust, `x86_64-pc-windows-msvc`, Direct3D 11 through the `windows` crate, `naga` for WGSL. Wallpapers stay WGSL, HLSL is never written by hand. No WebView, .NET or async runtime. Justify every new dependency.
- Record important technical decisions in `docs/decisions.md`.
- Never write down a number you did not measure.
