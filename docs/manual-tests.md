# Manual tests

Automated tests cannot see the desktop. Go through this list before a release and note Windows version, GPU and date.

Start with `cargo run --profile quick -- run --seconds 120` in a terminal that is not maximized.

## Milestone 1

| Test | Expected |
|---|---|
| Show the desktop | The wallpaper moves on the primary monitor, icons are on top |
| Click, drag and rename an icon, right-click the desktop | Works as usual |
| Show the desktop with Win+D, then bring windows back | The wallpaper stays behind everything |
| Maximize a window on the primary monitor | Terminal prints `paused` within about one second |
| Restore or minimize it | Prints `running`, motion continues without a jump |
| Keep it covered for more than 30 seconds, then uncover it | Prints `gpu released`. Uncovering shows the normal wallpaper for a moment, then the motion continues where it stopped |
| Fullscreen game or video on the primary monitor | `paused` |
| Fullscreen on the second monitor only | Stays `running` |
| Click-through overlay across the monitor | Stays `running` |
| Press Ctrl+C | The normal wallpaper is back, the cost report is printed |
| End the process in Task Manager | The normal wallpaper is back |
| Windows 10, or Windows 11 before 24H2 | Prints `desktop: classic (WorkerW)`, all of the above works |

## Milestone 2

| Test | Expected |
|---|---|
| `driftwall set wallpapers\quiet-snow` | The wallpaper changes, the terminal is free again |
| Edit `wallpaper.json` or `wallpaper.wgsl` in an editor and save | The change is visible within about a second |
| Save a mistake | The old picture stays, `driftwall status` names file, line and fix |
| `driftwall pause`, then `resume` | The picture stops, then continues without a jump |
| Set each wallpaper and look at it for a minute | Icon labels stay readable, nothing flickers or jumps |
| `driftwall stop` | The normal wallpaper is back |
| Close the terminal that started it | The wallpaper keeps running |

The GPU hang itself is not tested on purpose, because it freezes the screen for some seconds. Tested is only what happens after a process that ended during the trial.

## Milestone 3, not built yet

Explorer restart, second monitor, mixed DPI, connecting and removing displays, lock, sleep and wake, GPU driver restart.
