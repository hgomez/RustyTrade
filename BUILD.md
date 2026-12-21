# Building and releasing RustyTrade

Everything you need to build the app locally and cut a GitHub release.

## Prerequisites

- Rust stable (edition 2024). The CI pins toolchain `1.100` (see
  `.github/workflows/ci.yml`); any recent stable works.
- Linux: `libxkbcommon-devel` and `libwayland-devel` (Fedora: `sudo dnf install
  libxkbcommon-devel wayland-devel`; Debian/Ubuntu: `apt-get install
  libxkbcommon-dev libwayland-dev`). A Vulkan driver (e.g. `mesa-vulkan-drivers`)
  for GPU rendering at runtime; headless `--snap` runs need neither a display nor
  XKB.
- The first build compiles the Rune framework from the pinned git revision (see
  the `Rune pin` section of the README) and takes a few minutes.

## Build

```sh
cargo build            # debug build, includes Rune's headless CLI
cargo build --release  # optimized build (LTO), binary at target/release/rustytrade
cargo run              # build and run the watchlist
```

Headless verification (no display needed):

```sh
cargo run -- --snap target/rustytrade.png --tree target/rustytrade.tree
```

## Docker

The [`Dockerfile`](Dockerfile) is a two-stage build on a digest-pinned
`debian:13-slim` base: the build stage installs the same toolchain as the
release workflow (Rust 1.100 via checksum-verified `rustup-init`), the runtime
stage ships the binary with exactly the Wayland/X11 libraries winit dlopen()s.

Build locally (host architecture only, ~5 minutes):

```sh
docker build -t rustytrade:local .
docker run --rm --entrypoint /lib64/ld-linux-x86-64.so.2 rustytrade:local \
  --list /usr/bin/rustytrade   # linkage smoke test
```

Both `linux/amd64` and `linux/arm64` are built and published by
[`.github/workflows/docker.yml`](.github/workflows/docker.yml) on pushes to
`main` (tag `edge`) and on `vX.Y.Z` tags (tags `X.Y.Z` + `latest`): each
architecture builds on a native runner (no QEMU) and is pushed to GHCR as a
staging tag (`build-amd64`/`build-arm64`), then the `publish` job merges the
two digests into the final multi-arch manifest with
`docker buildx imagetools create`. To build both architectures locally you
would need `docker buildx` with QEMU binfmt — but the emulated Rust/LTO build
takes an hour or more, so prefer the workflow. To backfill an image for a
tag whose release predates the workflow (no re-tag, no release re-run),
dispatch the workflow from the Actions tab (or `gh workflow run docker.yml
--field version=X.Y.Z`) with the version input; the build refuses to run if
`src/`/`Cargo.toml`/`Cargo.lock` differ from the `vX.Y.Z` tag.

Bumping the pinned base: re-pin both `FROM` lines to the new digest of the
`debian:13-slim` manifest list (`skopeo inspect --raw
docker://debian:13-slim | sha256sum`). The rustup-init checksums must stay in
sync with the `build-linux` job of the release workflow — bump the Dockerfile
and `.github/workflows/release.yml` together.

## Pre-release checklist

Run the full verification before tagging:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --snap target/rustytrade.png --tree target/rustytrade.tree
```

Also verify the pinned `rustup-init` SHA-256 checksums still match what
static.rust-lang.org serves — the binary moves with every rustup release, and
a stale pin fails the Docker build and the release `build-linux` job at the
`sha256sum -c` step (this bit the v0.2.6 release; 1.29.4 shipped fresh
binaries):

```sh
for triple in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
  var="RUSTUP_INIT_SHA256_${triple^^}"; var=${var//-/_}
  pinned=$(grep -oP "(?<=${var}=)[0-9a-f]{64}" Dockerfile)
  actual=$(curl --proto '=https' --tlsv1.2 -fsSL \
    "https://static.rust-lang.org/rustup/dist/${triple}/rustup-init" \
    | sha256sum | cut -d' ' -f1)
  if [ "$pinned" = "$actual" ]; then echo "ok   $triple"
  else echo "MISMATCH $triple: pinned $pinned, actual $actual"; fi
done
```

On a mismatch, refresh both checksums (Dockerfile `ARG`s and the
`build-linux` env of `.github/workflows/release.yml`, together per the
D-025 sync invariant) in the same release PR.

## Release process

Releases are cut from `main` by pushing a `vX.Y.Z` tag. The
[`.github/workflows/release.yml`](.github/workflows/release.yml) workflow then
builds the release binary for all six supported targets on native runners
(Linux x86_64/aarch64 inside a `debian:12` container, Windows x86_64/aarch64,
macOS aarch64, plus macOS x86_64 cross-compiled from a macOS arm64 host) and
publishes every archive and its SHA-256 checksum on the automatically created
GitHub Release. The Linux job also packages the binaries as `.deb`
(Debian 12/13, Ubuntu 24.04/26.04) and `.rpm` (Fedora, RHEL 10+,
openSUSE Tumbleweed / Leap 15.6+) archives.
Versioning is `MAJOR.MINOR.PATCH`, tagged `vX.Y.Z` to match the `version`
field in `Cargo.toml`.

1. **Update the version** in `Cargo.toml` and refresh `Cargo.lock`:

   ```sh
   cargo check
   ```

2. **Update the docs** with anything that changed since the last release
   (README features/commands, `docs/DECISIONS.md`, `AGENTS.md`), per the repo's
   documentation-upkeep rule.

3. **Run the pre-release checklist** above — including the `rustup-init`
   checksum verification: a stale pin is only caught at build time
   otherwise, which fails the Docker and `build-linux` jobs mid-release.

4. **Commit, merge to `main` and tag** (Conventional Commits; never commit
   directly to `main` without asking — push a branch and merge, or get
   explicit approval):

   ```sh
   git checkout -b release/vX.Y.Z
   git commit -am "chore(release): vX.Y.Z"
   ```

   After the branch lands on `main`:

   ```sh
   git push origin main
   git tag -a vX.Y.Z -m "RustyTrade vX.Y.Z" && git push origin vX.Y.Z
   ```

5. **Let CI build and publish.** Pushing the tag triggers the release
   workflow; when it finishes, the GitHub Release at
   `https://github.com/hgomez/RustyTrade/releases/tag/vX.Y.Z` carries one
   archive per target:

   | Target | Assets |
   | --- | --- |
   | Linux x86_64 | `rustytrade-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz`, `rustytrade_X.Y.Z-1_amd64.deb`, `rustytrade-X.Y.Z-1.x86_64.rpm` |
   | Linux aarch64 | `rustytrade-vX.Y.Z-aarch64-unknown-linux-gnu.tar.gz`, `rustytrade_X.Y.Z-1_arm64.deb`, `rustytrade-X.Y.Z-1.aarch64.rpm` |
   | macOS x86_64 | `rustytrade-vX.Y.Z-x86_64-apple-darwin.tar.gz` |
   | macOS aarch64 | `rustytrade-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
   | Windows x86_64 | `rustytrade-vX.Y.Z-x86_64-pc-windows-msvc.zip` |
   | Windows aarch64 | `rustytrade-vX.Y.Z-aarch64-pc-windows-msvc.zip` |

   Each asset has a sibling `.sha256` file. Verify before distributing:

   ```sh
   sha256sum -c rustytrade-vX.Y.Z-*.sha256
   ```

   The Linux binaries are built inside a `debian:12` container (glibc 2.36
   baseline). The native packages install with the distro's package manager:

   | Family | Distributions | Install |
   | --- | --- | --- |
   | DEB | Debian 12/13, Ubuntu 24.04 LTS, 26.04 LTS | `sudo apt install ./rustytrade_X.Y.Z-1_amd64.deb` |
   | RPM | Fedora, RHEL 10+, openSUSE Tumbleweed / Leap 15.6+ | `sudo dnf install ./rustytrade-X.Y.Z-1.x86_64.rpm` (openSUSE: `sudo zypper install ...`) |

6. **Edit the release notes** if needed
   (`gh release edit vX.Y.Z --notes ...`): `--generate-notes` fills in the
   commit list; add one bullet per user-visible change on top, plus a link to
   the full diff (`https://github.com/hgomez/RustyTrade/compare/vPREV...vX.Y.Z`).

### Manual fallback

If the workflow is unavailable, build and publish by hand from a clean tree at
the tag (Linux shown; repeat on each platform):

```sh
cargo build --release
tar -czf rustytrade-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz -C target/release rustytrade
sha256sum rustytrade-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz > \
  rustytrade-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz.sha256
gh release create vX.Y.Z --generate-notes --title "RustyTrade vX.Y.Z"
gh release upload vX.Y.Z rustytrade-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz*
```

## CI

`.github/workflows/ci.yml` runs on every push to `main` and on pull requests:
format check, build, tests (the `#[ignore]`-marked live network tests are never
run in CI), clippy, and a `cargo audit` security scan. `.github/workflows/
plumber.yml` scores the workflows themselves with
[Plumber](https://getplumber.io) (gated at 90 points). A release is cut by
pushing a `vX.Y.Z` tag once CI is green on `main` (see BUILD.md); the release
workflow then builds all six platform targets and publishes them on the GitHub
Release.
