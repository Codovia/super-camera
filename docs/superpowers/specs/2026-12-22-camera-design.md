# Camera app: design and plan

Approved in chat on 2026-12-22 ("Build it").

## Intent

A native Ubuntu camera app in Rust that offers the useful features of the macOS
and Windows camera apps, on a 2015-era laptop (i5-6200U, HD 520, no NPU) with a
720p USB webcam. Everything stays on the computer.

**In:** photo, video with sound, 4-photo strip, countdown, screen flash, mirror,
grid; background blur and replacement, auto framing, face brightening, edge
light, colour filters; QR and document scanning; hardware camera controls;
virtual camera for video calls.

**Out:** eye contact (needs an NPU-class model), Desk View (needs an ultra-wide
lens), hand-gesture reactions (too heavy here).

**Failure would be:** laggy preview, unplayable recordings, or a camera light
that stays on after closing.

## Approaches considered

1. **Frames through Rust (picked).** GStreamer captures, one Rust worker applies
   effects, and the same finished frame goes to preview, photo, recorder and
   virtual camera. One effects path, testable without a camera. Costs CPU.
2. GStreamer GL shader graph. Faster pixels, but masks and face boxes have to be
   fed into shaders and it is hard to test.
3. Web app shell. Quickest UI, heaviest on this processor. Rejected.

## Structure

| File | Responsibility |
|---|---|
| `src/main.rs` | start-up |
| `src/ui.rs` | window, buttons, countdown, flash, edge light |
| `src/camera.rs` | find capture devices, capture pipeline, worker thread |
| `src/controls.rs` | V4L2 hardware controls |
| `src/vision.rs` | person mask and face detection (ONNX Runtime) |
| `src/effects.rs` | blur, background, light, framing, filters |
| `src/scan.rs` | QR decode, document edges and straightening |
| `src/output.rs` | photos, strip, recorder, virtual camera |

## Decisions

- Capture MJPEG 1280x720 at 30 fps, falling back to what the camera has.
- Mirror affects the preview only, so saved text and scans read correctly.
- Models run on small frames; if they cannot keep up, the last result is reused.
- Photos go to `Pictures/Camera`, videos to `Videos/Camera`.
- The virtual camera needs the `v4l2loopback` module; the app gives the one
  command to run and never asks for a password itself.

## Build order

1. Measure model speed on this machine.
2. Capture, preview, photo, video, controls.
3. Effects.
4. Scanning.
5. Virtual camera.
6. Real-camera test, desktop launcher.

## Review focus

- Camera unplugged or in use by another app: say so, do not hang or crash.
- Closing the window mid-recording: the file must still play.
- Nobody in the frame: framing returns to the full view.
- No microphone: video still records.
- Two photos in the same second: neither is overwritten.
