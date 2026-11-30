# Contributing to jcode+

Thanks for helping out. jcode+ is a Windows workspace for the
[jcode](https://github.com/1jehuang/jcode) agent built on top of
[Alacritty](https://github.com/alacritty/alacritty).

## Where things live

| Path | What |
| --- | --- |
| `alacritty/src/workspace/` | Everything jcode+ adds: tabs, splits, sidebar, settings, themes, voice, pickers |
| `alacritty/src/display/`, `alacritty/src/renderer/` | Alacritty's renderer plus inline image and overlay support |
| `alacritty_terminal/` | Terminal core (Kitty graphics, notifications, ConPTY) |
| `scripts/` | Release build and ConPTY fetch scripts |
| `extra/logo/` | App icon sources (`make-icon.ps1` regenerates the `.ico`) |

## Bug reports

Please include your Windows version, GPU, the jcode+ version (title bar or `jcode-plus --version`)
and, for crashes, `%LOCALAPPDATA%\jcode-plus\crash.log`.

## Pull requests

1. Keep changes focused; one feature or fix per pull request.
2. Add tests next to the code you change (most modules have a `#[cfg(test)] mod tests`).
3. Run the checks before pushing:

   ```powershell
   cargo test -p alacritty --bin jcode-plus
   cargo test -p alacritty_terminal
   ```

4. New shortcuts go through the registry in `workspace/keybinds.rs` so they are rebindable and
   show up in the cheat sheet.
5. New settings belong in `StudioProfile` (`workspace/theme.rs`) with `#[serde(default)]`
   behaviour, so older `studio.toml` files keep loading.

Changes to the terminal core that are not jcode specific are often better proposed upstream
to Alacritty first.

## License

By contributing you agree that your contributions are licensed under the Apache License 2.0,
the same license as the rest of the project.
