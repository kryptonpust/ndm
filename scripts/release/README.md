# Releasing NDM (Linux, run locally)

Nothing here pushes, uploads or contacts a server. Run on the build host (where development packages are missing, set
`RUST_FONTCONFIG_DLOPEN=1 LIBRARY_PATH=$HOME/ndm-s1-libs` first; no sudo is needed anywhere).
Design and the pre-release checklist: [`docs/updater.md`](../../docs/updater.md).

| Step | Command | Result |
|---|---|---|
| Icons (only when the logo changes) | `scripts/release/make-icons.sh` | `packaging/icons/*` (committed) |
| Licence texts (when dependencies change) | `scripts/release/notices.py` | `packaging/licences.txt`, `apps/android/app/src/main/assets/licences.txt` (committed; the build checks the first) |
| Build + package | `scripts/release/build.sh --runtime RUNTIME` | `dist/ndm-desktop_<v>_amd64.deb`, `dist/NDM-<v>-<arch>.AppImage`, `dist/SHA256SUMS` |
| Test the packages | `scripts/release/test-linux.sh` | `.deb` unpacked into a throwaway root, AppImage run with `--appimage-extract-and-run`, app + daemon started under a private Xvfb |
| Sign the feed | `scripts/release/feed.sh --key KEYFILE --version V --base-url URL --notes-url URL` | `dist/stable.json` (hybrid-signed, verified before it is kept) |
| Flatpak sources | `scripts/release/flatpak-sources.sh flatpak-cargo-generator.py` | `packaging/flatpak/cargo-sources.json` |

## Tools

- `cargo install cargo-packager --locked --version 0.11.8` (MIT/Apache-2.0, from crates.io). Used for the `.deb`
  (and, on the right hosts, NSIS/MSI/DMG). `CARGO_PACKAGER=/path/to/cargo-packager` points the script at it.
- `mksquashfs` (squashfs-tools, distro package), `dpkg-deb`, `desktop-file-validate`, `appstreamcli` for the tests.
- The AppImage runtime: **the one third-party binary in the AppImage.** Download
  `runtime-x86_64` from the *tagged* release `20251108` of <https://github.com/AppImage/type2-runtime>
  (MIT), compare with the pinned digest (`packaging/appimage-runtime.sha256`; GitHub also lists it as
  `sha256:2fca8b44...c260d`) and pass it with `--runtime`. `appimage.sh` refuses any other file. Use another
  runtime release only after vetting it and changing the pin in a reviewed commit. For `aarch64` build on
  an aarch64 host with that architecture's runtime and its own pin.

## The update key

`cargo run -p ndm-release -- keygen --out update-key.json` on an **offline** machine. It writes the private
seeds (mode 0600) and prints the public half as the Rust constant for `UPDATE_KEYS` in
`crates/ndm-update/src/lib.rs`. This key signs only the update feed; it is not the publisher root key.
Never commit it, never put it on a CI runner or the build host. `feed.sh` takes its path as an argument.
With `UPDATE_KEYS` empty, a build has updates switched off and never contacts the feed server.

## Windows and macOS (not buildable on Linux)

On a Windows host: `cargo build --profile dist -p ndm-desktop -p ndm-cli`, then
`cargo-packager --formats nsis,wix --config Packager.toml` with the Authenticode certificate configured
(`[windows]` in `Packager.toml`, or `signCommand`). On a Mac: same with `--formats dmg`, with the Apple
Developer ID certificate and notarisation credentials in the environment (see `Packager.toml`). On an Intel
Mac run `codesign --force -s - target/dist/ndm target/dist/ndm-desktop` before the packager. Copy the
installers to `dist/` on the Linux host and run `feed.sh`: it picks up `*-setup.exe` and `*.dmg`.
