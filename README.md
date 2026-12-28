# Deezer Radio for PengVIn

A standalone Linux mod that adds Deezer to the vehicle radio wheel. The wheel draws the album cover in its native image widget and displays the song title and artist. The mod uses the existing Deezer Flatpak session through MPRIS and PipeWire. It does not need Nubston Radio Manager or a separate Deezer login.

## Requirements

- PengVIn with native mod ABI 1.4. Tested with PengVIn 0.3.3 and title build 1.0.2.1 on Linux x86-64. The mod checks the title layout at startup.
- A signed-in, running Deezer Flatpak (`dev.aunetx.deezer`), a session D-Bus, PipeWire and `curl` for artwork.
- For favorites, the Deezer player bar must expose its favorite button through desktop accessibility (AT-SPI). The helper uses system Python 3, PyGObject and the AT-SPI 2 bindings. It uses the button in your existing session and stores no credentials.
- Enable PengVIn’s Radio Volume mod for the Low, Medium and High wheel settings.

## Build and install

Use the Rust toolchain pinned in `rust-toolchain.toml`, a C++20 compiler, pkg-config and development files for D-Bus, PipeWire and libcurl. Both PengVIn SDKs are included.

```sh
cargo test --release --locked
cargo build --release --locked
```

With the title closed, create a `deezer-radio` directory in PengVIn’s mods folder, normally `~/.local/share/PengVIn/mods/`. If you already have a copy, back it up outside the mods folder first. Copy the following files into the directory and enable **Deezer Radio** in PengVIn.

- `target/release/libdeezer_radio.so`
- `mod.toml` and `icon.svg`
- `LICENSE` and `NOTICE`

## Controls

Open the vehicle radio wheel and select Deezer Radio. The mod pauses existing Deezer playback at startup. Selecting the station with the radio on starts playback.

| Input | Action |
| --- | --- |
| X | Previous track |
| B | Next track |
| Tap A | Toggle radio power |
| Hold A for 300 ms | Add or remove the current track from favorites |
| Keyboard | Tap or hold the radio power key shown in the wheel for the same two actions |

Leaving a vehicle with its engine running keeps the radio audible from the vehicle, with directional sound, muffling and distance attenuation.

## Native artwork limitation

This version borrows a 256 × 256 BC7 UI texture (`0x016CF4D3BA5F708D`) while available. The original image is a purple speedometer badge. Its other uses are unknown. The mod checks for competing references and stops substituting the cover if it detects a conflict. The cover may briefly be blank when the wheel opens. No original title texture, downloaded covers, music, or title files are included.

## License and credits

The mod is licensed under [GPL-3.0-or-later](LICENSE). See [NOTICE](NOTICE) for the Nubston Radio Manager and Spotify Radio contributions and the licenses for the bundled SDKs. This project is unaffiliated with Deezer.
