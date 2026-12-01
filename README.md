# linux-legion

[![AUR](https://img.shields.io/aur/version/linux-legion)](https://aur.archlinux.org/packages/linux-legion)
[![Release](https://img.shields.io/github/v/release/VitaminDB/linux-legion)](https://github.com/VitaminDB/linux-legion/releases)
[![Support via Stripe](https://img.shields.io/badge/support-Stripe-635BFF?logo=stripe&logoColor=white)](https://buy.stripe.com/fZu6oJaecban4FKcvT33W00)
[![Donate via PayPal](https://img.shields.io/badge/donate-PayPal-00457C?logo=paypal&logoColor=white)](https://paypal.me/vitamindbnfkz)

A Linux control center for **Lenovo Legion** laptops — what Lenovo Vantage / Legion Space does on
Windows: power modes, CPU power limits, fans, per-key **Spectrum RGB** lighting, battery charging
modes and hardware switches.

Written in Rust on [syngui](https://github.com/VitaminDB/syngui). Uses the upstream kernel drivers
(`lenovo-wmi-gamezone`, `lenovo-wmi-other`, `ideapad-laptop`) and talks to the RGB controller
directly through `hidraw` — no out-of-tree kernel module, no root at runtime (a small user
service keeps the CPU power limits and fans in line with the selected mode).

<p align="center"><img src="assets/icon/linux-legion-128.png" width="96" alt="icon"></p>

![Home](screenshots/home.png)

<p align="center"><img src="screenshots/lighting.gif" width="900" alt="Live Spectrum lighting map"><br>
<sub>The lighting map is a live frame read back from the keyboard controller (here: rainbow wave + rainbow spiral)</sub></p>

| Spectrum lighting — live map | Effect layers |
|---|---|
| ![Lighting](screenshots/lighting.png) | ![Layers](screenshots/lighting-layers.png) |

| Performance — modes and own profiles | CPU and GPU limits |
|---|---|
| ![Performance](screenshots/performance.png) | ![Power limits](screenshots/performance-limits.png) |

| Battery | Device |
|---|---|
| ![Battery](screenshots/battery.png) | ![Device](screenshots/device.png) |

The interface speaks 14 languages and follows the system language; switch it live from the header.
Screenshots are taken on a real Legion Pro 7 16IAX10H with `linux-legion --screenshot` (see [Usage](#usage)).

## What it does

- **Home** — power mode in one click, live CPU / GPU / memory / battery gauges and fan speeds.
  The NVIDIA GPU is polled only while it is already awake, so the dashboard never wakes the dGPU.
- **Performance** — Quiet / Balanced / Performance / Extreme / Custom (the same as Fn+Q).
  In *Custom*: CPU PL1/PL2 and every other limit the firmware exposes (with a *Maximum* preset),
  and manual fan targets.
  **CPU limits per mode (RAPL)**: on the Legion Pro 7 Gen 10 the BIOS writes 30/30 W into RAPL
  MMIO at boot and never touches it again — on Windows Legion Space applies the per-mode limits,
  on Linux nobody does, so the CPU is stuck at 30 W in every mode. The service writes Lenovo's own
  values (Quiet 55/65, Balanced 90/125, Performance 145/190, Extreme 160/205 W, Custom = the
  firmware limits you set) into both RAPL interfaces and keeps them there.
  **EPP per mode** (optional): `performance` in Performance/Extreme/Custom, `balance_performance`
  in Balanced, `balance_power` in Quiet — overrides tuned / power-profiles-daemon.
  **Own profiles**: clone any mode or profile, give it a name and change what sits on top of the
  firmware mode — CPU PL1/PL2, a **CPU temperature limit** (Intel TCC offset, works in every mode)
  and, for Custom-based profiles, the firmware limits and fan targets. Example: *Extreme* keeps the
  GPU at its full 175 W, while a profile cloned from it adds a 90 °C CPU limit. (In Custom the
  firmware locks the GPU TGP — cTGP + Dynamic Boost, 110 W on the Pro 7 Gen 10 — so the GPU card
  explains that instead of offering a slider that cannot work.)
  The power limits are split into side-by-side **CPU** and **GPU** cards.
  **Software fan curve**: see [Fans](#fans) below.
  **Auto-apply**: the firmware forgets the Custom values after a reboot (fan targets also after
  sleep); the service restores them at login, whenever Custom mode is switched on (Fn+Q) and after
  resume.
- **Lighting (Spectrum)** — six hardware profiles (Fn+Space), brightness, the LEGION lid logo,
  and a layer editor: select keys and case zones on a live map (colours are read back from the
  controller ~10 times a second) and assign any of 12 effects with speed, direction and colours.
  Profiles are stored in the keyboard itself.
- **Battery** — charging mode (Standard / Rapid charge / Conservation ≈80 %), charge and health.
- **Device** — Fn Lock, camera kill switch, always-on USB charging, system information.
- **Tray** — the window can hide to the system tray on close (switch in the left panel);
  `linux-legion --hidden` starts straight into the tray.
- **14 languages** — English, Русский, Українська, Қазақша, Deutsch, Français, Español, Italiano,
  Português (Brasil), Polski, Türkçe, 简体中文, 日本語, 한국어. The language follows the system
  (`LANG`) and can be switched live from the window header; the choice is remembered.

## Supported hardware

Developed and tested on **Legion Pro 7 16IAX10H** (83F5, Intel Core Ultra 9 275HX,
RTX 5090 Laptop, Spectrum controller ITE `048d:c197`), Arch Linux, kernel 7.0.

Other Legion models with the same kernel interfaces and a Spectrum controller (`048d:c1xx` /
`048d:c9xx`, feature report `0x07` of 960 bytes) should work; every page adapts to what the
firmware reports. `linux-legion --simulate` shows the whole UI without the hardware.

## Install

### Arch Linux (AUR)

```bash
yay -S linux-legion        # build from the release source (or paru -S linux-legion)
yay -S linux-legion-bin    # prebuilt release archive
yay -S linux-legion-git    # latest master
```

The package installs `/usr/bin/linux-legion`, a menu entry, icons and the udev rule.

### From source

```bash
git clone https://github.com/VitaminDB/linux-legion
cd linux-legion
cargo build --release
sudo install -Dm644 packaging/70-linux-legion.rules /etc/udev/rules.d/70-linux-legion.rules
sudo udevadm control --reload-rules && sudo udevadm trigger
./target/release/linux-legion
```

Or build an Arch package with [syngui-cli](https://github.com/VitaminDB/syngui/tree/master/syngui-cli)
(the package is described in `syngui-release.toml`):

```bash
syngui package -w -f arch --install    # makepkg + pacman -U
```

The udev rule gives the logged-in user access to the RGB controller (`uaccess`) and makes the
sysfs knobs (power mode, power limits, fan targets, RAPL, EPP, CPU TCC offset, battery mode, Fn Lock…) writable
for the `wheel` group.

## Usage

```bash
linux-legion                 # control the laptop
linux-legion --apply         # apply saved Custom-mode limits and fans once
linux-legion --daemon        # the auto-apply service (linux-legion-autoapply.service)
linux-legion --simulate      # demo mode with a simulated Legion Pro 7
linux-legion --page 2        # open a page (0 home … 4 device)
linux-legion --screenshot out.png  # render the window to a PNG without showing it
#   --scale 1.33  --size 1360x1000  --scroll-to lighting-layers
#   --frames 60 --interval 100 --screenshot 'f{n}.png'   # frame series (the GIF above)
LEGION_LANG=de linux-legion  # interface language (overrides the choice in the header)
LEGION_TRACE=1 linux-legion  # print every RGB packet to stderr
```

## The service

Everything the service does is configured in `~/.config/linux-legion/custom.conf` (the toggles
on the Performance page edit it); the toggle *Service* runs
`systemctl --user enable --now linux-legion-autoapply.service`.

```text
tunable.ppt_pl1_spl=95       # Custom mode: firmware limits, applied with "Apply"
fan.1=3000                   # Custom mode: fan target, 0 = automatic
fan.curve=1                  # software fan curve (see Fans)
cpu.rapl=1                   # per-mode CPU limits in RAPL (default on)
cpu.epp=0                    # per-mode EPP (default off)
rapl.performance=150/190     # your own PL1/PL2 for a mode (quiet, balanced, performance, extreme)
```

`linux-legion --apply` applies everything once; `--daemon` is what the unit runs. The service
re-checks the limits every 5 s (writes only when something differs), the fans every 2 s.

## Fans

The kernel's `fanN_target` (0 = auto) talks to the EC command that Legion Space uses for its
per-fan RPM sliders. On the Legion Pro 7 Gen 10 EC (83F5 / Q7CN) that command is **one-way**: once
a manual RPM has been written, the EC never goes back to its own curve — not after writing 0
(that stops the fan until the thermal floor kicks in), not after a mode switch, the fan table,
the full-speed flag, suspend or a warm reboot. Only an EC reset helps: shut down, unplug the
charger, hold the power button for 30 s (or the pin-hole reset), boot.

So *Software fan curve* exists: when it is on, the service drives all fans by CPU / GPU
temperature (fan 1 — CPU, fan 2 — GPU, fan 4 — the hotter of the two) with a curve scaled by the
mode (Quiet ×0.7 … Extreme ×1.35); in Custom mode the targets you set are kept as they are, except
above 95 °C where they are raised to the curve. Speeds rise immediately and fall only after three
consecutive lower readings, so they do not hunt. It turns on automatically the first time you
apply a manual fan target.

## Kernel interfaces

| Feature | Interface |
|---|---|
| Power mode | `/sys/class/platform-profile/*/profile` (`lenovo-wmi-gamezone`) |
| Power limits | `/sys/class/firmware-attributes/lenovo-wmi-other-0/attributes/*/current_value` — accepted only in *custom* mode, otherwise `EBUSY` |
| Fans | hwmon `lenovo_wmi_other`: `fanN_input`, `fanN_target` (0 = auto on paper; see [Fans](#fans)) |
| CPU limits | powercap `intel-rapl:0` and `intel-rapl-mmio:0`, `constraint_{0,1}_power_limit_uw` |
| EPP | cpufreq `policy*/energy_performance_preference` |
| Battery mode | `/sys/class/power_supply/BAT0/charge_types` (`Fast` / `Standard` / `Long_Life`) |
| Switches | `ideapad_acpi`: `fn_lock`, `camera_power`, `usb_charging` |

## Spectrum protocol

For anyone porting this elsewhere. The command set matches the one Lenovo Legion Toolkit
reverse-engineered for earlier generations; the Gen 10 findings below were made on real hardware.

- One **feature report `0x07`, 960 bytes**. Request `[07] [op] [C0] [03] [params…]` via
  `HIDIOCSFEATURE`, the answer is read with `HIDIOCGFEATURE` as `[07] [op] [len] [00] [data…]`.
- `HIDIOCGFEATURE` without a pending answer returns the **current frame**: `[07] [03] …` followed by
  `(u16 zone, r, g, b)` records — colours already scaled by brightness.
- Operations: `D1` compatibility, `C4`/`C5` zone matrix (22 × 9 on the Pro 7, plus the lid logo
  `0x5DD`), `CA`/`C8` get/set profile, `CD`/`CE` brightness 0–9, `A5`/`A6` logo, `CC`/`CB`
  get/set profile layers, `C9` factory profile.
- Layer record: `[n] 06 01 [type] 02 [speed] 03 [rotation] 04 [direction] 05 [colour mode] 06 00
  [#colours] [rgb…] [#zones] [u16 zone…]`. Full encoder/decoder with tests:
  [`src/spectrum/protocol.rs`](src/spectrum/protocol.rs).
- **Gen 10 quirks** (`048d:c197`):
  - the answer takes up to ~50 ms; reading too early returns the *previous* answer and drops the
    pending one, so the request has to be re-sent;
  - an unread answer stays in the buffer until the next read — even across processes — so the
    buffer is flushed before every request;
  - **reading a profile's layers (`CC`) makes that profile active**;
  - the length byte of `CB` is echoed back on read; the firmware's own profiles use `C0`.
- Case zones on the Pro 7 16IAX10H: rear vents `0x3E9–0x3FA` (18), sides `0x1F5/0x1F6/0x1FD/0x1FE`,
  front light bar `0x1F7–0x1FC`, lid logo `0x5DD`. The second ITE device (`048d:c193`, "Lenovo
  Lighting") speaks a different protocol and is not used yet.

## Project layout

```text
src/hw/         sysfs: power modes and limits, fans, battery, switches, sensors, demo sysfs tree
src/spectrum/   RGB protocol, hidraw transport, simulator, physical keyboard layout
src/worker.rs   background thread: polling and hardware commands
src/ui/         the window: home, performance, lighting, battery, device pages
src/autoapply.rs  the service: Custom-mode auto-apply, per-mode RAPL/EPP, software fan curve
src/i18n.rs     interface language; translations in i18n/<lang>.lang
packaging/      udev rule, systemd user unit, .desktop entry, PKGBUILD
```

UI strings are written in Russian and wrapped in syngui's `t!("…")`; the catalogs `i18n/*.lang`
map each source string to its translation (`"Батарея" = "Battery"`). After changing strings run
`syngui/scripts/i18n-extract.py i18n/<lang>.lang src` for each catalog — new strings are added
empty, removed ones dropped; `cargo test` fails while any catalog has untranslated strings.

`cargo test` runs the unit tests (including packets captured from a live keyboard).
`cargo test -- --ignored live_` writes test layers to an inactive profile of the real keyboard,
reads them back and restores the original profile byte for byte.

## How it is tested

Every packet format was captured from and tested on my own Legion laptop. Developed with the
help of [Claude Code](https://claude.com/claude-code).

## Disclaimer

Unofficial project, not affiliated with or endorsed by Lenovo. "Lenovo", "Legion" and "Vantage"
are trademarks of their owners. Power limits and fan targets are applied through the vendor's own
firmware interfaces, but you use this tool at your own risk.

## License

[MIT](LICENSE)
