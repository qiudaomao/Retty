<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Retty App Icon" />
</p>

<h1 align="center">Retty</h1>

<p align="center">
  <strong>An unofficial cross-platform Rex client with its UI rewritten in GPUI and <code>libghostty-vt</code> (macOS, Windows &amp; Linux), featuring a Herdr-style 3-level layout and dual support for <code>rex</code> and <code>herdr-core</code> servers.</strong>
</p>

<p align="center">
  <img src="docs/screen-shots/screenshot.png" alt="Retty Screenshot" width="900" />
</p>

---

## What Makes Retty Different

Most terminal emulators manage local shells one window at a time; most remote multiplexers lock you into a single protocol or a web wrapper. **Retty** brings together three things in one lightweight native Rust app:

- **Rex Client UI Rewritten in `GPUI` + `libghostty-vt`** — Rebuilds the Rex desktop client UI natively in Rust with GPUI (heavily inspired by Rex's macOS design) and pairs it directly with Ghostty's C/Zig VT core (`libghostty-vt`), giving you smooth 60fps GPU rendering, native `GHOSTSNP` binary snapshot restoration, Kitty keyboard encoding, Kitty Graphics Protocol inline images, and full IME + double-width CJK cursor support on **macOS**, **Windows**, and **Linux (Wayland & X11)**.
- **Herdr-Style 3-Level Workspace Layout** — Organizes dozens of concurrent local, remote, and AI-agent terminals into a clean spatial hierarchy instead of flat tab soup:
  1. **Level 1 — Sidebar (`Hosts → Sessions`)**: Multi-host collapsible tree with stacked agent/process badges, live OSC 7501 running/waiting/blocked indicators, drag-to-reorder sessions, and automatic restore of your last active session/tab/pane.
  2. **Level 2 — Unified Capsule Tab Bar (`Windows`)**: Equal-width adaptive capsule tabs with dynamic separators, drag-to-reorder, drag-a-pane-onto-tab to move, or drop onto `+` to break a pane out into its own tab.
  3. **Level 3 — Tiled & Floating Split Panes**: Real split-layout trees with interactive divider resizing, 5-zone drag-to-split/swap (Left / Right / Top / Bottom / Swap), movable & resizable floating panes, pane zoom, and instant multi-client size takeover.
- **Dual-Backend Protocol Support (`Rex` & `herdr-core`)** — Connect side-by-side to **Rex** daemons and **`herdr-core`** servers inside the exact same window and sidebar, with unified tabs, splits, floating layers, theme sync, and live activity tracking across both backends.

## Key Features

- **Flexible Host Connections**:
  - **Local (`local://`)**: Auto-connects to the local Rex Unix socket (`~/Library/Application Support/rex/server.sock`) or `rex __internal dial-stdio` on Windows, and local `herdr-core` daemons.
  - **SSH (`ssh://user@host[:port]` or `~/.ssh/config` alias)**: Tunnels cleanly over OpenSSH (inheriting `~/.ssh/config`, `ssh-agent`, `ProxyJump`, Tailscale SSH, and `ControlMaster=auto` on macOS/Linux).
  - **HTTP / HTTPS / Tailscale**: Direct connection to `https://…` (with automatic `:7297` fallback) or `http://host:port`, plus one-click host sync from `rex hosts`.
- **Agent-First Ergonomics**:
  - Dedicated agent & toolchain icons (Claude, Codex, Gemini, Antigravity, OpenCode, Cargo/Rust, Python, Node, etc.) stacked cleanly on sessions and tabs.
  - Waiting / Activity (`Eye`) popover to jump straight to agents waiting for input across all hosts.
  - Clipboard image & file paste (and drag-and-drop) with automatic local/remote upload so you can send screenshots and files directly to terminal agents.
- **Customizable & Cross-Platform**:
  - Built-in Action Menu (`⌘⇧P`) and Settings (`⌘,`) with **General** (language switcher: English / 中文, copy on select), **Appearance** (separate Light & Dark themes synced to terminal palette), **Shortcuts** (inline rebinding with conflict detection), and **Hosts** management.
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

### Linux (Wayland & X11)

Build `libghostty_vt.a` with Zig via `scripts/build-libghostty-linux.sh`, then build and install the binary + desktop entry:

```sh
./scripts/build-libghostty-linux.sh
cargo build --release
./scripts/install-linux-desktop.sh
```

## License

Apache-2.0
