# canaveral-console

Canaveral Console, the native desktop application, written in Rust with
GPUI. It reaches the API only through the Rust SDK and is its own Cargo
workspace. It is early: there is no release yet, and it has not been
accepted in a real window, against a real installation or with a screen
reader. macOS comes first, then Linux.

It shares sign-ins with the [command line tool](../cli/README.md) and reads the
same `CANAVERAL_CORE_API`, `CANAVERAL_CORE_CA_CERT`, `CANAVERAL_CORE_PROFILE`
and `CANAVERAL_CORE_SESSION_FILE` variables.

## Install on a Mac

The Console needs a Mac with Apple silicon and macOS 15 or later. There is no
release yet. Once there is:

1. Open [the releases](https://github.com/canaveralorg/canaveral/releases) and
   download the zip of the newest one that is named Canaveral Console and
   *stable*.
2. Open the zip and move Canaveral Console to the Applications folder. The
   Console cannot update itself from another place that macOS runs it from.
3. Open it. macOS asks once whether to open an app from the internet.

It looks for a newer build once a day and shows it at the end of the Connection
screen. It installs one only when you choose **Install and restart**, and keeps
the version you have when the new one is changed, not signed by Canaveral, older
or does not start. **Updates** on the same screen chooses between stable,
nightly and dev builds. An update keeps your sign-ins and settings.

To remove it, quit it and move it to the Trash. That removes everything of its
own. The sign-ins stay, because the command line tool uses them too: remove the
profiles on the Connection screen first if you want them gone.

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

### Build it for a browser

`canaverald` carries the same Console as a page and serves it, as
[its guide](../daemon/README.md#console-in-a-browser) explains. This builds the
page, and a daemon with it:

```sh
rustup target add wasm32-unknown-unknown
cargo install --locked wasm-bindgen-cli --version 0.2.130   # as in Cargo.lock
page=$(mktemp -d)/console-web
node ../../../tools/release/console-web.mjs build --output "$page"
cd ../../.. && CANAVERAL_CONSOLE_WEB="$page" cargo build --locked -p canaverald
node tools/release/console-web.mjs check --daemon target/debug/canaverald --browser "$(command -v google-chrome)"
```

In a browser, the Console has no simulator screens, opens no private apps on
this machine and keeps no list of installations: those need the desktop
application. The browser keeps the screen you were on and changes you have not
applied until you sign out or another person signs in. A session that ends by
itself leaves them for your next sign-in. The theme, the text size and the ID
of the last account stay after you sign out.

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
