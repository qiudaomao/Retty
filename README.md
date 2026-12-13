<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Retty App Icon" />
</p>

# Retty

A native macOS & Windows GPUI + `libghostty-vt` client for [Rex](https://www.superlogical.com), styled after Rex (macOS) with a 3-level workspace hierarchy:

1. **Level 1 — Sidebar**: **Hosts & Sessions** (animated collapsible sidebar, live OSC 7501 agent status indicators, Needs You quick-jumps, drag-to-reorder sessions via `session.move`, `Sync hosts` from `rex hosts`).
2. **Level 2 — Horizontal Tab Bar**: **Tabs (Windows)** of the active session (drag-to-reorder tabs via `session.move_window`, drop a dragged pane onto any tab to `session.move_block`, or onto `+` to break it out into a new tab).
3. **Level 3 — Split Panes**: Real tiled split layout tree rendered from Rex's `LayoutNode` with Rex-style 32px pane chrome (`Split Right`, `Split Down`, `Zoom`, `Close`), drag-to-swap / drag-to-move panes, and GPU-rendered `libghostty-vt` terminals with native `GHOSTSNP` snapshot restore and Kitty keyboard encoding.

## Connection Methods
- **Local Rex server (`local://`)**: connects automatically to Rex's Unix socket on macOS/Linux (`~/Library/Application Support/rex/server.sock`) or `rex __internal dial-stdio` on Windows.
- **Tailscale / HTTPS / HTTP**: `https://mac-rex.tail1234.ts.net` (with automatic `:7297` fallback) or `http://192.168.x.x:7770`.
- **SSH (`ssh://user@host[:port]` or `~/.ssh/config` alias)**: tunnels WebSockets over `ssh` + `rex __internal dial-stdio` (inheriting `~/.ssh/config`, `ssh-agent`, ProxyJump, and Tailscale SSH; uses `ControlMaster=auto` on macOS/Linux).

## Shortcuts
- `⌘B` (`Ctrl+Shift+B` on Windows): Toggle sidebar
- `⌘T`: New tab in active session
- `⌘D` / `⌘⇧D`: Split pane right / down
- `⌘W`: Close focused pane
- `⌘+` / `⌘-`: Zoom terminal font size
- `⌘C` / `⌘V`: Copy / paste

## Building

### macOS (Apple Silicon)
`native/macos-arm64/libghostty_vt.dylib` is checked in at the pinned Rex Ghostty commit (`native/GHOSTTY_COMMIT`), so no Zig installation is needed:
```sh
cargo run
```

### Windows
Build `ghostty_vt.dll` / `ghostty_vt.lib` with Zig via `scripts/build-libghostty.ps1`, then run:
```powershell
cargo run --release
```
