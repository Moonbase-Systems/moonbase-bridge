Windows x64 package of MoonBase Bridge. Extract the whole zip to a permanent folder, then read
`README.txt` in it.

## Check the download

The zip is not signed, so Windows may warn about it. The `.sha256` file shows whether the download is
damaged. It does not show who made it. Compare the hash in PowerShell:

```powershell
Get-FileHash .\moonbase-bridge-<version>-windows-x64.zip -Algorithm SHA256
```

The line must equal the content of the `.zip.sha256` file next to it.

## FFmpeg

The package contains `ffmpeg.exe`, FFmpeg n8.1.4, a static GPL build by BtbN made with
`--enable-gpl --enable-version3`. It is licensed under the GNU General Public License version 3
(`licenses/FFmpeg-LICENSE.txt`). It is a separate program that Bridge starts, and it is not
modified. Its source, and the build scripts and patches with which the libraries in it were built:

- https://github.com/FFmpeg/FFmpeg/tree/b591b1fc0f69af869a2462963b96ef8aeeb456b6
- https://github.com/BtbN/FFmpeg-Builds/tree/451e14d68f79cb7aa7916ff7f50961fc306ffb1f

`THIRD-PARTY-NOTICES.txt` in the package names the pinned zip and the licenses of everything else
in the program.
