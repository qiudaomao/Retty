<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Retty App Icon" />
</p>

<h1 align="center">Retty</h1>

<p align="center">
  <strong>An unofficial cross-platform Rex client with its UI rewritten in GPUI and <code>libghostty-vt</code> (macOS, Windows &amp; Linux), featuring a Herdr-style 3-level layout and dual support for <code>rex</code> and <code>herdr-core</code> servers.</strong>
</p>

<p align="center">
  <a href="https://github.com/qiudaomao/Retty/releases">Download Desktop (macOS / Windows / Linux)</a> ·
  <a href="https://github.com/qiudaomao/retty-mobile">Retty Mobile (iOS / iPadOS / Android)</a> ·
  <a href="https://testflight.apple.com/join/xPNerZht">iOS TestFlight</a>
</p>

<p align="center">
  <img src="docs/screen-shots/screenshot.png" alt="Retty on macOS" width="900" />
</p>

> [!NOTE]
> **Why Retty Exists & Scope**: Retty is primarily a **personal project** built around two practical frustrations:
> 1. The official Rex client's flat 2-level layout crowds all tabs together, which quickly feels cluttered across many workspaces and agents — hence Retty's 3-level (`Hosts → Sessions → Tabs / Panes`) organization.
> 2. I also run servers on `herdr-core` and hadn't found a `herdr-core` client that felt comfortable for daily use — so Retty unifies multiple `rex` and `herdr-core` servers in one cross-platform client (macOS, Windows, and Linux).
>
> There are **no plans to support Rex's Lua extension system**, and UI/UX details are tuned purely to personal taste rather than strict 1:1 parity with the official Rex client.

---

## What Makes Retty Different

- **Native GPUI + `libghostty-vt`** — Rex client UI rewritten natively in Rust/GPUI on top of Ghostty's VT core for fast GPU rendering, Kitty keyboard/graphics, and CJK IME on **macOS, Windows, and Linux**.
- **Herdr-Style 3-Level Layout** — Clean hierarchy (`Hosts → Sessions` sidebar, capsule `Tabs`, and tiled/floating `Split Panes`) built for managing many local, remote, and AI-agent terminals at once.
- **Dual Backend (`Rex` + `herdr-core`)** — Connect to both `rex` and `herdr-core` servers side by side in the same window with unified tabs, splits, theme sync, and live agent status badges.
- **Native Agent Chat Mode** — Switch any live **Claude Code**, **Codex**, or **Antigravity CLI (`agy`)** pane between raw terminal and a native structured Chat UI with collapsible step timelines, live activity streaming, structured approval & diff cards, slash commands / `@file` mentions, image attachments, and context + `5h`/`7d` quota gauges.

## Screenshots

<p align="center">
  <img src="docs/screen-shots/chatMode.png" alt="Retty Native Agent Chat Mode on macOS" width="900" />
</p>

| Windows | Linux (Wayland) |
| :---: | :---: |
| ![Retty on Windows](docs/screen-shots/snapshot_windows.png) | ![Retty on Linux](docs/screen-shots/snapshot_linux.png) |

## Key Features

- **Flexible Host Connections**:
  - **Local (`local://`)**: Auto-connects to the local Rex Unix socket (`~/Library/Application Support/rex/server.sock`) or `rex __internal dial-stdio` on Windows, and local `herdr-core` daemons.
  - **SSH (`ssh://user@host[:port]` or `~/.ssh/config` alias)**: Tunnels cleanly over OpenSSH with key / `ssh-agent` or optional password authentication, `ProxyJump`, Tailscale SSH, and `ControlMaster=auto` on macOS/Linux.
  - **HTTP / HTTPS / Tailscale**: Direct connection to `https://…` (with automatic `:7297` fallback) or `http://host:port`, plus one-click host sync from `rex hosts`.
- **Git Worktree Management**:
  - Lightweight right-aligned pane header badge displaying the current Git branch and worktree count across `local://`, `ssh://`, and `http(s)://` / `ws(s)://` (`rex` & `herdr-core`) hosts.
  - Hovering the badge expands a compact worktree list that groups multiple panes sharing the same worktree for one-click switching, alongside quick **New Tab**, **Create Worktree**, and **Delete Worktree** actions.
  - Top-bar Git Branches popover summarizes all detected Git repositories and worktrees across connected hosts with instant keyword filtering.
- **Agent-First Ergonomics**:
  - Dedicated agent & toolchain icons (Claude, Codex, Gemini, Antigravity, OpenCode, Cargo/Rust, Python, Node, etc.) stacked cleanly on sessions and tabs.
  - Waiting / Activity (`Eye`) popover to jump straight to agents waiting for input across all hosts.
  - Native full-scrollback search (`⌘F` / `Ctrl+Shift+F` / `Alt+F`), double/triple-click word & line selection, clickable pane paths (`Copy Current Path`), and clipboard image/file drag-and-drop upload.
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
| Find in Terminal | `⌘F` | `Ctrl+Shift+F` / `Alt+F` | `Alt+F` / `Ctrl+Shift+F` |
| Copy Current Path | `⌘⇧C` | `Ctrl+Alt+C` | `Alt+Shift+C` |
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

**Prebuilt Release (`.flatpak`, `.deb`, or `.tar.gz`):**

- **Flatpak (any distro — Fedora, Arch, Ubuntu, SteamOS, NixOS, etc.):** download `Retty-linux-x86_64.flatpak` from [Releases](https://github.com/qiudaomao/Retty/releases) and install:
  ```sh
  flatpak install --user ./Retty-linux-x86_64.flatpak
  flatpak run com.retty.app
  ```
- **Debian / Ubuntu / Pop!_OS / Mint:** download `Retty-linux-x86_64.deb` from [Releases](https://github.com/qiudaomao/Retty/releases) and install:
  ```sh
  sudo apt install ./Retty-linux-x86_64.deb
  ```
- **Other Linux distros (`.tar.gz`):** extract `Retty-linux-x86_64.tar.gz` and run the bundled installer (installs `~/.local/bin/Retty`, `hicolor` icons, `.desktop` entry, and refreshes icon caches):
  ```sh
  mkdir -p /tmp/retty && tar -xzf Retty-linux-x86_64.tar.gz -C /tmp/retty
  /tmp/retty/install.sh
  ```

**Build from source:**

Build `libghostty_vt.a` with Zig via `scripts/build-libghostty-linux.sh`, then build and install the binary + desktop entry (or package a local Flatpak bundle):

```sh
./scripts/build-libghostty-linux.sh
cargo build --release
./scripts/install-linux-desktop.sh

# Or build & install as a local Flatpak bundle:
./scripts/build-flatpak.sh --install
```

## Mobile Companion (iOS, iPadOS & Android)

Looking for Retty on the go? **[Retty Mobile](https://github.com/qiudaomao/retty-mobile)** shares `crates/retty-core`, `libghostty-vt`, and pure-Rust `russh` with Retty Desktop:

- **iOS & iPadOS (TestFlight):** [Join Retty Mobile on TestFlight](https://testflight.apple.com/join/xPNerZht)
- **Android (APK Releases):** [Download from Retty Mobile Releases](https://github.com/qiudaomao/retty-mobile/releases)

## License

Apache-2.0
