# CPU TurboBoost Toggle [Windows 10/11]

A tiny Windows system-tray tool that toggles Intel Turbo Boost on and off with one click or a global hotkey. Very convenient for laptops when you want to switch it in real time.

<img width="292" height="232" alt="image" src="https://github.com/user-attachments/assets/562d354e-e6c6-40af-b094-cf306ebed834" />

The current version is a Rust rewrite (2.x). It uses the raw Win32 API, has no runtime dependencies and builds to a single ~0.4 MB executable.

## Install

### Portable

1. Download `TurboToggle-portable.exe` from [Releases](../../releases/latest).
2. Run it and allow the UAC prompt. The tray icon appears.

### Installer (Inno Setup)

1. Download `TurboToggle-VERSION-setup.exe` from [Releases](../../releases/latest).
2. Run it, follow the wizard. Installs to `Program Files\Turbo Toggle`.

Both versions require administrator privileges, because Windows only allows power-scheme changes from an elevated process. Settings live in `%APPDATA%\TurboToggle\settings.json`.

The executable is unsigned: SmartScreen shows "Unknown publisher" (More info → Run anyway).

## Features

- Tray icon (green/grey) and Enable/Disable menu.
- Optional second tray icon with the current CPU thermal-zone temperature, in °C or °F.
- Global hotkey with six presets, custom capture and an option to disable it entirely.
- Copilot-key support (the key sends Shift+Win+F23 on newer laptops).
- Autostart through Task Scheduler, with a Run-key fallback when the executable lives in a user-writable directory.
- Restore Turbo Boost on exit, optional notifications.
- en/ru/uk/zh languages.
- Windows 11 power-mode overlay support.
- Crash diagnostics in `%LOCALAPPDATA%\TurboToggle\error.log` (rotated, throttled).

## CPU temperature

The temperature icon is off by default. Enable it in **Settings → Show CPU temperature** and choose **Settings → Temperature unit → Celsius / Fahrenheit**.

The value comes from Windows WMI, not from a kernel driver or MSR:

1. `ROOT\WMI` → `MSAcpi_ThermalZoneTemperature.CurrentTemperature` (tenths of Kelvin).
2. Fallback: `ROOT\CIMV2` → `Win32_PerfFormattedData_Counters_ThermalZoneInformation.HighPrecisionTemperature` (tenths of Kelvin), then `Temperature` (Kelvin).

This is an ACPI thermal-zone reading, not a guaranteed per-core package temperature.

## Requirements

- Windows 10 or 11 (x64)
- Administrator privileges
- Intel processor

## Build

Requirements:

- Rust 1.100.1 (pinned in `rust-toolchain.toml`)
- Visual Studio Build Tools 2026 with the **Desktop development with C++** workload and a Windows SDK (MSVC linker and `rc.exe`)
- Inno Setup 7.1.1 for the installer

Build the portable executable:

```powershell
cargo build --release --locked
```

Output: `target\release\turbo-toggle.exe`.

Build the installer (the executable must exist first):

```powershell
& "$env:LOCALAPPDATA\Programs\Inno Setup 7\ISCC.exe" `
  "/DMyAppVersion=2.1.0" installer\TurboToggle.iss
```

Output: `publish\TurboToggle-2.1.0-setup.exe`.


## License

MIT — see [LICENSE](LICENSE).

## Known Limitations

- Requires administrator rights (UAC prompt on every manual start).
- Intel-only; AMD Turbo Core is not exposed by this power API.
- Temperature is an ACPI thermal-zone value, not a per-core package sensor. On systems without a usable WMI thermal zone the icon shows `--`.
- Unsigned executable.
