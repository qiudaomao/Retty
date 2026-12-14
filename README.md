<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Retty App Icon" />
</p>

<h1 align="center">Retty</h1>

<p align="center">
  <strong>An unofficial, personal-use cross-platform client inspired by <a href="https://www.superlogical.com/updates/public-testing-beginning">Superlogical's Rex</a>, written in Rust with <a href="https://www.gpui.rs/">GPUI</a> and Ghostty's <code>libghostty-vt</code> (macOS, Windows &amp; Linux). Connects to both <code>rex</code> and <code>herdr-core</code> servers with a 3-level layout.</strong>
</p>

<p align="center">
  <img src="docs/screen-shots/screenshot.png" alt="Retty on macOS" width="900" />
</p>

> [!NOTE]
> **About this project**: Retty is an unofficial personal project and is not affiliated with Superlogical. It exists for two simple reasons:
> 1. I wasn't comfortable with the official Rex client's flat 2-level layout where all tabs pile up together, so Retty uses a 3-level (`Hosts → Sessions → Tabs / Panes`) structure instead.
> 2. I also run servers on `herdr-core` and hadn't found a `herdr-core` client that felt right for daily use — so Retty connects to multiple `rex` and `herdr-core` servers in one native app.
>
> **Not planned**: Rex's Lua extension system. The focus is strictly multi-server compatibility across macOS, Windows, and Linux, with UI and ergonomics tuned purely to personal taste.

---

## What Makes Retty Different

- **Native GPUI + `libghostty-vt`** — Rex client UI rewritten natively in Rust/GPUI on top of Ghostty's VT core for fast GPU rendering, Kitty keyboard/graphics, and CJK IME on **macOS, Windows, and Linux**.
- **Herdr-Style 3-Level Layout** — Clean hierarchy (`Hosts → Sessions` sidebar, capsule `Tabs`, and tiled/floating `Split Panes`) built for managing many local, remote, and AI-agent terminals at once.
- **Dual Backend (`Rex` + `herdr-core`)** — Connect to both `rex` and `herdr-core` servers side by side in the same window with unified tabs, splits, theme sync, and live agent status badges.

## Screenshots

| Windows | Linux (Wayland) |
| :---: | :---: |
| ![Retty on Windows](docs/screen-shots/snapshot_windows.png) | ![Retty on Linux](docs/screen-shots/snapshot_linux.png) |

## Key Features

- **Flexible Host Connections**:
  - **Local (`local://`)**: Auto-connects to the local Rex Unix socket (`~/Library/Application Support/rex/server.sock`) or `rex __internal dial-stdio` on Windows, and local `herdr-core` daemons.
  - **SSH (`ssh://user@host[:port]` or `~/.ssh/config` alias)**: Tunnels cleanly over OpenSSH with key / `ssh-agent` or optional password authentication, `ProxyJump`, Tailscale SSH, and `ControlMaster=auto` on macOS/Linux.
  - **HTTP / HTTPS / Tailscale**: Direct connection to `https://…` (with automatic `:7297` fallback) or `http://host:port`, plus one-click host sync from `rex hosts`.
- **Agent-First Ergonomics**:
  - Dedicated agent & toolchain icons (Claude, Codex, Gemini, Antigravity, OpenCode, Cargo/Rust, Python, Node, etc.) stacked cleanly on sessions and tabs.
  - Waiting / Activity (`Eye`) popover to jump straight to agents waiting for input across all hosts.
  - Clipboard image & file paste (and drag-and-drop) with automatic local/remote upload so you can send screenshots and files directly to terminal agents.
- **Customizable & Cross-Platform**:
  - Built-in Action Menu (`⌘⇧P`) and Settings (`⌘,`) with **General** (language switcher: English / 中文, copy on select, GitHub Releases OTA updates with SHA-256 verification), **Appearance** (separate Light & Dark themes synced to terminal palette), **Shortcuts** (inline rebinding with conflict detection), and **Hosts** management.
  - Right-click context menus to rename sessions, tabs, and panes (with native IME support).

## Default Shortcuts

| Action | macOS | Windows (Rex Default) | Windows (Alt Preset) |
| --- | --- | --- | --- |
| Action Menu | `⌘⇧P` | `Ctrl+Shift+P` | `Alt+Shift+P` |
| Settings | `⌘,` | `Ctrl+,` | `Alt+,` |
| Toggle Sidebar | `⌘B` | `Ctrl+Shift+B` | `Alt+B` |
| New Tab | `⌘T` | `Ctrl+Shift+T` | `Alt+T` |
| Switch to Tab 1–8 / Last | `⌘1`–`⌘9` | `Ctrl+1`–`Ctrl+9` | `Alt+1`–`Alt+9` |
| Previous / Next Tab | `⌘⇧[` / `⌘⇧]` | `Ctrl+Shift+Tab` / `Ctrl+Tab` | `Alt+Shift+[` / `Alt+Shift+]` |
| Split Pane Right / Down | `⌘D` / `⌘⇧D` | `Ctrl+Shift+D` / `Ctrl+Alt+D` | `Alt+D` / `Alt+Shift+D` |
| Clear Terminal & Scrollback | `⌘K` | `Ctrl+Shift+K` | `Alt+K` |
| Close Pane / Close Tab | `⌘W` / `⌘⇧W` | `Ctrl+Shift+W` / `Ctrl+Alt+W` | `Alt+W` / `Alt+Shift+W` |
| Copy / Paste | `⌘C` / `⌘V` | `Ctrl+Shift+C` / `Ctrl+Shift+V` | `Alt+C` / `Alt+V` (or `Ctrl+Shift+C/V`) |
| Font Size + / - / Reset | `⌘+` / `⌘-` / `⌘0` | `Ctrl++` / `Ctrl+-` / `Ctrl+0` | `Alt++` / `Alt+-` / `Alt+0` |
| Toggle Full Screen | `⌃⌘F` | `F11` | `F11` |

On Windows, switch between **Rex Default** (`Ctrl+Shift`) and **Alt (Mac-like)** in **Settings → Shortcuts** to avoid `Ctrl` conflicts inside shells, tmux, and editors. All shortcuts can also be customized individually in **Settings → Shortcuts** or directly inside the Action Menu.

## Building

### macOS (Apple Silicon)

`native/macos-arm64/libghostty_vt.dylib` is checked in at the pinned Ghostty commit (`native/GHOSTTY_COMMIT`), so no Zig installation is required:

```sh
cargo run
```

To package a standalone `Retty.app` bundle with `Retty.icns` and `libghostty_vt.dylib`:

```sh
./scripts/bundle-macos.sh
```

### Windows

Build `ghostty-vt.dll` / `ghostty-vt.lib` with Zig via `scripts/build-libghostty.ps1`, then build and run:

```powershell
.\scripts\build-libghostty.ps1
cargo run --release
```

To build a Windows installer (`dist\Retty-windows-x86_64-setup.exe`, requires Inno Setup 6):

```powershell
.\scripts\build-windows-installer.ps1
```

### Linux (Wayland & X11)

Build `libghostty_vt.a` with Zig via `scripts/build-libghostty-linux.sh`, then build and install the binary + desktop entry:

```sh
./scripts/build-libghostty-linux.sh
cargo build --release
./scripts/install-linux-desktop.sh
```

## Credits & License

UI design heavily inspired by [Superlogical's Rex](https://www.superlogical.com/updates/public-testing-beginning). Powered by [GPUI](https://www.gpui.rs/) and Ghostty's `libghostty-vt`. Third-party process/agent glyphs follow their respective licenses in [`assets/glyphs/GLYPH-LICENSES.txt`](assets/glyphs/GLYPH-LICENSES.txt).

Licensed under Apache-2.0.
