<div align="center">

<img src="assets/the-box.svg" width="96" alt="">

# The Box

**Xbox Cloud Gaming and Remote Play for Linux, with 30 FPS games shown at 60.**

A native app written in Rust with GTK4 and GStreamer. No browser inside.

[Extra smoothness](#30-fps-in-60-on-your-screen) · [Install](#install) · [Shortcuts](#shortcuts) · [Contributing](CONTRIBUTING.md)

![Home with Grand Theft Auto VI selected](docs/assets/home.jpg)

</div>

## 30 FPS in, 60 on your screen

Many console games run at 30 FPS, or wander between 30 and 60. The Box follows what moved between two pictures and draws the missing one on your graphics card, so the game reaches your screen at a steady 60. It works with cloud games and with your own console, and there is nothing to set up.

![A crash in Grand Theft Auto V in slow motion, at 30 FPS on the left and with extra smoothness on the right](docs/assets/smoothness.gif)

*In slow motion. Left: the 30 FPS that arrive. Right: what The Box shows.*

### Grand Theft Auto VI

GTA VI is the game this was tuned with. Over Remote Play, on a small PC with an Intel Core i3-N300 and its integrated graphics, the app's own log shows:

| | Pictures per second |
| --- | --- |
| New pictures from the game | 25 to 29 |
| Pictures on the screen | **60** |
| Time to draw each missing one | about 8 ms |

Fast turns of the camera, headlights at night and the text boxes of the game each have their own handling, because those are the places where drawn pictures tend to flicker.

### Good to know

- Turn it on or off with `F10` while you play, or in **Settings → Picture → Extra smoothness**. It is on by default
- It adds between 20 and 45 ms of delay, as a picture has to wait for the one drawn before it. In a competitive game you may prefer it off
- Games already at 60, still pictures and changes of scene go through untouched
- Something very fast, such as two cars crossing close to you, can look slightly off for one picture
- Other programs that load the graphics card or the processor leave less room for it. If it cannot keep up, it rests for a few seconds and the game goes on as it came
- It needs OpenGL ES 3.1 and video decoded by the graphics card. It has been tested on Intel graphics; on AMD it should work but nobody has confirmed it yet

![Statistics during a game, with the FPS going from 30 to 60](docs/assets/stats.jpg)

## What else it does

- **Cloud and consoles in one place.** Your Game Pass and owned games, and the consoles of your account, including turning them on
- **Made for the controller.** Every screen can be used from the sofa, with vibration in games
- **Light on the PC.** Video is decoded by the graphics card and stays there until it reaches the screen
- **Voice chat** with echo and noise removal, and a fix for Bluetooth headphones that sound dull in call mode
- **Keyboard for the game's text boxes**, so you can type or dictate instead of picking letters one by one
- **Regions measured for real**, to choose the closest one for cloud games
- **English, Spanish and Brazilian Portuguese**

| Library | Settings |
| --- | --- |
| ![Library with the covers of the games](docs/assets/library.jpg) | ![Picture settings, with extra smoothness on](docs/assets/settings.jpg) |

## Install

You need a 64-bit Linux with Wayland, GTK 4.16 or newer and GStreamer 1.24 or newer. It is developed on [Omarchy](https://omarchy.org) (Arch Linux).

1. Install what it uses to play and to build:

   ```bash
   sudo pacman -S --needed base-devel git rust gtk4 libnice gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire gst-plugin-va gst-libav
   ```

   Leave `rust` out if you already use rustup. Intel graphics also need `intel-media-driver`, and AMD ones `mesa`.

2. Build it and install it for your user:

   ```bash
   git clone https://github.com/soyangelromero/the-box.git
   cd the-box
   bash build.sh
   tar -xzf ../the-box-linux-x86_64.tar.gz -C /tmp
   sh /tmp/the-box/install.sh
   ```

3. Open **The Box** from the menu and sign in with your Microsoft account.

The installer ends by checking decoding, sound and controllers. Run `the-box --check` to see it again.

To play from the cloud you need a [subscription or a game that allows it](https://www.xbox.com/play). For Remote Play, turn on the remote features in the settings of the console.

## Shortcuts

| Keys | What they do |
| --- | --- |
| `F10` | Extra smoothness on or off |
| `Ctrl + Shift + S` | Statistics: ping, delay, FPS, bitrate, losses and more |
| `Ctrl + Shift + M` | Microphone on or off (it can be changed) |
| `F9` | Settings |
| `F11` | Fullscreen |
| `Ctrl + F` | Search the library |
| `Page Up` / `Page Down` | Previous or next page of the library |
| `Esc` | Go back. During a game, twice to leave |

With a controller: `A` selects, `B` goes back, `LB` and `RB` change section, `Y` searches, `X` reloads, `LT` and `RT` turn the page, **Menu** opens the settings and **View** the full screen. During a game, hold **View** and **Menu** for a second to reach the bar at the top. With the mouse, touch the top edge.

## Your data

Everything stays on your computer, and signing out deletes the session and what you played last.

| Where | What |
| --- | --- |
| `~/.local/share/the-box/config.json` | Settings |
| `~/.local/share/the-box/native-tokens.json` | Your session, readable only by your user. **Never share it** |
| `~/.cache/the-box/` | Covers and logs. `smooth.log` tells what extra smoothness did in the last game |

## If something goes wrong

| What you see | What to try |
| --- | --- |
| The game does not go up to 60 | Turn on the statistics: FPS should show two numbers, such as `30 → 60`. Then look at `~/.cache/the-box/smooth.log` |
| Something flickers | Press `F10`. If it still flickers, it comes from the game or the video. If it stops, [tell us](https://github.com/soyangelromero/the-box/issues) which game and where |
| No picture, or it stutters | Run `the-box --check` and look at `Decoder`. It should start with `va` |
| No consoles | Check that it is the same account and that remote features are on |
| Headphones sound worse with the microphone on | Bluetooth switches them to call mode. Choose another microphone in **Settings → Voice** |

## The earlier Windows version

Until 0.1.4 The Box was a Windows app. It is no longer developed, but [its downloads](https://github.com/soyangelromero/the-box/releases/tag/v0.1.4) and its code, under the [`v0.1.4`](https://github.com/soyangelromero/the-box/tree/v0.1.4) tag, are still there.

## Credits

Text uses [Selawik](https://github.com/microsoft/Selawik) (SIL Open Font License) and the icons are [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) (MIT). The Grand Theft Auto V clip comes from the [Xiph.org test media](https://media.xiph.org/video/derf/).

[MIT license](LICENSE) © 2026 The Box contributors. This is an unofficial project: Microsoft, Xbox and Rockstar Games do not sponsor or support it, and the games shown belong to their owners.
