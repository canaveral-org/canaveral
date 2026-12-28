# canaveral-console

Canaveral Console, the native desktop application, written in Rust with
GPUI. It reaches the API only through the Rust SDK and is its own Cargo
workspace. It is early: there is no release or installer, and it has not been
accepted in a real window, against a real installation or with a screen
reader. macOS comes first, then Linux.

It shares sign-ins with the [command line tool](../cli/README.md) and reads the
same `CANAVERAL_CORE_API`, `CANAVERAL_CORE_CA_CERT`, `CANAVERAL_CORE_PROFILE`
and `CANAVERAL_CORE_SESSION_FILE` variables.

## Build, run and test

Run these in `src/apps/console`. `rustup` installs the pinned toolchain the
first time.

```sh
cargo run                                          # opens a window
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                                # opens no window
cargo deny check
```

On Ubuntu 24.04, install what GPUI links, a font and a software graphics
driver first:

```sh
sudo apt-get install libfontconfig-dev libxcb1-dev libxkbcommon-x11-dev \
  fonts-dejavu-core mesa-vulkan-drivers
```

There, this builds a package for the machine's own Ubuntu release and
architecture. Installing a later one replaces it and keeps the sign-ins, which
are in the home folder:

```sh
out=$(mktemp -d)/deb
node ../../../tools/release/console-deb.mjs build --output "$out"
sudo apt install "$out"/canaveral-console_*.deb
```

On Linux the menus are at the top of the window, and F10 leads to them.

Tests run GPUI without a display, use a fake API and touch neither the network
nor your session. They do not show how the window looks.

### See a screen without a display

`examples/snapshot` draws the real shell to a PNG file and opens no window:

```sh
cargo run --example snapshot -- cluster.png --route cluster --appearance dark
cargo run --example snapshot -- focus.png --size 900x600 --scale 2 --keys tab,down
cargo run --example snapshot -- account.png --route account --session signed-in
```

The default is the connection screen, light, 1280 by 800. `--session` is
`signed-out` (default), `signed-in`, `connecting`, `expired` or `unreachable`,
all with invented data, or `saved` for the installation and session that the
Console itself would use. `--click NAME`, `--type TEXT` and `--keys` act on the
screen in the order given, so a dialog can be drawn too:

```sh
cargo run --example snapshot -- new.png --session saved --route projects \
  --click "New project" --type "Example Shop"
```

`--type @FILE` types what a file holds. Do not draw a dialog that shows a
secret, and do not commit the images. Linux needs a Vulkan driver, and the
software one of `mesa-vulkan-drivers` is enough.
