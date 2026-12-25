Packages of Moonbase Bridge for Windows x64 and for Linux x64 and arm64.

Windows:

- `moonbase-bridge-<version>-windows-x64-setup.exe`: the installer, recommended. It installs for
  the current user in `%LOCALAPPDATA%\Programs\Moonbase Bridge`, needs no administrator rights,
  and adds Start menu shortcuts (optionally a desktop shortcut and starting with Windows).
- `moonbase-bridge-<version>-windows-x64.zip`: the portable option. Extract the whole zip to a
  permanent folder, then read `README.txt` in it.

Linux (glibc 2.39 or newer: Ubuntu 24.04, Fedora 40, Debian 13, current Arch; PipeWire and
Vulkan):

- `moonbase-bridge-<version>-linux-x64.tar.gz` and `-linux-arm64.tar.gz`: unpack and run
  `./install.sh`, without sudo. It installs into `~/.local` and `--uninstall` removes it again.
- FFmpeg is not in the package. Install `ffmpeg` 6.0 or newer from your system. On Fedora take it
  from RPM Fusion: Fedora's `ffmpeg-free` cannot encode with libx264.

## New in the next version

- Tray icon: Bridge now shows an icon next to the clock with a menu (state, open Studio, logs,
  start with Windows, restart, quit). In Windows 11 it may sit under the `^` arrow; drag it to the
  taskbar.
- "Stop stream" and "Stop recording" in the menu, at any time, even when Studio is reloading.
- Updates: Bridge checks GitHub once a day, and an installed copy updates with one click (never
  during a stream or recording). Zip copies get a link to the release page. The check shows GitHub
  your IP address and the Bridge version; turn it off with `--no-update-check`.
- The update is not signed; its checksum comes from the same release.

## Check the download

Neither file is signed, so Windows (SmartScreen) and the browser may warn about it. The `.sha256`
files show whether a download is damaged. They do not show who made it. Compare the hash of
each file in PowerShell:

```powershell
Get-FileHash .\moonbase-bridge-<version>-windows-x64-setup.exe -Algorithm SHA256
Get-FileHash .\moonbase-bridge-<version>-windows-x64.zip -Algorithm SHA256
```

Each hash must equal the one in the `.sha256` file next to the download (`-setup.exe.sha256`
and `.zip.sha256`).

On Linux, in the folder with the two files:

```bash
sha256sum -c moonbase-bridge-<version>-linux-x64.tar.gz.sha256
```

## FFmpeg

Each Windows package contains `ffmpeg.exe`, FFmpeg n8.1.4, a static GPL build by BtbN made with
`--enable-gpl --enable-version3`. It is licensed under the GNU General Public License version 3
(`licenses/FFmpeg-LICENSE.txt`). It is a separate program that Bridge starts, and it is not
modified. Its source, and the build scripts and patches with which the libraries in it were built:

- https://github.com/FFmpeg/FFmpeg/tree/b591b1fc0f69af869a2462963b96ef8aeeb456b6
- https://github.com/BtbN/FFmpeg-Builds/tree/451e14d68f79cb7aa7916ff7f50961fc306ffb1f

`THIRD-PARTY-NOTICES.txt` in the package names the pinned zip and the licenses of everything else
in the program.
