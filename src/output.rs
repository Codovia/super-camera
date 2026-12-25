//! Photos, video recording and the virtual camera.

use crate::effects::{Frame, SharedFrame};
use anyhow::{Context, Result, anyhow, bail};
use gst::prelude::*;
use gtk::glib;
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Creates a new dated file, never reusing an existing one.
fn new_file(dir: &Path, ext: &str) -> Result<(PathBuf, File)> {
    std::fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    let stamp = glib::DateTime::now_local()?.format("%Y-%m-%d %H.%M.%S")?;
    for n in 1..1000 {
        let suffix = if n == 1 { String::new() } else { format!(" ({n})") };
        let path = dir.join(format!("{stamp}{suffix}.{ext}"));
        match File::options().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("Cannot write to {}", dir.display())),
        }
    }
    bail!("Too many files in one second")
}

pub fn folder(kind: glib::UserDirectory) -> PathBuf {
    glib::user_special_dir(kind).unwrap_or_else(glib::home_dir).join("Camera")
}

pub fn save_photo(frame: &Frame) -> Result<PathBuf> {
    save_photo_in(&folder(glib::UserDirectory::Pictures), frame)
}

fn save_photo_in(dir: &Path, frame: &Frame) -> Result<PathBuf> {
    let (path, file) = new_file(dir, "jpg")?;
    let rgb: Vec<u8> = frame.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let written = image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(file), 93)
        .encode(&rgb, frame.w as u32, frame.h as u32, image::ExtendedColorType::Rgb8);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(e).context("Could not save the photo");
    }
    Ok(path)
}

/// Joins four photos into a two by two sheet with a white border.
pub fn strip(shots: &[Arc<Frame>]) -> Frame {
    const GAP: usize = 16;
    let (w, h) = (shots[0].w, shots[0].h);
    let (tw, th) = (w * 2 + GAP * 3, h * 2 + GAP * 3);
    let mut data = vec![255; tw * th * 4];
    for (i, shot) in shots.iter().take(4).enumerate() {
        let (x, y) = (GAP + (i % 2) * (w + GAP), GAP + (i / 2) * (h + GAP));
        for (row, src) in shot.data.chunks_exact(shot.w * 4).take(h).enumerate() {
            let at = ((y + row) * tw + x) * 4;
            let n = src.len().min(w * 4);
            data[at..at + n].copy_from_slice(&src[..n]);
        }
    }
    Frame { w: tw, h: th, data }
}

pub fn load_image(path: &Path) -> Result<Frame> {
    let img = image::open(path).context("That picture could not be opened")?.into_rgba8();
    Ok(Frame { w: img.width() as usize, h: img.height() as usize, data: img.into_raw() })
}

/// A running pipeline fed with finished frames.
pub struct Sink {
    pipeline: gst::Pipeline,
    source: gst_app::AppSrc,
    size: (usize, usize),
    pub path: Option<PathBuf>,
}

impl Sink {
    fn start(description: &str, (w, h): (usize, usize), path: Option<PathBuf>) -> Result<Self> {
        let caps = format!("video/x-raw,format=RGBA,width={w},height={h},framerate=30/1");
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=in is-live=true do-timestamp=true format=time max-buffers=4 leaky-type=downstream caps={caps} \
             ! queue max-size-buffers=4 ! videoconvert n-threads=2 ! {description}"
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;
        if let Some(p) = &path {
            pipeline.by_name("file").context("no file sink")?.set_property("location", p);
        }
        let source = pipeline.by_name("in").and_downcast::<gst_app::AppSrc>().context("no source")?;
        let sink = Self { pipeline, source, size: (w, h), path };
        if sink.pipeline.set_state(gst::State::Playing).is_err() {
            let _ = sink.pipeline.set_state(gst::State::Null);
            bail!(sink.error().unwrap_or("Could not start".into()));
        }
        Ok(sink)
    }

    pub fn record(size: (usize, usize)) -> Result<Self> {
        Self::record_in(&folder(glib::UserDirectory::Videos), size, microphone_works())
    }

    fn record_in(dir: &Path, size: (usize, usize), sound: bool) -> Result<Self> {
        let (path, _) = new_file(dir, "mp4")?;
        let encoder = if gst::ElementFactory::find("vah264enc").is_some() {
            "video/x-raw,format=NV12 ! vah264enc bitrate=6000 key-int-max=60"
        } else {
            "video/x-raw,format=I420 ! x264enc speed-preset=ultrafast tune=zerolatency bitrate=6000 key-int-max=60"
        };
        let audio = if sound {
            "autoaudiosrc ! queue ! audioconvert ! audioresample ! avenc_aac ! aacparse ! mux."
        } else {
            ""
        };
        let started = Self::start(
            &format!("{encoder} ! h264parse ! queue ! mp4mux name=mux ! filesink name=file {audio}"),
            size,
            Some(path.clone()),
        );
        if started.is_err() {
            let _ = std::fs::remove_file(path);
        }
        started
    }

    pub fn virtual_camera(device: &str, size: (usize, usize)) -> Result<Self> {
        Self::start(&format!("video/x-raw,format=YUY2 ! v4l2sink device={device} sync=false"), size, None)
    }

    pub fn push(&self, frame: &SharedFrame) {
        // A camera change can alter the size; the encoder cannot, so those frames are skipped.
        if (frame.0.w, frame.0.h) == self.size {
            let _ = self.source.push_buffer(gst::Buffer::from_slice(frame.clone()));
        }
    }

    /// The first problem reported since the last check, in plain words.
    pub fn error(&self) -> Option<String> {
        let message = self.pipeline.bus()?.pop_filtered(&[gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Error(e) => Some(e.error().to_string()),
            _ => None,
        }
    }

    /// Finishes the file properly. Blocks for up to ten seconds.
    pub fn finish(self) -> Result<Option<PathBuf>> {
        self.pipeline.send_event(gst::event::Eos::new());
        let end = self.pipeline.bus().context("no bus")?.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let result = match end.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::Eos(_)) => Ok(self.path.clone()),
            Some(gst::MessageView::Error(e)) => Err(anyhow!("The video may be incomplete: {}", e.error())),
            _ => Err(anyhow!("The video took too long to finish and may be incomplete")),
        };
        let _ = self.pipeline.set_state(gst::State::Null);
        result
    }

    pub fn stop(self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Opens the default microphone briefly, so a missing one does not spoil the recording.
fn microphone_works() -> bool {
    let Ok(p) = gst::parse::launch("autoaudiosrc ! fakesink") else { return false };
    let ok = p.set_state(gst::State::Paused).is_ok() && p.state(gst::ClockTime::from_seconds(2)).0.is_ok();
    let _ = p.set_state(gst::State::Null);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("super-camera-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn photos_in_the_same_second_are_both_kept() {
        let dir = temp("photo");
        let f = Frame { w: 64, h: 32, data: [200, 30, 30, 255].repeat(64 * 32) };
        let (a, b) = (save_photo_in(&dir, &f).unwrap(), save_photo_in(&dir, &f).unwrap());
        assert_ne!(a, b);
        let back = load_image(&a).unwrap();
        assert_eq!((back.w, back.h), (64, 32));
        assert!(back.data[0] > 180 && back.data[1] < 60);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn strip_places_all_four() {
        let shots: Vec<_> = (1..=4u8).map(|v| Arc::new(Frame { w: 10, h: 6, data: [v; 4].repeat(60) })).collect();
        let s = strip(&shots);
        let at = |x: usize, y: usize| s.data[(y * s.w + x) * 4];
        assert_eq!([at(16, 16), at(42, 16), at(16, 38), at(42, 38), at(0, 0)], [1, 2, 3, 4, 255]);
    }

    #[test]
    fn recording_is_a_playable_video() {
        gst::init().unwrap();
        let dir = temp("video");
        let sink = Sink::record_in(&dir, (640, 360), false).unwrap();
        for i in 0..45u8 {
            let data = [i * 5, 80, 120, 255].repeat(640 * 360);
            sink.push(&SharedFrame(Arc::new(Frame { w: 640, h: 360, data })));
            std::thread::sleep(std::time::Duration::from_millis(33));
        }
        let path = sink.finish().unwrap().unwrap();
        let play = gst::parse::launch(&format!(
            "filesrc location=\"{}\" ! decodebin ! fakesink sync=false",
            path.display()
        ))
        .unwrap();
        play.set_state(gst::State::Playing).unwrap();
        let end = play.bus().unwrap().timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let length = play.query_duration::<gst::ClockTime>();
        play.set_state(gst::State::Null).unwrap();
        assert!(matches!(end.unwrap().view(), gst::MessageView::Eos(_)));
        assert!((1000..2500).contains(&length.unwrap().mseconds()), "{length:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Reads the virtual camera back like a video call would. Run with:
    /// cargo test --release virtual_camera -- --ignored
    #[test]
    #[ignore = "needs v4l2loopback"]
    fn virtual_camera_can_be_read_by_other_apps() {
        gst::init().unwrap();
        let device = crate::controls::devices().1.into_iter().next().expect("a virtual camera");
        let sink = Sink::virtual_camera(&device.path, (1280, 720)).unwrap();
        let frame = SharedFrame(Arc::new(Frame { w: 1280, h: 720, data: [220, 40, 40, 255].repeat(1280 * 720) }));
        let feed = |n| {
            for _ in 0..n {
                sink.push(&frame);
                std::thread::sleep(std::time::Duration::from_millis(33));
            }
        };
        feed(15);
        assert_eq!(sink.error(), None);
        let reader = gst::parse::launch(&format!(
            "v4l2src device={} ! videoconvert ! video/x-raw,format=RGBA ! appsink name=out sync=false",
            device.path
        ))
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        reader.set_state(gst::State::Playing).unwrap();
        feed(30);
        let out = reader.by_name("out").and_downcast::<gst_app::AppSink>().unwrap();
        let sample = out.try_pull_sample(gst::ClockTime::from_seconds(2));
        reader.set_state(gst::State::Null).unwrap();
        sink.stop();
        let sample = sample.expect("a frame from the virtual camera");
        let caps = sample.caps().unwrap().to_string();
        let map = sample.buffer().unwrap().map_readable().unwrap();
        assert!(caps.contains("(int)1280") && caps.contains("(int)720"), "{caps}");
        assert!(map[0] > 190 && map[1] < 80 && map[2] < 80, "colour {:?}", &map[..3]);
    }
}
