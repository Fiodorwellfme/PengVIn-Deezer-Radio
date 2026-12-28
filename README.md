# Deezer Radio for PengVIn

A standalone Linux mod that adds Deezer to the vehicle radio wheel. The wheel draws the album cover in its native image widget and displays the song title and artist. It works with your existing Deezer session and runs independently of Nubston Radio Manager.

## Requirements

Use a Linux x86-64 desktop with a working PengVIn setup for title **1.0.2.1**. The mod needs a host with **native textures and mod ABI 1.11**. An older host will refuse the package. Both mod SDKs are bundled here.

Playback uses the signed-in [Deezer Flatpak](https://flathub.org/apps/dev.aunetx.deezer), the desktop D-Bus session for MPRIS controls and PipeWire for audio. Album covers use `curl` through PengVIn’s network-enabled program helper. Favorites use the desktop AT-SPI bus and the signed-in player bar. You do not need a developer account, Python packages, OAuth tokens or a system-wide accessibility change.

## Install on Fedora

### 1. Install the desktop and build dependencies

Run these commands from your normal desktop session. On other distributions, install the equivalent packages for a C++20 compiler, pkg-config, D-Bus, PipeWire and libcurl development files. The Rust version is pinned in `rust-toolchain.toml`.

```sh
sudo dnf install git gcc gcc-c++ pkgconf-pkg-config dbus-devel pipewire-devel \
    libcurl-devel curl flatpak pipewire wireplumber at-spi2-core glslang
if ! command -v rustup >/dev/null; then
    sudo dnf install rustup
    rustup-init --profile minimal --default-toolchain none
    . "$HOME/.cargo/env"
fi
pkg-config --modversion dbus-1 libpipewire-0.3 libcurl
```

If you just installed your desktop audio services, sign out and back in before continuing.

### 2. Install Deezer and sign in

If `flatpak info dev.aunetx.deezer` already finds your installation, open it and sign in. Otherwise, add [Flathub](https://flatpak.org/setup/Fedora) for your user and install the community desktop client.

```sh
flatpak remote-add --user --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub dev.aunetx.deezer
flatpak run dev.aunetx.deezer
```

Play a track once to verify your account and audio, then pause it. Run PengVIn as the same desktop user.

### 3. Use a PengVIn build with native textures

Skip this step if your launcher already includes the [native texture API](https://git.pengvin.dev/pengvin/pengvin/pulls/2086). To try the tested version alongside an existing installation, build the host in a separate directory. Follow the [PengVIn setup guide](https://git.pengvin.dev/pengvin/pengvin/src/branch/main/README.md) for hardware and graphics prerequisites.

```sh
git clone --branch mod-native-textures --single-branch https://git.pengvin.dev/Fiodorwellfme/pengvin.git pengvin-native-textures
cd pengvin-native-textures
git switch --detach fe9c3c684ba304a173ee92191be36546dac0d3d2
cargo build --locked --profile quick -p pengvin
cd ..
```

### 4. Build and install the mod

From the same parent directory, clone the mod using a GitHub account with access to this repository. If you already have this checkout, start in its root and skip the first two commands.

```sh
git clone https://github.com/Fiodorwellfme/PengVIn-Deezer-Radio.git
cd PengVIn-Deezer-Radio
cargo test --release --locked
cargo build --release --locked
```

Close the title first. If you have an older `deezer-radio` folder, move it outside the mods directory as a backup. The commands below use the default mods path. If you selected another folder under **Launcher → Mods**, set `mods` to that path instead.

```sh
mods="${XDG_DATA_HOME:-$HOME/.local/share}/PengVIn/mods"
dest="$mods/deezer-radio"
mkdir -p "$mods" &&
    mkdir "$dest" &&
    install -m 755 target/release/libdeezer_radio.so "$dest/" &&
    install -m 644 mod.toml icon.svg LICENSE NOTICE "$dest/"
```

Open the compatible launcher. If you built it in step 3 and followed the directory layout above, run `../pengvin-native-textures/target/quick/pengvin gui` from the mod checkout. Select your title directory and complete graphics setup if prompted.

In **Mods**, enable **Deezer Radio**. For the Low, Medium and High wheel settings, also enable the bundled **Radio Volume** mod. Start the title from this launcher, enter a vehicle and select Deezer Radio. Turn the receiver on and skip to a track on another album to check that the artwork changes.

### Troubleshooting

- **Incompatible ABI** — Check which launcher started the title. The desktop shortcut may still point to an older release.
- **No audio** — Confirm the Flatpak can play a track, then run `systemctl --user status pipewire wireplumber` from the same desktop session.
- **Only the station logo appears** — Check that the receiver is on, the track has artwork and `curl` is available. The mod keeps the logo if a cover download fails.
- **Favorites do nothing** — Check that the signed-in desktop player shows the current track. The mod skips the action if it cannot verify the track and favorite button through AT-SPI.

## Controls

The favorites control recognizes the player bar in all 36 tested Deezer locales.

At startup the mod pauses existing playback or opens the installed Deezer Flatpak. If the running player is missing from a working accessibility bus, the mod requests a graceful quit through MPRIS and relaunches Deezer once with app-specific accessibility flags. It leaves an accessible player running and never force-closes the app. Selecting Deezer Radio with the vehicle radio on starts playback.

PipeWire supplies stereo audio to the game's radio mixer at 48 kHz. The mod adds 2 dB at the stereo input to match the typical loudness of built-in music stations with Deezer at 100%. The game applies its own vehicle effects and audio settings. Radio Volume controls Low, Medium and High through the same receiver as the built-in stations. Deezer’s normalization preference stays unchanged.

The mixer hook targets title 1.0.2.1. It uses the slot assigned to Deezer for the current mix, without loading a built-in track or opening a separate playback device. If the mixer layout cannot be verified, the mod does not write to it.

| Input | Action |
| --- | --- |
| X | Previous track |
| B | Next track |
| Tap A | Toggle radio power |
| Hold A for 300 ms | Add or remove the current track from favorites |
| Keyboard | Tap or hold the radio power key shown in the wheel for the same two actions |

The hold prompt keeps its last wording during track changes until Deezer confirms the current track’s favorite status. It starts with Add if no status has been confirmed. A hold started on one track cannot change the next track’s favorites.

Leaving a vehicle with its engine running keeps the radio audible from the vehicle, with directional sound, muffling and distance attenuation.

## Native artwork

The mod registers a private 256 × 256 native image before the wheel opens. The station display record supplies the same image key for the logo and cover. The game reads the song and artist from its vehicle radio queries and renders them on separate lines. The game also supplies the localized OFF label. The host releases it when the mod closes. No title textures, downloaded covers, music, or title files are included.

## License and credits

The mod is licensed under [GPL-3.0-or-later](LICENSE). See [NOTICE](NOTICE) for the Nubston Radio Manager and Spotify Radio contributions and the licenses for the bundled SDKs. This project is unaffiliated with Deezer.
