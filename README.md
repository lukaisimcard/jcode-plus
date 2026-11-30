<p align="center">
  <img src="extra/logo/jcode-plus-256.png" width="128" alt="jcode+ logo">
</p>

<h1 align="center">jcode+</h1>

<p align="center">
  A GPU-accelerated Windows workspace for the <a href="https://github.com/1jehuang/jcode">jcode</a> coding agent, built on <a href="https://github.com/alacritty/alacritty">Alacritty</a>.
</p>

<p align="center">
  <a href="../../releases/latest"><img alt="Download" src="https://img.shields.io/badge/download-latest%20release-black?style=flat-square"></a>
  <img alt="Platform" src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-black?style=flat-square">
  <img alt="Rust" src="https://img.shields.io/badge/rust-1.85%2B-black?style=flat-square&logo=rust">
  <a href="#license"><img alt="License" src="https://img.shields.io/badge/license-Apache--2.0-black?style=flat-square"></a>
</p>

<p align="center">
  <img src="docs/screenshots/split.png" alt="jcode+ with two jcode agents side by side" width="100%">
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

**Agent integration**
- Sidebar with **Projects**, **Threads** (LLM-summarised titles), **Recent** and **Usage** (live rate limits for every connected account).
- Model and reasoning-effort pickers in the top bar, remembered per profile.
- Per-pane composer footer with **Stop** and **Queue / Send**, plus busy state from jcode's title.
- Finish notifications: when a long turn ends in a pane you are not watching you get a native toast, an unread dot and a jump shortcut.
- Copy jcode code blocks and diffs raw (no gutters or line numbers), or pick one from a numbered list.

**Rendering**
- Kitty graphics protocol: inline images and Mermaid diagrams from jcode render in place.
- Bundled Windows Terminal ConPTY, so images and modern escape sequences survive the Windows console layer.
- Survives GPU resets and driver updates by rebuilding the GL context instead of crashing.

**Voice prompting**
- `Ctrl+Alt+D` or the status-bar mic dictates into the focused jcode prompt, with a live transcript and input-level meter.
- Choose the microphone, engine (Windows online dictation or offline), language and pause length in Settings.

**Look and feel**
- T3 Code inspired chrome with nine built-in themes and a **Theme Studio** (HSV editor, live preview, import / export / share codes).
- Independent terminal zoom and UI scale, window opacity, monochrome or emoji icon sets.
- Every shortcut is rebindable in **Settings > Keyboard Shortcuts**.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/settings.png" alt="Settings, including the voice options"><br><sub><b>Settings</b>: everything is one click away, including the new voice options.</sub></td>
    <td width="50%"><img src="docs/screenshots/theme-studio.png" alt="Theme Studio"><br><sub><b>Theme Studio</b>: built-in themes, your own themes, share codes.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/screenshots/voice.png" alt="Voice prompting"><br><sub><b>Voice prompting</b>: live level meter while you talk to jcode.</sub></td>
    <td width="50%"><img src="docs/screenshots/single.png" alt="A single jcode pane"><br><sub><b>One agent, full window</b>: sidebar with projects, threads and usage.</sub></td>
  </tr>
</table>

## Install

1. Install [jcode](https://github.com/1jehuang/jcode) and make sure `jcode` is on your `PATH`
   (or place `jcode.exe` next to `jcode-plus.exe`).
2. Download `jcode-plus-<version>-windows-x64.zip` from the [latest release](../../releases/latest).
3. Unzip anywhere and run `jcode-plus.exe`. It is portable: settings live in `.jcode-plus\` next to the executable.

Requires Windows 10 1809 or newer and a GPU with OpenGL 3.3.

## Build from source

```powershell
git clone <this repository> jcode-plus
cd jcode-plus

# Optimised build with the bundled ConPTY next to the binary (MSVC toolchain)
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Toolchain msvc -Out dist

# or with the GNU toolchain
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Toolchain gnu -Out dist

# Tests
cargo test -p alacritty --bin jcode-plus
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
press it again to stop. Each finished phrase is typed into the prompt without pressing
Enter, so you can review it first (or turn on **Voice Auto-send**).

| Setting | What it does |
| --- | --- |
| Voice Microphone | Cycles through your input devices. The chosen mic becomes the Windows default only while dictating and is restored afterwards. |
| Voice Engine | **Auto** uses Windows online dictation and falls back to the offline recogniser. **Windows only** or **Offline** force one. |
| Voice Language | Recogniser language, or the system language. |
| Voice Pause | How much silence ends a phrase. Raise it if words get cut off. |
| Voice Auto-send | Press Enter for you when you stop. |

If you see *No speech recognized*, the message tells you why: a peak level near 0% means
the selected microphone heard silence, so pick another one in **Settings > Voice
Microphone**. For the most accurate engine, enable **Settings > Privacy & security >
Speech > Online speech recognition** in Windows (the **Windows Speech** row opens it).

## Configuration

| File | Purpose |
| --- | --- |
| `.jcode-plus\studio.toml` | Theme, layout, zoom, shortcuts, voice settings |
| `.jcode-plus\workspace.json` | Saved windows, tabs, splits and threads |
| `.jcode-plus\themes\*.jcode-theme.toml` | Your custom themes |
| `.jcode-plus\jcode+.toml` | Regular [Alacritty configuration](https://alacritty.org/config-alacritty.html) (fonts, colours, bindings) |

The `.jcode-plus` folder sits next to `jcode-plus.exe`. When running from a source checkout
it is created in the repository root.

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
