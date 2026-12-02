# Kaista

Windows tray app that shows download and upload speed, with a pop-up graph. Inspired by DU Meter.

![Graph layouts, styles and the per-app view](docs/graph-styles.png)

## Install

1. Download `kaista.exe` from [Releases](https://github.com/Tiaxi/kaista/releases) and put it somewhere
   permanent, e.g. `%LOCALAPPDATA%\Kaista\`. Requires 64-bit Windows 10 1607+ or Windows 11.
2. Run it. The exe is unsigned: at the SmartScreen warning choose *More info → Run anyway*.
3. Right-click the tray icon → *Start with Windows*.

Windows 11 may hide the icon under `^`. Drag it onto the taskbar to keep it visible.

## Use

- **Left-click** the tray icon to show or hide the graph. If the graph is covered or on another
  virtual desktop, the click brings it to the front instead. The graph is also in Alt+Tab.
- Drag the graph to move it and drag its edges to resize it.
- Click **Apps** in the graph's header to see each app's download and upload speed. Windows only
  shows per-app traffic to administrators, so click *Restart as administrator* there. To start that way
  at sign-in, tick *Settings → Start with Windows → As administrator*.
- **Right-click** the icon or the graph → *Settings* for layout, style, scale, grid, colors,
  transparency, always on top, click-through, theme, text size and units. Changes apply immediately.

Settings are stored in `HKCU\Software\Kaista`. To uninstall, untick *Start with Windows*, exit, and delete the exe.

## Build

```sh
sudo dnf install mingw64-gcc   # or apt install gcc-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
cargo build --release          # target/x86_64-pc-windows-gnu/release/kaista.exe
```

`cargo build --features snapshot` builds a version that renders every graph style to a BMP when run with
`KAISTA_SNAPSHOT=<file>`, or the settings window with `KAISTA_SNAPSHOT_SETTINGS=<file>`, so you can check
the look under Wine. `cargo build --example ifdump` lists the network adapters Windows reports.

## Release

Set `version` in `Cargo.toml` and push a matching tag, e.g. `v0.2.0`. CI builds and publishes the exe.
Versions with a suffix (`v0.2.0-beta.1`) are published as pre-releases.

## License

[MIT](LICENSE)
