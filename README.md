# Super Camera

A camera app for Ubuntu with the useful features of the macOS and Windows camera apps: background blur, auto framing,
document scanning, webcam controls and a virtual camera for video calls. It is a native app written in Rust with GTK 4,
libadwaita and GStreamer.

All the effects run on your computer. No picture or video is ever uploaded.

![The Super Camera window: a live picture with the shutter below it and the settings on the right](docs/screenshot.png)

## Features

| | |
|---|---|
| **Capture** | Photos, a sheet of four photos, video with sound, countdown, screen flash, mirror view, grid |
| **Effects** | Blurred background, your own picture as background, auto framing that follows your face, face brightening, screen light, colour filters |
| **Scan** | Reads QR codes; finds a sheet of paper, cuts it out and straightens it |
| **Webcam controls** | Brightness, exposure, white balance, sharpness and whatever else your webcam offers |
| **Video calls** | Appears as a camera in Zoom, Meet or Teams, with your effects applied |

Photos and scans are saved in `Pictures/Camera`, videos in `Videos/Camera`.

## Requirements

- Ubuntu 26.04 on a 64-bit Intel or AMD computer
- A webcam

No graphics card is needed. On a 2015 laptop (Intel i5-6200U), 720p video stays at about 30 frames a second with
background blur, face brightening, auto framing and a colour filter all switched on.

## Install

1. Install the build tools and libraries:

   ```bash
   sudo apt install build-essential pkg-config cargo libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav libonnxruntime1.23
   ```

2. In the project folder, build the app and add it to your app menu:

   ```bash
   ./install.sh
   ```

3. Open **Super Camera** from the app menu.

It installs for your user only, so step 2 needs no administrator rights. To remove the app:

```bash
rm ~/.local/bin/super-camera ~/.local/share/applications/io.github.supercamera.SuperCamera.desktop ~/.local/share/icons/hicolor/scalable/apps/io.github.supercamera.SuperCamera.svg
```

## Use it in video calls

1. Switch on Ubuntu's virtual camera. This is needed once after each restart:

   ```bash
   sudo modprobe v4l2loopback exclusive_caps=1 card_label="Super Camera"
   ```

2. In Super Camera, turn on **Use in video calls**.
3. In your call, choose **Super Camera** as the camera.

## Keyboard shortcuts

| Key | Action |
|---|---|
| `F11` | Full screen |
| `Ctrl+W` or `Ctrl+Q` | Close |

## Troubleshooting

- **The camera would not start:** another app is probably using it. Close that app and try again.
- **Video is choppy in a dark room:** turn off **Exposure, Dynamic Framerate** under Camera, if your webcam has it. The
  picture gets darker but moves smoothly.
- **Smart effects are unavailable:** check that `libonnxruntime1.23` is installed.

## How it works

GStreamer reads the webcam and hands each frame to one Rust worker, which applies the effects. The same finished frame
then goes to the preview, photos, the video recorder and the virtual camera, so they always match.

| File | What it does |
|---|---|
| `src/ui.rs` | Window, buttons, countdown, flash |
| `src/camera.rs` | Capture and the per-frame worker |
| `src/vision.rs` | Finds people and faces with ONNX Runtime |
| `src/effects.rs` | Blur, backgrounds, light, framing, filters |
| `src/scan.rs` | QR codes and document straightening |
| `src/controls.rs` | Webcam hardware settings |
| `src/output.rs` | Photos, video recorder, virtual camera |

The reasons behind these choices are in the [design notes](docs/superpowers/specs/2026-12-22-camera-design.md).

## Development

Run the tests:

```bash
cargo test --release
```

Two more tests need hardware: `real_camera` needs a webcam, and `virtual_camera` needs the virtual camera switched on.
Neither saves pictures of you.

```bash
cargo test --release real_camera -- --ignored --nocapture
```

Run the app without a webcam, using a test picture:

```bash
SUPER_CAMERA_SOURCE="videotestsrc is-live=true ! video/x-raw,width=1280,height=720,framerate=30/1" cargo run --release
```

## AI models

Both models are included in `models/`, together with their licences.

| File | Purpose | Source | Licence |
|---|---|---|---|
| `selfie_segmentation_landscape.onnx` | Finds the person | [Google MediaPipe, ONNX version by onnx-community](https://huggingface.co/onnx-community/mediapipe_selfie_segmentation_landscape) | [Apache-2.0](models/LICENSE-selfie-segmentation) |
| `face_detection_yunet_2023mar.onnx` | Finds faces | [YuNet from OpenCV Zoo](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) | [MIT](models/LICENSE-yunet) |

## Licence

Super Camera is released under the [MIT licence](LICENSE). The AI models keep their own licences, listed above.
