# HelixScreen Installer

A desktop app that puts [HelixScreen](https://github.com/prestonbrown/helixscreen), a touchscreen interface for Klipper 3D printers, on your printer without a terminal. It runs on Windows, macOS and Linux.

**[Download HelixScreen Installer](https://helixscreen.org/installer/)**

Switch your printer on, open the app on a computer on the same network, and pick your printer. The app finds it, signs in over SSH (with a password or your SSH key), checks it, and walks you through anything that needs a hand at the printer. It can install and update HelixScreen, and on many printers it can also remove it and back up or restore your print history, settings and config. A BigTreeTech K-Touch screen plugs into your computer by USB instead.

## What each printer gets

| Printer | Install | Update | Remove | Back up / restore a backup |
|---------|---------|--------|--------|----------------------------|
| Klipper host on a 64-bit or 32-bit ARM board (not x86) | Yes | Yes | Yes | Yes / Yes |
| QIDI Q2, Max 4, Plus 5 | Yes | Yes | Yes | Yes / Yes |
| Creality K1, K1C, K1 Max already on Simple AF or rooted with Moonraker | Yes | Yes | Yes | Yes / Yes |
| Creality K2, K2 Plus, K2 Pro | No | Yes | No | No / No |
| Flashforge Adventurer 5M, 5M Pro on Forge-X | No | Yes | Yes | Yes / No |
| Elegoo Centauri Carbon on OpenCentauri COSMOS | Yes | Yes | Yes | Yes / Yes |
| Flashforge Adventurer 5X on ZMOD 1.7.5 or newer | Yes | Yes | Switches back to the printer's own screen; HelixScreen stays installed | Yes / Yes |
| Flashforge Creator 5, 5 Pro on Z-Mod 1.7.5 or newer | Yes | Yes | Switches back to Z-Mod's screen; HelixScreen stays installed | Yes / Yes |
| BigTreeTech K-Touch, over USB | Yes | Yes | No | No / No |

The app recognizes these and does not set them up: a K2 on a community firmware image, a Flashforge Adventurer 5X on its original firmware, the Snapmaker U1, QIDI printers with a TJC screen, the Sovol SV08, the Elegoo Neptune 4, a Creator 5 on Reforge and the Anycubic Kobra. It links to the guide that says [what works instead](https://helixscreen.org/guide/easy-installer-unsupported/).

## Opening it the first time

- **macOS** (universal `.dmg`, for Apple silicon and Intel): the app is signed and notarized by Apple. macOS asks once whether to open an app downloaded from the internet; click **Open**. If macOS asks to let the app find devices on your local network, click **Allow**.
- **Windows** (`.exe` or `.msi`): the installers are not code-signed. At "Windows protected your PC", click **More info**, then **Run anyway**.
- **Linux** (`.AppImage`, `.deb` or `.rpm`, each for x86-64 and ARM64): install or run it like any other package of that kind. The [download page](https://helixscreen.org/installer/) has the commands.

The `.dmg`, `.exe` and `.AppImage` copies update themselves. A copy installed from a `.msi`, `.deb` or `.rpm` tells you when a new version is out, and you install it over the old one from the [download page](https://helixscreen.org/installer/).

## What it changes on a printer

It changes:

- It installs or updates HelixScreen, which takes over the printer's screen from the program that was running there.
- It may restart the screen service, Moonraker or the whole printer to finish a step.
- Removing HelixScreen puts another screen back. The app offers a backup first.

It never:

- changes a printer it cannot identify for sure;
- changes a printer that is printing;
- installs an older version of HelixScreen over a newer one;
- installs a firmware mod or Moonraker on your printer;
- saves your password or key passphrase.

## Help

Ask on [Discord](https://discord.gg/RZCT2StKhr) or open an [issue](https://github.com/prestonbrown/helix-installer/issues).

## Development

Building, testing, the printer list and releases are in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## License

[GPL-3.0-or-later](LICENSE).
