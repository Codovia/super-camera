mod camera;
mod controls;
mod effects;
mod output;
mod scan;
mod ui;
mod vision;

use adw::prelude::*;

fn main() -> gtk::glib::ExitCode {
    gst::init().expect("GStreamer could not start");
    let app = adw::Application::builder().application_id("io.github.supercamera.SuperCamera").build();
    app.connect_activate(ui::build);
    app.run()
}
