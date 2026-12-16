<div align="center">

<img src="docs/icon.png" width="112" alt="The app's icon">

# Sharan Camera

### Tap, and the photo is taken.

A camera app for Sailfish OS.<br>
Part of [Sharan](https://github.com/bdancer/sharan).

<br>

<img src="docs/camera.png" width="880" alt="Video mode, Photo mode and Pro mode with its dial">

<sub>The waterfall is a sample photo from Unsplash, shown in place of the live picture.</sub>

</div>

## What You Can Do

- **Take photos.** The photo is taken when your finger lands on the shutter, and saved in the background. The timer and the flash make it wait a little. Up to 12 megapixels, in 4:3, 16:9 or 1:1, with flash, a timer and a grid. When the storage is full, the shutter says so instead of taking a photo that cannot be saved.
- **Get closer or wider.** Tap .7, 1, 2 or 5, or pinch up to 8×. Below 1 is the ultrawide lens. Double-tap the picture for the front camera.
- **Set focus and brightness.** Tap the place that matters, then drag up or down.
- **Record videos.** 1440p with sound, 30 pictures a second, or 24 in dim light. A light can stay on. In Photo mode, with the timer off, you can also hold the shutter to record and let go to stop. A video ends by itself, and is saved, before the storage is full. If the camera is ended in the middle of a video, by a crash or an empty battery, the video is saved up to that moment when the camera starts the next time.
- **Take control.** Pro mode has ISO, shutter time up to half a second, white balance and focus. Each one can stay on Auto. Tools shows flash, timer, size, grid and More in place of the dial; the flash works while ISO and shutter are on Auto.
- **Use the volume keys.** Either one is a shutter while the camera is in front: a photo, or the start and the end of a video. While you look at your photos they change the volume as always.
- **Read QR codes.** Point at one in Photo mode and its text appears. Web links, phone numbers, email addresses and places get an Open button. A web address that is not protected shows its `http://`.
- **Look at what you took.** Tap the small picture to swipe through your photos and videos, and to share, edit or delete them: the editor is Sharan Gallery's, and an edit shows in both apps. There is Undo for a few seconds after a delete. A deleted photo goes to Recently Deleted, where Sharan Gallery keeps it for 30 days. If you open the camera while the phone is locked, your photos stay closed, also when the camera was still open from before.

Location is off until you turn it on under More. It is saved in photos, not in videos, and only if the phone has found its position within the last two minutes. The shutter sound can be turned off there too.

The screen stays on while you use the camera. After two minutes without a touch the phone may dim it and sleep as usual, unless a video, the timer or a night photo is running.

Buttons and text wear your Sharan theme, on black, and change along with it. Without Sharan the app uses Tokyo Night, a dark blue theme.

## Night Mode

Night mode is in the app and can be chosen like any other mode. It takes 16 photos in about two seconds and makes one with less noise from them. Hold still meanwhile. The flash stays off.

It is new. The test that comes with it uses scenes made by a computer, so don't expect too much from real nights yet.

## Install

Download the package from [sailfish.bnblab.io](https://sailfish.bnblab.io/). [The install page](https://sailfish.bnblab.io/install.html) shows every step, also for getting updates.

In the phone's app grid it is called Sharan Camera, so that you can tell it from the phone's own Camera. On Sharan's home screen it is just Camera.

The app runs in Sailfish OS's sandbox. At the first start the phone asks you to allow the camera, the microphone, your pictures and videos, and your location. It also reads how the phone is held, so that photos and videos are saved the right way up. Everything else on the phone stays closed to it.

Other apps on the phone can ask the camera to get ready or to open: that is how the home screen starts it so fast. No such call takes a photo or hands out a picture.

Tested on the Jolla Phone (2026) with Sailfish OS 5.2 only, so other phones may have problems.

## Not There Yet

- One video quality only. Pro settings are for photos, not for videos.
- No panorama, portrait mode, slow motion or RAW photos.
- Size, Grid, Location and Sound are remembered. Everything else starts fresh when you open the camera.
- English only.

## Build

You need [Rust](https://rustup.rs) with the phone's target, and [uv](https://docs.astral.sh/uv/), which fetches the rest of the tools. The folder of [Sharan](https://github.com/bdancer/sharan) must lie beside this one, as `../sharan`: the photo viewer and the drawing are shared with the [Gallery](https://github.com/bdancer/sharan_gallery).

    rustup target add aarch64-unknown-linux-gnu
    uv run ../sharan/shared/check.py build --release

To install your own build, copy three files to the phone, and make the first one executable. Both files from `install` expect the program at exactly this place:

| From | To |
|---|---|
| `target/aarch64-unknown-linux-gnu/release/camera` | `/home/defaultuser/camera/camera` |
| `install/camera.desktop` | `/home/defaultuser/.local/share/applications/camera.desktop` |
| `install/local.Camera.service` | `/home/defaultuser/.local/share/dbus-1/services/local.Camera.service` |

Only the package runs in the sandbox, your own build doesn't. On Sharan's home screen the app then takes the place of the original Camera.

The switches for tests and pictures, listed at the top of `src/main.rs`, are only in a build with `--features tests`. The package is made without them.

It is an independent project, not made or supported by the maker of Sailfish OS.

Sharan Camera is under the [MIT License](LICENSE). The font is Inter, under the [SIL Open Font License](https://github.com/bdancer/sharan/blob/main/shared/ui/assets/LICENSE-Inter.txt). The icons are from Tabler, under the [MIT License](https://github.com/bdancer/sharan/blob/main/shared/ui/assets/LICENSE-Tabler.txt).
