<div align="center">

<img src="assets/the-box.svg" width="96" alt="The Box logo">

# The Box: Xbox Cloud Gaming and Remote Play on Linux, at 60 FPS

**Play your Xbox games on Linux. If a game runs at 30 FPS, The Box shows it at 60.**

[![Download](https://img.shields.io/github/v/release/soyangelromero/the-box?label=download&color=107c10)](https://github.com/soyangelromero/the-box/releases/latest)
[![CI](https://github.com/soyangelromero/the-box/actions/workflows/ci.yml/badge.svg)](https://github.com/soyangelromero/the-box/actions/workflows/ci.yml)
[![MIT license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

**English** · [Español](README.es.md)

[See it at 60 FPS](#from-30-fps-to-60) · [Install](#install) · [Questions](#questions) · [Shortcuts](#shortcuts)

![The Box, an Xbox app for Linux, with Grand Theft Auto VI selected on the home screen](docs/assets/home.jpg)

</div>

The Box is a free app to play Xbox on a Linux PC. You can stream games from the cloud with Xbox Cloud Gaming (xCloud) and Game Pass, or play on your own console from another room with Remote Play. It is a real app, not a web page: open it, pick up the controller and play.

## From 30 FPS to 60

Many console games run at 30 frames per second, and it shows when you turn the camera or drive fast. The Box looks at two frames, works out what moved and draws the one in between. This is often called **frame generation**, and here it is built in: it is on from the start and works with cloud games and with your own console.

![Grand Theft Auto VI on Linux: 30 FPS on the left, 60 FPS with The Box on the right](docs/assets/gta-vi.gif)

*Grand Theft Auto VI from an Xbox, in slow motion. Left: what the console sends. Right: what The Box shows.*

### GTA VI at 60 FPS

Grand Theft Auto VI is the game we tuned this with. These numbers come from a real game over Remote Play, on a small PC with an Intel Core i3-N300 and no dedicated graphics card:

| | Frames per second |
| --- | --- |
| Sent by the console | 25 to 29 |
| Shown on the screen | **60** |

![GTA VI with the statistics of The Box, which show 29 FPS turned into 60](docs/assets/stats.jpg)

It also takes care of what usually flickers with frame generation: fast turns, car headlights at night and the text the game shows on the screen.

### What to expect

- **Turn it on or off with `F10`** at any moment, to compare or to choose what you like best
- **It adds a little delay**, between 20 and 45 ms. You will hardly notice it in a story game. In a competitive shooter you may prefer it off
- **Games already at 60 FPS are left as they are**
- **It is not perfect.** Something very fast and very close can look odd for an instant
- **Close heavy programs while you play.** They share the graphics card with the game

## What you can do

- **Play from the cloud** with Game Pass, or games you own that allow it
- **Play on your own Xbox** from the PC, and turn it on from the app
- **Use only the controller**, from the sofa, also in the menus. Vibration works too
- **Talk to your friends**, with echo and noise removed from your voice
- **Dictate your messages** instead of typing them, and your voice never leaves your PC
- **Type with your keyboard** when a game asks for a name or a message, from the cloud or on your own Xbox
- **See how your connection is doing**: ping, FPS, lost data and more
- **Choose the closest server**, measured from your home
- **Use it in English, Spanish or Brazilian Portuguese**

![Choosing GTA VI in The Box and opening the frame generation settings](docs/assets/tour.gif)

| Your games | Settings |
| --- | --- |
| ![Game Pass library in The Box on Linux](docs/assets/library.jpg) | ![Picture settings with extra smoothness turned on](docs/assets/settings.jpg) |

## Install

The Box works on **Arch Linux**, **Debian 13**, **Ubuntu 26.04** and **Fedora**, and on systems based on them. Open a terminal and follow these two steps.

**1. Install what it needs**

Arch Linux, Omarchy, CachyOS, EndeavourOS, Manjaro:

```bash
sudo pacman -S --needed gtk4 libnice gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire gst-plugin-va gst-libav
```

Debian 13, Ubuntu 26.04:

```bash
sudo apt install curl libgtk-4-1 gstreamer1.0-nice gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav gstreamer1.0-pipewire gstreamer1.0-pulseaudio va-driver-all
```

Fedora (the first line adds [RPM Fusion](https://rpmfusion.org), which has the video decoder):

```bash
sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm
sudo dnf install gtk4 libnice-gstreamer1 gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-plugin-libav libavcodec-freeworld pipewire-gstreamer mesa-va-drivers-freeworld
```

**2. Download and install The Box**

```bash
cd /tmp
curl -L https://github.com/soyangelromero/the-box/releases/latest/download/the-box-linux-x86_64.tar.gz | tar xz
sh the-box/install.sh
```

Now open **The Box** from your apps menu and sign in with your Microsoft account. To update, repeat step 2.

<details>
<summary>Will it work on my Linux? And building it yourself</summary>

It needs a 64-bit PC, Wayland, GTK 4.16 or newer, GStreamer 1.24 or newer and glibc 2.39 or newer. **Ubuntu 24.04 and Linux Mint 22 are too old for it.**

Every version is installed on Arch Linux, Debian 13, Ubuntu 26.04 and Fedora with an automatic check that nothing it needs is missing. Real games have only been played on [Omarchy](https://omarchy.org), which is based on Arch, with Intel graphics. If something fails on yours, [tell us](https://github.com/soyangelromero/the-box/issues).

With Rust, a C compiler and the development packages of GTK 4 and GStreamer installed:

```bash
git clone https://github.com/soyangelromero/the-box.git
cd the-box
bash build.sh
tar -xzf ../the-box-linux-x86_64.tar.gz -C /tmp
sh /tmp/the-box/install.sh
```

</details>

<details>
<summary>Uninstall</summary>

```bash
rm -r ~/.local/share/the-box ~/.cache/the-box
rm ~/.local/bin/the-box ~/.local/share/applications/com.thebox.app.desktop
```

This also deletes your settings and signs you out.

</details>

## Questions

### Can I play Xbox games on Linux?

Yes. The game runs on the servers of Xbox or on your console, and The Box shows it on your PC. That is why you do not need a powerful computer.

### Can I play GTA VI on Linux?

Yes, if you have the game on your Xbox. Connect to the console with Remote Play and The Box shows it at 60 FPS.

### Do I need Game Pass?

To play from the cloud you need a [plan that includes it, or a game that allows it](https://www.xbox.com/play). To play on your own Xbox with Remote Play you do not.

### How do I connect to my Xbox?

On the console, open **Settings → Devices & connections → Remote features** and turn them on. Then sign in to The Box with the same account, and your console will be on the home screen.

### Can I type or dictate in Remote Play?

Yes. Open the keyboard on the Xbox, press `Ctrl + Shift + T` and type or dictate. The text goes to the console through the servers of Xbox, but your voice stays on your PC. A game that draws its own keyboard may not take it.

### Which graphics card do I need?

An integrated one is enough. It has been tested on Intel. AMD should work too, but nobody has confirmed it yet: [tell us](https://github.com/soyangelromero/the-box/issues) if you try it.

### Does it work on Windows?

Not this version. The [old Windows app](https://github.com/soyangelromero/the-box/releases/tag/v0.1.4) can still be downloaded, but it is no longer updated and has no frame generation.

### Is it safe to sign in?

You sign in on the page of Microsoft, so The Box never sees your password. Your session stays on your computer, in a file only your user can read, and signing out deletes it. The code is open for anyone to check.

## Shortcuts

| Keys | What they do |
| --- | --- |
| `F10` | Turn the 60 FPS on or off |
| `Ctrl + Shift + S` | Show statistics |
| `Ctrl + Shift + M` | Microphone on or off |
| `Ctrl + Shift + T` | Type or dictate on your Xbox, in Remote Play |
| `F9` | Settings |
| `F11` | Full screen |
| `Ctrl + F` | Search for a game |
| `Esc` | Go back. During a game, press it twice to leave |

**With a controller:** `A` selects, `B` goes back, `LB` and `RB` change section and `Y` searches. During a game, hold **View** and **Menu** for a second to open the bar at the top.

## If something goes wrong

| What happens | What to try |
| --- | --- |
| The game does not reach 60 FPS | Press `Ctrl + Shift + S`. FPS should show two numbers, such as `30 → 60`. If not, press `F10` |
| Something flickers | Press `F10`. If it stops, [tell us](https://github.com/soyangelromero/the-box/issues) which game it was |
| No picture, or it stutters | Run `~/.local/bin/the-box --check` in a terminal. `Decoder` should start with `va` |
| My console does not appear | Check that it is the same account and that remote features are on |
| Headphones sound worse with the microphone on | It happens with Bluetooth. Choose another microphone in **Settings → Voice** |

## Help the project

If you like The Box, **leave a star ⭐** so more people can find it. You can also [report a problem or suggest an idea](https://github.com/soyangelromero/the-box/issues), or [help with the code](CONTRIBUTING.md). It is written in Rust with GTK4 and GStreamer.

---

[MIT license](LICENSE) · [What changed](CHANGELOG.md) · [Security](SECURITY.md)

The Box is not an official app. Microsoft, Xbox and Rockstar Games do not sponsor or support it, and the games shown belong to their owners. Text uses [Selawik](https://github.com/microsoft/Selawik) (SIL OFL) and the icons are [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) (MIT). Dictation uses [TinyASR](https://github.com/dkaraush/tinyasr) (Apache 2.0).
