# LapCare

A tiny, battery-aware system cleaner and monitor for Windows laptops, built in Rust with `eframe`/`egui` and native Windows APIs.

## Download

**[Download LapCare for Windows](https://github.com/ItzArrav/LapCare/releases/latest/download/lapcare.exe)** — single `.exe`, no install. Just run it.

Requires Windows 10/11 (64-bit). The exe is unsigned, so Windows SmartScreen may warn on first launch — click **More info → Run anyway**.

![LapCare dashboard](assets/screenshot.png)

## Features

- **Battery logging** - records battery percentage, AC state, charge/discharge rate (mW) and remaining capacity to `battery-log.csv` every 5 minutes, all day.
- **Tray icon** - live tooltip (battery %, watts, ~time left), low-battery balloon alerts at 20% and 10%, and a **Keep awake (no sleep)** toggle (also in Battery & Log settings) that prevents Windows sleep/hibernate on battery so SSH sessions never drop.
- **Daily summary + Battery hogs** - Dashboard "Today" card (energy used, charging time, avg draw, lowest battery) computed from logged samples, and a one-shot 5-second CPU scan in the Memory tab listing the biggest battery-hog processes. Nothing extra runs in the background.
- **App usage history** - the foreground app (exe name only, never window titles) is sampled with each battery log into `app-usage.csv`; Battery & Log shows the most-used apps over the last 7 days.
- **Discharge sessions** — automatically detects each unplugged discharge run, computes average draw, projected full runtime, remaining time at the current rate, screen-on time, and plots a charge chart.
- **Screen on time** — uses real Windows power notifications (`GUID_CONSOLE_DISPLAY_STATE`), not heuristics. Logs current session, today's total, daily history (`screen-time.csv`) and transitions (`screen-events.csv`).
- **Disk Cleaner** — scans safe system locations (User Temp, Windows Temp, Crash Dumps, Thumbnail Cache, DirectX Shader Cache, Windows Update Cache, Recycle Bin) with checkboxes, a confirmation dialog before deleting, and a summary of freed space. Desktop, Downloads, Documents, Pictures, Videos and Music are **never touched**.
- **RAM trim** — trims process working sets with `EmptyWorkingSet` and reports available RAM before/after.
- **Lightweight** — compact `Copy` battery samples, cached session/screen-time snapshots, virtualized log list, minimal fonts and periodic working-set trim; ~10 MB working set when idle (private memory dominated by the AMD OpenGL driver).

## Always running, low overhead

- **Starts with Windows hidden in the tray** via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`"lapcare.exe" --minimized`): no window and no taskbar button appear at login; it just logs quietly from the tray.
- **The tray icon is status only** — clicking it does not open the window. Run `lapcare.exe` when you want to open the window (the already-running instance shows itself). Right-click the tray icon → Quit to exit.
- **Closing (X) hides back to the tray** and logging/screen-on-time tracking continue.
- **Charging and Battery history**: the Battery & Log page has a **Charging** card (start, end, duration, level range for every charging run) and a **Battery** card (discharge sessions).
- **Single instance**: a second launch never starts a duplicate logger; it wakes the existing hidden instance.
- **Runs politely**: below-normal process priority, repaints at 2 s while focused, 5 s unfocused, 60 s minimized.
- **Measured footprint**: ~8–11 MB working set, ~96 MB private commit (mostly the AMD OpenGL driver), ~0.03% of one core while minimized and ~0.36% while the window is visible.

## Data location

All logs are stored in `%LOCALAPPDATA%\LapCare`:

| File | Contents |
| --- | --- |
| `battery-log.csv` | Full battery sample history (5 min interval) |
| `screen-time.csv` | Daily screen-on seconds |
| `screen-events.csv` | Screen state transitions (0 = off, 1 = on, 2 = dim) |

## Build

Requires the Rust stable GNU toolchain for Windows plus MinGW `windres`/`ld`/`as` on `PATH`.

```bat
build.cmd
```

or

```sh
cargo build --release
```

The release binary is `target\release\lapcare.exe`.

Self-test (no GUI, prints diagnostics to `%LOCALAPPDATA%\LapCare\selftest.txt`):

```sh
lapcare.exe --selftest
```

## Project layout

- `src/main.rs` — the whole application: UI, battery/screen tracking, cleaner, RAM trim.
- `assets/` — app logo (`lapcare.png`, `lapcare.ico`, `lapcare.rc`) and source artwork.
- `build.rs` — embeds the icon into the `.exe` with `windres`.

## Notes

- Window size and position adapt to the monitor's usable work area (DPI aware).
- Logging starts automatically when the exe runs; autostart can be toggled from the Battery & Log tab.
