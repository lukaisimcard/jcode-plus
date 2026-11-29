Scripts
=======

## Flamegraph

Run the release version of Alacritty while recording call stacks. After the
Alacritty process exits, a flamegraph will be generated and it's URI printed
as the only output to STDOUT.

```sh
./create-flamegraph.sh
```

Running this script depends on an installation of `perf`.

## ANSI Color Tests

We include a few scripts for testing the color of text inside a terminal. The
first shows various foreground and background variants. The second enumerates
all the colors of a standard terminal. The third enumerates the 24-bit colors.

```sh
./fg-bg.sh
./colors.sh
./24-bit-colors.sh
```

## Inline images on Windows (jcode+)

The ConPTY shipped with Windows strips APC sequences, so Kitty graphics (inline
images, Mermaid diagrams from jcode) never reach the terminal. The newer ConPTY
from the Windows Terminal project (`conpty.dll` + `OpenConsole.exe`) forwards
them. jcode+ loads `conpty.dll` automatically when it sits next to
`jcode-plus.exe` (or on `PATH`).

```powershell
# Download Microsoft.Windows.Console.ConPTY from NuGet and copy it next to every build.
powershell -ExecutionPolicy Bypass -File scripts\fetch-conpty.ps1
# Or pick destinations explicitly.
powershell -ExecutionPolicy Bypass -File scripts\fetch-conpty.ps1 -Dest C:\path\to\jcode-plus
```

Check the result inside jcode+:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\kitty-image-test.ps1 [-Path image.png]
powershell -ExecutionPolicy Bypass -File scripts\kitty-placeholder-test.ps1
```

The log line `Using conpty.dll for pseudoconsole` confirms the bundled ConPTY is
active.

## Release build (jcode+)

Builds an optimized `jcode-plus.exe` and always bundles the ConPTY next to it, then
verifies all three files are present:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1            # GNU toolchain (default)
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Out dist   # also copy to dist\
```
