# Releasing Bridge

How a release is made today. Releases are built **locally in WSL** and uploaded with `gh`. The workflow [`release.yaml`](../.github/workflows/release.yaml) starts on a `v*` tag but has never finished: it stops in Preflight because the repository variable `STUDIO_ORIGIN` is not set. A red `Release` run on a tag is therefore expected.

A release has the Windows x64 files and, since 0.4.0, the Linux package for x64.

## Releases so far

Unsigned. 0.1.0 to 0.3.0 are from 21 December 2026 and have Windows x64 files only.

| Version | Contract | `main` | Records |
| --- | --- | --- | --- |
| 0.1.0 | 1.14 | bec3f55 | zip only |
| 0.1.1 | 1.14 | c3bc982 (PR #13) | first installer, [stage-11-installer.md](./stage-11-installer.md) |
| 0.2.0 | 1.17 | 0d17880 (PR #14) | director, [stage-11-installer.md](./stage-11-installer.md) |
| 0.3.0 | 1.17 | 05d147f (PR #15) | tray and updates, [stage-11-tray.md](./stage-11-tray.md) |
| 0.4.0 | 1.26 | 95dc2f2 (PR #35) | 28 December 2026: element effects, hotkeys, scene preview, live mixer; the first Linux package (x64, no arm64) |
| 0.5.0 | 1.27 | see `git log main` | director plugins: Bridge has no director of its own any more, [stage-12-director-plugins.md](./stage-12-director-plugins.md) |

What 0.4.0 taught: `just test-win` runs on the GPU of the computer and found a corner that hardware draws differently from lavapipe, so run it before every release. A new advisory can fail `Dependencies` on the pull request although `just deny` passed the day before. `Web pages (linux)` can time out on the download of the engine; rerun it.

## What you need once

```bash
sudo apt install clang lld llvm                          # ring compiles C
sudo apt-get install -y nsis=3.09-4ubuntu1 7zip          # the installer; other NSIS versions are refused
sudo apt-get install -y libpipewire-0.3-dev libclang-dev pkg-config   # the Linux package
cargo install --locked cargo-about --version 0.9.3 --features cli
```

**The FFmpeg zip.** The `justfile` pins `ffmpeg-n8.1.4-win64-gpl-8.1.zip` of the BtbN build `autobuild-2026-12-03-12-48` with its SHA-256. BtbN keeps only the last 14 daily builds and one build a month, so the pinned address answers 404. Point the recipe at an archived copy; the hash is still checked:

```bash
export FFMPEG_WIN_URL=file:///path/to/ffmpeg-n8.1.4-win64-gpl-8.1.zip
```

The recipe deletes only its own download after it unpacks. Keep the archived copy: without it nobody can build this package again. The other way out is to pin a newer build, but the sound and picture measurements were made with this one.

## Steps

1. **Version.** On a branch `chore/release-X.Y.Z` from `dev`, change `version` under `[workspace.package]` in `Cargo.toml`, then run `cargo metadata --format-version 1 > /dev/null`, which updates only our crates in `Cargo.lock` (not `cargo update`). Leave `bridgeVersion` in `crates/bridge-contract/tests/examples/health.json`: it is an example. Merge into `dev`.

2. **Checks** on the merged `dev`:

   ```bash
   just schema && git diff --exit-code schema
   just lint && just test && just deny
   node tools/notices.mjs --check-full
   just build-win && just test-win
   cargo check --target aarch64-unknown-linux-gnu        # optional: arm64 is built by CI only on main
   cargo xwin check --target aarch64-pc-windows-msvc     # optional
   ```

   Then `just av-check-win` with the RTMP server running, when the picture, the sound or a source changed.

3. **One commit for `main`.** `main` has a linear history and takes only a rebase merge, and `dev` has merge commits. So the release branch is one commit on top of `main` with exactly the tree of `dev`:

   ```bash
   git fetch origin
   C=$(git commit-tree "origin/dev^{tree}" -p origin/main -F message.txt)
   git branch release/X.Y.Z "$C"
   git diff --exit-code origin/dev release/X.Y.Z   # must be empty
   ```

   The message follows Conventional Commits and ends with "The steps are on dev at <sha>." Open a pull request to `main`, wait for CI, then `gh pr merge --rebase`.

4. **Build and check the files** from the tree of `main`:

   ```bash
   URL=https://app.moonbasestudio.pl
   just package-win $URL && just installer-win $URL && just smoke-win $URL && just installer-check-win $URL
   ```

   The address is compiled into the exe as the allowed `Origin`: exact, without a trailing slash. The files land in `target/package/`.

   The Linux package for x64, in the same WSL (Ubuntu 24.04, so glibc 2.39):

   ```bash
   just package-linux $URL && just smoke-linux $URL
   ```

   arm64 cannot be cross-built here (PipeWire). Build it on an arm64 machine with Ubuntu 24.04 with the same two commands, or take the `package-linux-arm64` artifact of a `Release` run. The run needs `STUDIO_ORIGIN` for that; without it there is no arm64 package.

5. **Draft and publish.** Write the notes from [`packaging/release-notes.md`](../packaging/release-notes.md): what is new, the files, how to check the hash, the FFmpeg section with the two source commits, the licence. The template's section about the next version must be rewritten for each release.

   ```bash
   gh release create vX.Y.Z --draft --target <main sha> --title "Moonbase Bridge X.Y.Z" --notes-file notes.md \
     target/package/moonbase-bridge-X.Y.Z-windows-x64-setup.exe{,.sha256} \
     target/package/moonbase-bridge-X.Y.Z-windows-x64.zip{,.sha256} \
     target/package/moonbase-bridge-X.Y.Z-linux-{x64,arm64}.tar.gz{,.sha256}
   ```

   The owner publishes it: `gh release edit vX.Y.Z --draft=false`. That creates the tag.

6. **After publishing**, download all the files again, run `sha256sum -c` on them, and check that `releases/latest` returns the new tag. Write the sizes, hashes and what was not checked into the stage document.

## Rules that other programs rely on

- **Names.** The tag is `vX.Y.Z` and the files are `moonbase-bridge-X.Y.Z-windows-x64-setup.exe` and the same name with `.sha256`. The updater in the tray (since 0.3.0) and the "Download Bridge" button in Studio read them from `releases/latest`. With another name nobody gets the update. Studio links to Linux by the names `moonbase-bridge-X.Y.Z-linux-x64.tar.gz` and `-linux-arm64.tar.gz`. A release without them leaves those links empty.
- **Every published release reaches users.** Since 0.3.0 an installed Bridge offers the newest release (not a draft, not a pre-release) within about a day.
- **Bridge first, then Studio.** Merging Studio to `main` deploys the site. Publish the Bridge that the new Studio needs before that. Studio writes project format 5; Bridge 0.1.x reads only format 4, so Studio asks to update and does not stream. A new Bridge works with an older Studio, because it reads both.
- **Studio cannot be rolled back freely.** A Studio that knows only format 4 does not open projects that were saved as format 5.

## When something fails

- `just fetch-ffmpeg-win` answers 404: `FFMPEG_WIN_URL` is not set.
- "Test (windows)" on the pull request fails in `browser_guard_tests`: a WebView2 timeout or a locked folder on GitHub's machine. It happened once for 0.2.0 and once for 0.3.0, and one rerun of the failed job was enough.
- `program_preview_sends_two_jpegs_and_releases_the_renderer` fails: the computer is loaded. Run it alone.
- GitHub answers 500 on the merge: try again. Do not push to `main` directly.

## The Linux package

`just package-linux URL` builds the program of this computer's architecture, packs it and checks the result with [`tools/check-package-linux.mjs`](../tools/check-package-linux.mjs): the files and their modes, the architecture, the shared libraries (a new one fails the check), the newest glibc symbol (at most 2.39), the origins, the notices. Without an origin it makes a `-dev` package. `just smoke-linux URL` installs it into a temporary HOME, starts it, upgrades and removes it; it needs no desktop and does not touch your own HOME or systemd. What the package does on a computer is in its `README.txt` and in [`packaging/linux/install.sh`](../packaging/linux/install.sh); the reasons are in ADR-021.

The package for x64 has a second program, `moonbase-bridge-browser`, which shows web pages. Its engine is not in the package and not needed for the build ([ADR-022](./decisions.md)); its licence texts come with the download. Before a release look for a newer engine and follow "Changing the engine" in [stage-10-browser.md](./stage-10-browser.md#on-linux).

Not tried yet: Fedora, Arch and Debian, a real arm64 machine, a real systemd user session, and a desktop (menu entry, icon, tray).

## Decided: no code signing

A paid certificate for the exe and the installer is out of scope (owner, 26 December 2026). SmartScreen keeps warning, and a `.sha256` file shows damage but not who made the file ([ADR-017](./decisions.md)).

## Open decisions of the owner

- **Making `release.yaml` work:** set `STUDIO_ORIGIN` and host the FFmpeg zip under `FFMPEG_WIN_URL`, or pin a newer FFmpeg.
- **FFmpeg sources (GPL).** The notes link to FFmpeg and to the BtbN scripts at fixed commits. An own archive of the sources would not depend on others.
- **Microsoft runtime.** The releases were linked with the CRT that cargo-xwin downloads. Whether the terms allow giving that away was not checked.
- H.264 and AAC patents were not assessed. VirusTotal, the final icon, and packages for `windows-arm64` are also open.
- **Not checked by anybody yet:** the published installer on a clean Windows, SmartScreen on the downloaded file, and a real update from one published version to the next.
