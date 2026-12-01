<p align="center">
  <img src="extra/logo/jcode-plus-256.png" width="112" alt="jcode+ logo">
</p>

<h1 align="center">jcode+</h1>

<p align="center">
  <b>The desktop workspace for the <a href="https://github.com/1jehuang/jcode">jcode</a> coding agent.</b><br>
  Run several agents side by side in tabs and split panes, with inline diagrams, live usage limits and voice prompting, all drawn on the GPU.
</p>

<p align="center">
  <a href="../../releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/lukaisimcard/jcode-plus?style=flat-square&label=release&color=8b5cf6"></a>
  <a href="../../releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/lukaisimcard/jcode-plus/total?style=flat-square&color=black"></a>
  <a href="../../actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/lukaisimcard/jcode-plus/ci.yml?branch=main&style=flat-square&label=CI"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-black?style=flat-square">
  <a href="#license"><img alt="License" src="https://img.shields.io/badge/license-Apache--2.0-black?style=flat-square"></a>
</p>

<p align="center">
  <a href="https://lukaisimcard.github.io/jcode-plus/"><b>Website</b></a> ·
  <a href="../../releases/latest"><b>Download</b></a> ·
  <a href="#whats-new-in-105">What's new</a> ·
  <a href="#features">Features</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#install">Install</a> ·
  <a href="#keyboard-shortcuts">Shortcuts</a> ·
  <a href="#release-history">Release history</a>
</p>

<p align="center">
  <img src="docs/screenshots/hero.png" alt="jcode+ running two jcode agents side by side: a codebase tour with an inline Mermaid diagram on the left and a code change with its diff on the right, with the projects, threads and usage sidebar" width="100%">
</p>

jcode+ puts jcode in a native desktop app. You get tabs, split panes, a sidebar for projects
and threads, model and effort pickers, inline images, voice prompting and a theme studio, all
rendered by Alacritty's OpenGL renderer. Every pane is a real terminal running the real `jcode`
binary, so the agent works exactly as it does in your terminal. jcode+ just makes it easier to
run several of them at once.

## What's new in 1.0.5

> [!NOTE]
> **Harness view.** Any jcode pane can switch between the real jcode terminal and a clean,
> native chat view with a composer. Press `Ctrl+Shift+H`, click the view pill in the status
> bar or the button in the pane header. **Settings > jcode View** sets the default.

jcode keeps running in the pane either way, so switching is instant and nothing is lost. The
Harness view reads the session transcript jcode already writes (`~/.jcode/sessions`), shows
your prompts as bubbles, keeps headings, lists and code blocks in replies, and puts each tool
call on one line with its state. Sending from its composer types into the same jcode prompt,
so a message sent mid-turn queues exactly like one typed in the terminal.

1.0.5 also adds opt-in timing logs for bug reports about lag: set `JCODE_PLUS_PERF` to a file
path.

## What's new in 1.0.3

> [!NOTE]
> **Prompt box fix (Windows).** Random text such as `[40;5R`, `]11;rgb:…` or `^[` no longer
> appears in the jcode prompt while an agent is working, and a turn is no longer cancelled by
> a stray Esc.

jcode starts one shared background server, and every command the agent runs (cmd,
PowerShell, git, build tools) runs under it. The first jcode pane used to start that server
on its own console, so those commands shared the pane's terminal. Their terminal queries got
answered into the prompt box, and their console reads could swallow your typing. jcode+ now
starts the server itself on a hidden console before any pane opens. Agent commands stay off
your panes, whatever jcode version you have installed.

> [!TIP]
> If a jcode server was already running before you updated, run `jcode server stop` once (or
> restart your PC). The next server then starts on the hidden console.

1.0.3 also contains everything from the 1.0.x input fixes. Focus changes, fast scrolling and
the mouse wheel no longer type escape-code text into the prompt (1.0.1 and 1.0.2). See the
[release history](#release-history) for the details.

## Why jcode+

| | jcode in a terminal | jcode in jcode+ |
| --- | --- | --- |
| Several agents at once | One per terminal window | Tabs and split panes, tear-off windows, every session listed in the sidebar |
| Sessions | Look up the thread ID by hand | Projects, LLM-summarised threads and recent sessions, one click to resume |
| Usage limits | Run `jcode usage` | Live limits and reset countdowns for every connected account |
| Images and Mermaid diagrams | Only in Kitty-protocol terminals | Rendered inline on every platform, including Windows |
| Knowing when a turn ends | Keep watching the pane | Native notification, unread dot and a jump shortcut |
| Copying code | Select text around gutters and line numbers | Copy any code block or diff raw with one click |
| Prompting | Keyboard | Keyboard, or local Whisper dictation |
| Reading a long turn | Scroll the TUI | Switch to the Harness chat view and back with `Ctrl+Shift+H` |

## Features

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>Workspace</h3>
      <ul>
        <li>Tabs with browser-style dragging: reorder them, tear one off into a new window or drop it onto another window.</li>
        <li>Split panes (<code>Ctrl+Shift+\</code> / <code>Ctrl+Shift+-</code>). Move focus and swap panes with the arrow keys, or pop a pane out to its own window.</li>
        <li>Your whole workspace (windows, tabs, splits and jcode threads) is restored on launch.</li>
        <li>Click a project to focus its open tab or start a fresh session there.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Agent integration</h3>
      <ul>
        <li>Sidebar with <b>Projects</b>, <b>Active</b> sessions from every window, <b>Threads</b> with LLM-summarised titles, <b>Recent</b> and <b>Usage</b>.</li>
        <li>Model and reasoning-effort pickers in the top bar, remembered per profile.</li>
        <li>A composer footer under each pane with <b>Stop</b> and <b>Queue / Send</b>, and the agent's busy state.</li>
        <li><b>Harness view</b>: a T3 Code-style chat view of any jcode pane with its own composer. <code>Ctrl+Shift+H</code> switches back to the terminal.</li>
        <li>Finish notifications, an unread dot and a shortcut to jump to the agent that just finished.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>Rendering</h3>
      <ul>
        <li>Kitty graphics protocol: jcode's inline images and Mermaid diagrams render in place.</li>
        <li>On Windows, a bundled Windows Terminal ConPTY, so images and modern escape sequences get through the console layer.</li>
        <li>Survives GPU resets and driver updates by rebuilding the GL context instead of crashing.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Voice, look and feel</h3>
      <ul>
        <li><code>Ctrl+Alt+D</code> dictates into the focused prompt. Whisper transcribes it locally, so audio never leaves your machine.</li>
        <li>Nine built-in themes and a <b>Theme Studio</b> with live preview, import, export and share codes.</li>
        <li>Separate terminal zoom and UI scale, window opacity, and every shortcut can be rebound.</li>
        <li>Updates install themselves after a SHA-256 check, and your workspace comes back after the restart.</li>
      </ul>
    </td>
  </tr>
</table>

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/settings.png" alt="Settings view listing theme, zoom, layout, workspace and voice options"><br><sub><b>Settings.</b> Every option is in one list. Click or press Enter to cycle through the choices.</sub></td>
    <td width="50%"><img src="docs/screenshots/theme-studio.png" alt="Theme Studio listing the built-in themes with their colour palettes"><br><sub><b>Theme Studio.</b> Nine built-in themes, plus your own themes and share codes.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/screenshots/diff.png" alt="A jcode diff rendered in a pane"><br><sub><b>Diffs and code blocks.</b> Copy any of them raw with one click or <code>Ctrl+Shift+P</code>, without gutters or line numbers.</sub></td>
    <td width="50%" valign="top"><sub><b>Also included</b><br><br>
      Inline images and Mermaid diagrams · tabs that tear off into windows · ACTIVE sessions
      from every window with Stop and Resume · native notifications when an agent you aren't
      watching finishes · live rate limits for every connected account · local Whisper voice
      prompting · rebindable shortcuts · GPU reset recovery · automatic updates.</sub></td>
  </tr>
</table>

## Install

1. Install [jcode](https://github.com/1jehuang/jcode) and make sure `jcode` is on your `PATH`.
2. Download jcode+ for your platform from the [latest release](../../releases/latest).

**Windows** (10 1809 or newer)

| Download | For |
| --- | --- |
| `jcode-plus-<version>-setup-x64.exe` | **Installer.** Installs for your user without admin rights (or for all users), adds Start menu and optional desktop shortcuts, and an uninstaller. Settings live in `%APPDATA%\jcode+`. |
| `jcode-plus-<version>-windows-x64-portable.zip` | **Portable.** Unzip anywhere (a USB stick works) and run `jcode-plus.exe`. Settings stay in `.jcode-plus\` next to the executable. |

The builds aren't signed yet, so SmartScreen may warn you the first time. Choose
**More info > Run anyway**.

**macOS** (11 Big Sur or newer, Apple silicon and Intel)

| Download | For |
| --- | --- |
| `jcode-plus-<version>-macos-universal.dmg` | **Installer.** Open it and drag **jcode+** onto **Applications**. Settings live in `~/.config/jcode+`. |
| `jcode-plus-<version>-macos-universal.zip` | **App only.** Unzip and run `jcode+.app` from anywhere. |

The app isn't notarised, so macOS blocks the first launch. Right-click **jcode+** and choose
**Open**, or run `xattr -dr com.apple.quarantine /Applications/jcode+.app`.

**Linux** (x64 and arm64, X11 or Wayland)

| Download | For |
| --- | --- |
| `jcode-plus_<version>_amd64.deb` / `_arm64.deb` | **Installer** for Debian, Ubuntu and derivatives: `sudo apt install ./jcode-plus_<version>_amd64.deb`. Adds `jcode-plus` to your `PATH` and the app menu. Settings live in `~/.config/jcode+`. |
| `jcode-plus-<version>-linux-x64.tar.gz` / `-linux-arm64.tar.gz` | **Portable.** Extract anywhere and run `./jcode-plus`. Settings stay in `.jcode-plus/` next to the binary. Needs fontconfig, freetype and libxkbcommon from your distribution. |

Every platform needs a GPU with OpenGL 3.3. jcode+ looks for `jcode` on your `PATH`. Apps
started from the Dock or an app launcher don't get your shell's `PATH`, so it also checks
`~/.local/bin`, `~/.cargo/bin`, `~/.jcode/bin`, `/opt/homebrew/bin` and `/usr/local/bin`.

### Updates

From 0.1.2 on, jcode+ updates itself. Shortly after launch, and then every 6 hours, it checks
the latest GitHub release. When there's a newer one, it downloads it in the background and
checks its SHA-256, then shows a **Restart to update** pill in the status bar. Click it to
install right away: jcode+ saves your workspace, installs the update and reopens with the same
tabs and threads. Otherwise the update installs the next time you quit.

This works for the Windows installer and portable zip, the macOS app and the Linux tarball. A
`.deb` install only tells you that a new version is out, and you install the new `.deb`
yourself. **Settings > Automatic Updates** turns the background check off, and
**Check for Updates** checks right away. Downloads and an `update.log` are kept in
`%LOCALAPPDATA%\jcode-plus\updates` (`~/Library/Application Support/jcode-plus/updates` on
macOS, `~/.local/share/jcode-plus/updates` on Linux).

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
| Switch pane: terminal / Harness view | `Ctrl+Shift+H` |
| Copy last code block / pick one | `Ctrl+Alt+Y` / `Ctrl+Shift+P` |
| Copy inline image | `Ctrl+Shift+Y` |
| Jump to the last finished agent | `Ctrl+Alt+J` |
| Terminal zoom | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |

## Voice prompting

Press `Ctrl+Alt+D` (or click **Dictate** in the status bar) in a jcode pane, speak, and press
it again to stop. The text is typed into the prompt without pressing Enter, so you can check it
first (or turn on **Voice Auto-send**).

The default engine is **Whisper (local)**. jcode+ records while you talk and transcribes with
[whisper.cpp](https://github.com/ggml-org/whisper.cpp) (`small.en`) when you stop. That takes
about 3 seconds for 10 seconds of speech on a modern CPU. The engine and model (about 190 MB)
download on first use into `%LOCALAPPDATA%\jcode-plus\whisper`, with progress shown in the
dictation pill. Audio never leaves your machine. Voice prompting is Windows-only for now.

| Setting | What it does |
| --- | --- |
| Voice Microphone | Cycles through your input devices. The chosen mic becomes the Windows default only while dictating and is restored afterwards. |
| Voice Engine | **Whisper (local)**, **Windows online** dictation, or the **Windows offline** recogniser. |
| Voice Language | Language for the Windows engines (Whisper uses English). |
| Voice Pause | Silence that ends a phrase (Windows engines). |
| Voice Auto-send | Press Enter for you when you stop. |

If you see *No speech recognized*, the message says why. A peak level near 0% means the
selected microphone heard silence, so pick another one in **Settings > Voice Microphone**.

## Configuration

| File | Purpose |
| --- | --- |
| `studio.toml` | Theme, layout, zoom, shortcuts, voice settings |
| `workspace.json` | Saved windows, tabs, splits and threads |
| `themes\*.jcode-theme.toml` | Your custom themes |
| `jcode+.toml` | Regular [Alacritty configuration](https://alacritty.org/config-alacritty.html) (fonts, colours, bindings) |

Installed copies keep these in `%APPDATA%\jcode+` on Windows and `~/.config/jcode+` (or
`$XDG_CONFIG_HOME/jcode+`) on macOS and Linux. The portable zip and tarball keep them in
`.jcode-plus` next to the executable. A source checkout keeps them in the repository's
`.jcode-plus\`.

Set `JCODE_PLUS_SHELL_ONLY=1` to open plain shells instead of jcode. Set
`JCODE_PLUS_PERF=<file>` to log frame and pane drawing times (count, average, p95, max) every
two seconds.

## Release history

| Version | Highlights |
| --- | --- |
| **1.0.5** | **Harness view.** A native chat view of any jcode pane with a composer, switchable with the terminal (`Ctrl+Shift+H`, status bar pill, pane header, Settings default). Opt-in `JCODE_PLUS_PERF` timing logs. |
| **1.0.4** | **Per-pane terminal replies (Windows).** `[43;17R` no longer appears in the prompt with several panes open. Soft / Classic look, sidebar HISTORY, a more thorough Stop and smoother wheel scrolling. |
| **1.0.3** | **Prompt box fix (Windows).** Random text from agent commands (`[40;5R`, `]11;rgb:…`) no longer shows up in the jcode prompt, and stray Esc no longer cancels turns. jcode+ starts jcode's shared server on a hidden console. |
| **1.0.2** | **Input fix (Windows).** Switching focus or scrolling quickly no longer types `[I[O`, `[5~` or `[6~` into the prompt or fires a stray Esc. Every key and focus event now reaches jcode intact. |
| **1.0.1** | **Scrolling fix (Windows).** The mouse wheel over jcode no longer types `[B[B[B` or `6~` into the prompt, and always scrolls the transcript instead of stepping through prompt history. |
| **1.0.0** | **ACTIVE sessions in every window.** The sidebar lists the jcode sessions of every jcode+ window, including popped-out ones. Click to jump to one, or Stop / Resume it from anywhere. |
| **0.1.2** | **Automatic updates.** Background checks, SHA-256 verified downloads and a Restart to update pill that brings your workspace back after the restart. |
| **0.1.1** | **macOS and Linux.** Universal `.dmg`, `.deb` and tarballs, plus an ACTIVE section with per-session status and Stop / Resume. |
| **0.1.0** | **First public release.** Tabs, splits, sidebar, inline images, Whisper voice prompting, Theme Studio, installer and portable zip. |

Full notes and downloads for every version are on the [releases page](../../releases).

## Build from source

```powershell
git clone https://github.com/lukaisimcard/jcode-plus.git
cd jcode-plus

# Optimised build with the bundled ConPTY next to the binary (MSVC toolchain)
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Toolchain msvc -Out dist

# or with the GNU toolchain
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Toolchain gnu -Out dist

# Release artifacts: portable zip + installer (needs Inno Setup 6 for the installer)
powershell -ExecutionPolicy Bypass -File scripts\package.ps1 -Version 1.0.5

# Tests
cargo test -p alacritty --bin jcode-plus
```

On macOS or Linux (Linux needs `cmake pkg-config libfreetype6-dev libfontconfig1-dev
libxcb-xfixes0-dev libxkbcommon-dev`, macOS needs the Xcode command line tools):

```sh
cargo build --release -p alacritty --bin jcode-plus   # target/release/jcode-plus

# Release artifacts: .deb + portable tarball on Linux, universal .dmg + app zip on macOS
scripts/package-unix.sh 1.0.5
```

## Contributing

Issues and pull requests are welcome. Please run `cargo test -p alacritty --bin jcode-plus`
before opening a pull request, and see [CONTRIBUTING.md](CONTRIBUTING.md) for the details.
Thanks to everyone who has contributed. The [contributors graph](../../graphs/contributors)
has the full list.

## Credits

jcode+ builds on these projects and their contributors:

- **[Alacritty](https://github.com/alacritty/alacritty)** by Joe Wilm, Christian Duerr and
  [all Alacritty contributors](https://github.com/alacritty/alacritty/graphs/contributors).
  The terminal emulator, the renderer and almost everything below the workspace layer come from Alacritty.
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
- **[T3 Code](https://github.com/pingdotgg/t3code)**, whose clean interface inspired the jcode+ interface.

## License

jcode+ is a fork of Alacritty and is released under the
[Apache License 2.0](LICENSE-APACHE), the same license as Alacritty. Some crates in this
workspace are dual licensed under [MIT](LICENSE-MIT) or Apache-2.0. Bundled third-party
components keep their own licenses, as noted above.

jcode+ is an independent project and is not affiliated with or endorsed by the Alacritty
or jcode maintainers.
