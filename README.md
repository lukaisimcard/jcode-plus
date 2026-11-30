<p align="center">
  <img src="extra/logo/jcode-plus-256.png" width="128" alt="jcode+ logo">
</p>

<h1 align="center">jcode+</h1>

<p align="center">
  A GPU-accelerated desktop workspace for Windows, macOS and Linux for the <a href="https://github.com/1jehuang/jcode">jcode</a> coding agent, built on <a href="https://github.com/alacritty/alacritty">Alacritty</a>.
</p>

<p align="center">
  <a href="../../releases/latest"><img alt="Download" src="https://img.shields.io/badge/download-latest%20release-black?style=flat-square"></a>
  <a href="../../actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/lukaisimcard/jcode-plus/ci.yml?branch=main&style=flat-square&label=CI"></a>
  <img alt="Platform" src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-black?style=flat-square">
  <img alt="Rust" src="https://img.shields.io/badge/rust-1.85%2B-black?style=flat-square&logo=rust">
  <a href="#license"><img alt="License" src="https://img.shields.io/badge/license-Apache--2.0-black?style=flat-square"></a>
</p>

<p align="center">
  <b><a href="../../releases/latest">Download for Windows, macOS or Linux</a></b> ·
  <a href="#features">Features</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#keyboard-shortcuts">Shortcuts</a>
</p>

<p align="center">
  <img src="docs/screenshots/hero.png" alt="jcode+ running two jcode agents side by side: a codebase tour with an inline Mermaid diagram and a code change with its diff" width="100%">
</p>

jcode+ wraps jcode in a native desktop shell: tabs, split panes, a thread and project
sidebar, model and effort pickers, inline images, voice prompting and a theme studio, all
rendered on the GPU by Alacritty's OpenGL renderer. Every pane is a real terminal running a
real `jcode` process, so nothing about the agent changes. You just get a better place to run
several of them.

## Contents

- [Features](#features)
- [Screenshots](#screenshots)
- [Install](#install)
- [Build from source](#build-from-source)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Voice prompting](#voice-prompting)
- [Configuration](#configuration)
- [Credits](#credits)
- [License](#license)

## Features

**Workspace**
- Tabs with browser-style dragging: reorder, tear off into a new window, drop onto another window to merge.
- Binary split panes (`Ctrl+Shift+\` / `Ctrl+Shift+-`), focus and swap with the arrow keys, pop a pane out to its own window.
- Save and restore the whole workspace (windows, tabs, splits and jcode threads) on launch.
- Clicking a project focuses its open tab or starts a fresh jcode session there. Earlier sessions are never resumed on their own: pick one from the sidebar to resume it.

**Agent integration**
- Sidebar with **Projects**, **Threads** (LLM-summarised titles), **Recent** and **Usage** (live rate limits for every connected account).
- Model and reasoning-effort pickers in the top bar, remembered per profile.
- Per-pane composer footer with **Stop** and **Queue / Send**, plus busy state from jcode's title.
- Finish notifications: when a long turn ends in a pane you are not watching you get a native toast, an unread dot and a jump shortcut.
- Copy jcode code blocks and diffs raw (no gutters or line numbers), or pick one from a numbered list.

**Rendering**
- Kitty graphics protocol: inline images and Mermaid diagrams from jcode render in place.
- On Windows, a bundled Windows Terminal ConPTY, so images and modern escape sequences survive the console layer.
- Survives GPU resets and driver updates by rebuilding the GL context instead of crashing.

**Voice prompting**
- `Ctrl+Alt+D` or the status-bar mic dictates into the focused jcode prompt, with an input-level meter.
- Transcribed locally by [Whisper](https://github.com/ggml-org/whisper.cpp) (downloaded once, about 190 MB). Nothing leaves your PC.
- Choose the microphone and engine (Whisper, Windows online, Windows offline) in Settings. Voice prompting is Windows-only for now.

**Look and feel**
- T3 Code inspired chrome with nine built-in themes and a **Theme Studio** (HSV editor, live preview, import / export / share codes).
- Independent terminal zoom and UI scale, window opacity, monochrome or emoji icon sets.
- Every shortcut is rebindable in **Settings > Keyboard Shortcuts**.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/settings.png" alt="Settings"><br><sub><b>Settings</b>: every option is one click away. Click or press Enter to cycle through the choices.</sub></td>
    <td width="50%"><img src="docs/screenshots/theme-studio.png" alt="Theme Studio"><br><sub><b>Theme Studio</b>: nine built-in themes, your own themes and share codes.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/screenshots/diff.png" alt="A jcode diff"><br><sub><b>Diffs and code blocks</b>: copy any of them raw with one click or <code>Ctrl+Shift+P</code>, no gutters or line numbers.</sub></td>
    <td width="50%" valign="top"><sub><b>Also in the box</b><br>
      Inline images and Mermaid diagrams (Kitty graphics) · tabs you can tear off into windows ·
      native notifications when an unwatched agent finishes · live rate limits for every connected
      account · local Whisper voice prompting · rebindable shortcuts · GPU reset recovery.</sub></td>
  </tr>
</table>

## Install

First install [jcode](https://github.com/1jehuang/jcode) and make sure `jcode` is on your `PATH`.
Then grab jcode+ from the [latest release](../../releases/latest):

**Windows** (10 1809 or newer)

| Download | For |
| --- | --- |
| `jcode-plus-<version>-setup-x64.exe` | **Installer.** Installs for your user without admin rights (or for all users), adds Start menu and optional desktop shortcuts, and an uninstaller. Settings live in `%APPDATA%\jcode+`. |
| `jcode-plus-<version>-windows-x64-portable.zip` | **Portable.** Unzip anywhere (a USB stick works) and run `jcode-plus.exe`. Settings stay in `.jcode-plus\` next to the executable. |

Windows SmartScreen may warn about an unsigned download the first time: choose
**More info > Run anyway**.

**macOS** (11 Big Sur or newer, Apple silicon and Intel)

| Download | For |
| --- | --- |
| `jcode-plus-<version>-macos-universal.dmg` | **Installer.** Open it and drag **jcode+** onto **Applications**. Settings live in `~/.config/jcode+`. |
| `jcode-plus-<version>-macos-universal.zip` | **App only.** Unzip and run `jcode+.app` from anywhere. |

The app is not notarised, so the first launch is blocked: right-click **jcode+** and choose
**Open**, or run `xattr -dr com.apple.quarantine /Applications/jcode+.app`.

**Linux** (x64 and arm64, X11 or Wayland)

| Download | For |
| --- | --- |
| `jcode-plus_<version>_amd64.deb` / `_arm64.deb` | **Installer** for Debian, Ubuntu and derivatives: `sudo apt install ./jcode-plus_<version>_amd64.deb`. Adds `jcode-plus` to your `PATH` and the app menu. Settings live in `~/.config/jcode+`. |
| `jcode-plus-<version>-linux-x64.tar.gz` / `-linux-arm64.tar.gz` | **Portable.** Extract anywhere and run `./jcode-plus`. Settings stay in `.jcode-plus/` next to the binary. Needs fontconfig, freetype and libxkbcommon from your distribution. |

All platforms need a GPU with OpenGL 3.3. jcode+ looks for `jcode` on your `PATH` and, for apps
started from the Dock or an app launcher, in `~/.local/bin`, `~/.cargo/bin`, `~/.jcode/bin`,
`/opt/homebrew/bin` and `/usr/local/bin`.

### Updates

From 0.1.2 on, jcode+ updates itself. Shortly after launch (then every 6 hours) it checks the
latest GitHub release and, when there is a newer one, downloads it in the background and checks
its SHA-256. A **Restart to update** pill then shows in the status bar. Click it to install right
away: jcode+ saves your workspace, installs and reopens with the same tabs and threads.
Otherwise the update installs the next time you quit.

This works for the Windows installer and portable zip, the macOS app and the Linux tarball. A
`.deb` install only shows that a new version is available, so you install the new `.deb`
yourself. **Settings > Automatic Updates** turns the background check off, and
**Check for Updates** checks right away. Downloads and an `update.log` are kept in
`%LOCALAPPDATA%\jcode-plus\updates` (`~/Library/Application Support/jcode-plus/updates` on
macOS, `~/.local/share/jcode-plus/updates` on Linux).

## Build from source

```powershell
git clone https://github.com/lukaisimcard/jcode-plus.git
cd jcode-plus

# Optimised build with the bundled ConPTY next to the binary (MSVC toolchain)
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Toolchain msvc -Out dist

# or with the GNU toolchain
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Toolchain gnu -Out dist

# Release artifacts: portable zip + installer (needs Inno Setup 6 for the installer)
powershell -ExecutionPolicy Bypass -File scripts\package.ps1 -Version 1.0.0

# Tests
cargo test -p alacritty --bin jcode-plus
```

On macOS or Linux (Linux needs `cmake pkg-config libfreetype6-dev libfontconfig1-dev
libxcb-xfixes0-dev libxkbcommon-dev`, macOS needs the Xcode command line tools):

```sh
cargo build --release -p alacritty --bin jcode-plus   # target/release/jcode-plus

# Release artifacts: .deb + portable tarball on Linux, universal .dmg + app zip on macOS
scripts/package-unix.sh 0.1.0
```

Set `JCODE_PLUS_SHELL_ONLY=1` to open plain shells instead of jcode.

## Keyboard shortcuts

Press `Ctrl+/` in the app for the full cheat sheet. The most used defaults:

| Action | Shortcut |
| --- | --- |
| New tab / close pane | `Ctrl+Shift+T` / `Ctrl+Shift+W` |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Split right / down | `Ctrl+Shift+\` / `Ctrl+Shift+-` |
| Move focus between panes | `Ctrl+Shift+Arrows` |
| Pop pane out to a window | `Ctrl+Shift+D` |
| Toggle sidebar | `Ctrl+Shift+B` |
| Settings | `Ctrl+,` |
| Choose model / effort | `Ctrl+Shift+M` / `Ctrl+Shift+E` |
| Stop response / queue message | `Ctrl+Shift+X` / `Ctrl+Shift+Q` |
| Dictate a prompt | `Ctrl+Alt+D` |
| Copy last code block / pick one | `Ctrl+Alt+Y` / `Ctrl+Shift+P` |
| Copy inline image | `Ctrl+Shift+Y` |
| Jump to the last finished agent | `Ctrl+Alt+J` |
| Terminal zoom | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |

## Voice prompting

Press `Ctrl+Alt+D` (or click **Dictate** in the status bar) in a jcode pane, speak, and
press it again to stop. The text is typed into the prompt without pressing Enter, so you
can review it first (or turn on **Voice Auto-send**).

The default engine is **Whisper (local)**: jcode+ records while you talk and transcribes
with [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (`small.en`) when you stop,
about 3 seconds for 10 seconds of speech on a modern CPU. The engine and model (about
190 MB) are downloaded on first use into `%LOCALAPPDATA%\jcode-plus\whisper`, with progress
shown in the dictation pill. Audio never leaves your machine.

| Setting | What it does |
| --- | --- |
| Voice Microphone | Cycles through your input devices. The chosen mic becomes the Windows default only while dictating and is restored afterwards. |
| Voice Engine | **Whisper (local)**, **Windows online** dictation, or the **Windows offline** recogniser. |
| Voice Language | Language for the Windows engines (Whisper uses English). |
| Voice Pause | Silence that ends a phrase (Windows engines). |
| Voice Auto-send | Press Enter for you when you stop. |

If you see *No speech recognized*, the message tells you why: a peak level near 0% means
the selected microphone heard silence, so pick another one in **Settings > Voice
Microphone**.

## Configuration

| File | Purpose |
| --- | --- |
| `studio.toml` | Theme, layout, zoom, shortcuts, voice settings |
| `workspace.json` | Saved windows, tabs, splits and threads |
| `themes\*.jcode-theme.toml` | Your custom themes |
| `jcode+.toml` | Regular [Alacritty configuration](https://alacritty.org/config-alacritty.html) (fonts, colours, bindings) |

These live in `%APPDATA%\jcode+` (Windows) or `~/.config/jcode+` (macOS and Linux, or
`$XDG_CONFIG_HOME/jcode+`) for installed copies, and in `.jcode-plus` next to the executable
for the portable zip or tarball. When running from a source checkout they are in the
repository's `.jcode-plus\`.

## Credits

jcode+ stands on the shoulders of these projects and their contributors:

- **[Alacritty](https://github.com/alacritty/alacritty)** by Joe Wilm, Christian Duerr and
  [all Alacritty contributors](https://github.com/alacritty/alacritty/graphs/contributors).
  The terminal emulator, renderer and almost everything below the workspace layer are theirs.
- **[jcode](https://github.com/1jehuang/jcode)** by [@1jehuang](https://github.com/1jehuang) and
  [contributors](https://github.com/1jehuang/jcode/graphs/contributors), the coding agent that runs in every pane.
- **[Windows Terminal](https://github.com/microsoft/terminal)** by Microsoft, for the bundled
  ConPTY (`conpty.dll`, `OpenConsole.exe`, MIT licensed, see
  [`alacritty_terminal/assets/conpty/NOTICE.txt`](alacritty_terminal/assets/conpty/NOTICE.txt)).
- **[kitty](https://sw.kovidgoyal.net/kitty/graphics-protocol/)** by Kovid Goyal, for the
  graphics protocol used for inline images.
- **[whisper.cpp](https://github.com/ggml-org/whisper.cpp)** by Georgi Gerganov and contributors,
  and OpenAI's [Whisper](https://github.com/openai/whisper) models, for local voice prompting
  (downloaded on first use, MIT licensed).
- **[Inno Setup](https://jrsoftware.org/isinfo.php)** by Jordan Russell and Martijn Laan, for the installer.
- **[T3 Code](https://github.com/pingdotgg/t3code)**, whose clean interface inspired the studio chrome.

### Contributors

Thanks to everyone who has contributed to jcode+. See the
[contributors graph](../../graphs/contributors) for the full list. Issues and pull requests are
welcome; please run `cargo test -p alacritty --bin jcode-plus` before opening one.

## License

jcode+ is a fork of Alacritty and is released under the
[Apache License 2.0](LICENSE-APACHE), the same license as Alacritty. Some crates in this
workspace are dual licensed under [MIT](LICENSE-MIT) or Apache-2.0. Bundled third-party
components keep their own licenses as noted above.

jcode+ is an independent project and is not affiliated with or endorsed by the Alacritty
or jcode maintainers.
