//! The window.

use crate::{
    camera::{Camera, Shared},
    controls::{self, Device, Kind},
    effects::{Background, FILTERS, Frame, SharedFrame},
    output::{self, Sink},
    scan,
};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const COUNTDOWNS: [u32; 3] = [0, 3, 10];
const LOOPBACK_COMMAND: &str =
    "sudo modprobe v4l2loopback exclusive_caps=1 card_label=\"Super Camera\"";

struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    problem: adw::StatusPage,
    stage: gtk::Overlay,
    picture: gtk::Picture,
    guides: gtk::DrawingArea,
    countdown: gtk::Label,
    flash: gtk::Box,
    clock: gtk::Label,
    code: gtk::Box,
    code_text: gtk::Label,
    code_open: gtk::Button,
    modes: adw::ToggleGroup,
    shutter: gtk::Button,
    cameras: adw::ComboRow,
    camera_group: adw::PreferencesGroup,
    camera_rows: RefCell<Vec<gtk::Widget>>,
    timer: adw::ComboRow,
    use_flash: adw::SwitchRow,
    mirror: adw::SwitchRow,
    grid: adw::SwitchRow,
    virtual_switch: adw::SwitchRow,

    shared: Arc<Shared>,
    devices: RefCell<Vec<Device>>,
    /// True while the app itself changes the camera list.
    updating: Cell<bool>,
    camera: RefCell<Option<Camera>>,
    opening: Cell<bool>,
    /// Changes whenever a countdown is cancelled or a new one starts.
    shot: Cell<u32>,
    shooting: Cell<bool>,
    recording_since: Cell<Option<Instant>>,
    /// Files being started or finished; the window must outlive them.
    busy: Cell<u32>,
    closing: Cell<bool>,
}

pub fn build(app: &adw::Application) {
    if let Some(window) = app.active_window() {
        window.present();
        return;
    }
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::PreferDark);
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("a display"),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let ui = Ui::new(app);
    ui.refresh_devices();
    ui.open_camera();
    ui.window.present();
    ui.shutter.grab_focus();
}

fn choices(title: &str, items: &[&str]) -> adw::ComboRow {
    adw::ComboRow::builder().title(title).model(&gtk::StringList::new(items)).build()
}

fn switch(title: &str, subtitle: &str, on: bool) -> adw::SwitchRow {
    adw::SwitchRow::builder().title(title).subtitle(subtitle).active(on).build()
}

fn slider(title: &str, min: f64, max: f64, step: f64, value: f64) -> (adw::ActionRow, gtk::Scale) {
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, step);
    scale.set_value(value);
    scale.set_width_request(150);
    scale.set_valign(gtk::Align::Center);
    scale.update_property(&[gtk::accessible::Property::Label(title)]);
    // Otherwise scrolling the settings panel changes every slider the pointer passes over.
    for c in scale.observe_controllers().iter::<glib::Object>().flatten() {
        if let Ok(scroll) = c.downcast::<gtk::EventControllerScroll>() {
            scroll.set_propagation_phase(gtk::PropagationPhase::None);
        }
    }
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&scale);
    (row, scale)
}

fn group(title: &str, rows: &[&gtk::Widget]) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::builder().title(title).build();
    rows.iter().for_each(|r| g.add(*r));
    g
}

impl Ui {
    fn new(app: &adw::Application) -> Rc<Self> {
        let picture = gtk::Picture::builder().hexpand(true).vexpand(true).css_classes(["mirrored"]).build();
        picture.set_alternative_text(Some("Camera view"));
        let guides = gtk::DrawingArea::builder().can_target(false).css_classes(["mirrored"]).build();
        let countdown = gtk::Label::builder().css_classes(["countdown"]).can_target(false).visible(false).build();
        let flash = gtk::Box::builder().css_classes(["flash"]).can_target(false).build();
        let clock = gtk::Label::builder()
            .css_classes(["pill", "recording"])
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .margin_top(12)
            .visible(false)
            .build();
        let code_text = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::Middle).max_width_chars(40).build();
        let code_copy = gtk::Button::builder().label("Copy").css_classes(["flat"]).build();
        let code_open = gtk::Button::builder().label("Open link").css_classes(["flat"]).build();
        let code = gtk::Box::builder()
            .css_classes(["pill"])
            .spacing(8)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(12)
            .visible(false)
            .build();
        code.append(&code_text);
        code.append(&code_copy);
        code.append(&code_open);

        let stage = gtk::Overlay::builder().child(&picture).css_classes(["stage"]).build();
        for w in [guides.upcast_ref::<gtk::Widget>(), flash.upcast_ref(), countdown.upcast_ref(), clock.upcast_ref(), code.upcast_ref()] {
            stage.add_overlay(w);
        }
        let retry = gtk::Button::builder()
            .label("Try again")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let problem = adw::StatusPage::builder().icon_name("camera-disabled-symbolic").child(&retry).build();
        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        stack.add_named(&stage, Some("live"));
        stack.add_named(&problem, Some("problem"));

        let modes = adw::ToggleGroup::builder().css_classes(["round"]).halign(gtk::Align::Center).build();
        for (name, label) in [("photo", "Photo"), ("strip", "4 photos"), ("video", "Video"), ("scan", "Scan")] {
            modes.add(adw::Toggle::builder().name(name).label(label).build());
        }
        modes.set_active_name(Some("photo"));
        let shutter = gtk::Button::builder().css_classes(["shutter"]).halign(gtk::Align::Center).build();
        let bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(14)
            .margin_top(12)
            .margin_bottom(16)
            .build();
        bar.append(&modes);
        bar.append(&shutter);

        let background = choices("Background", &["Unchanged", "Blurred", "Picture"]);
        let (blur_row, blur) = slider("Blur amount", 0.0, 1.0, 0.05, 0.5);
        blur_row.set_visible(false);
        let pick = adw::ButtonRow::builder().title("Choose picture…").visible(false).build();
        let framing = switch("Keep me in frame", "Follows your face", false);
        let (light_row, light) = slider("Brighten face", 0.0, 1.0, 0.05, 0.0);
        let edge = switch("Screen light", "Lights your face with a bright border. Best in full screen (F11).", false);
        let filter = choices("Colour filter", &FILTERS.map(|f| f.0));
        let timer = choices("Countdown", &["Off", "3 seconds", "10 seconds"]);
        timer.set_selected(1);
        let use_flash = switch("Screen flash", "", true);
        let mirror = switch("Mirror view", "Saved files are never mirrored", true);
        let grid = switch("Grid", "", false);
        let cameras = choices("Camera", &[]);
        let camera_group = group("Camera", &[cameras.upcast_ref()]);
        let virtual_switch = switch("Use in video calls", "Choose “Super Camera” in Zoom, Meet or Teams", false);

        let page = adw::PreferencesPage::new();
        page.add(&group(
            "Effects",
            &[
                background.upcast_ref(),
                blur_row.upcast_ref(),
                pick.upcast_ref(),
                framing.upcast_ref(),
                light_row.upcast_ref(),
                edge.upcast_ref(),
                filter.upcast_ref(),
            ],
        ));
        page.add(&group("Taking pictures", &[timer.upcast_ref(), use_flash.upcast_ref(), mirror.upcast_ref(), grid.upcast_ref()]));
        page.add(&group("Video calls", &[virtual_switch.upcast_ref()]));
        page.add(&camera_group);

        let live = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // Messages sit over the picture so they never cover the shutter.
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        live.append(&toasts);
        live.append(&bar);
        let split = adw::OverlaySplitView::builder()
            .content(&live)
            .sidebar(&page)
            .sidebar_position(gtk::PackType::End)
            .min_sidebar_width(340.0)
            .max_sidebar_width(380.0)
            .build();
        let settings_button = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-right-symbolic")
            .tooltip_text("Show settings")
            .build();
        split.bind_property("show-sidebar", &settings_button, "active").bidirectional().sync_create().build();
        let folders = gtk::MenuButton::builder().icon_name("folder-symbolic").tooltip_text("Open saved files").build();
        let menu = gio::Menu::new();
        menu.append(Some("Photos and scans"), Some("win.photos"));
        menu.append(Some("Videos"), Some("win.videos"));
        folders.set_menu_model(Some(&menu));
        let header = adw::HeaderBar::new();
        header.pack_start(&folders);
        header.pack_end(&settings_button);
        let view = adw::ToolbarView::builder().content(&split).build();
        view.add_top_bar(&header);
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Super Camera")
            .default_width(1180)
            .default_height(760)
            .width_request(360)
            .height_request(420)
            .content(&view)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 800sp").unwrap());
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let ui = Rc::new(Self {
            window, toasts, stack, problem, stage, picture, guides, countdown, flash, clock, code, code_text,
            code_open, modes, shutter, cameras, camera_group, camera_rows: RefCell::default(), timer, use_flash,
            mirror, grid, virtual_switch,
            shared: Arc::default(),
            devices: RefCell::default(),
            updating: Cell::default(),
            camera: RefCell::default(),
            opening: Cell::default(),
            shot: Cell::default(),
            shooting: Cell::default(),
            recording_since: Cell::default(),
            busy: Cell::default(),
            closing: Cell::default(),
        });
        ui.shared.settings.lock().unwrap().blur = 0.5;

        // Effects
        let u = ui.clone();
        let (blur_row, pick_row) = (blur_row, pick.clone());
        background.connect_selected_notify(move |row| {
            let choice = [Background::Off, Background::Blur, Background::Image][row.selected().min(2) as usize];
            blur_row.set_visible(choice == Background::Blur);
            pick_row.set_visible(choice == Background::Image);
            let mut s = u.shared.settings.lock().unwrap();
            s.background = choice;
            let needs_picture = choice == Background::Image && s.image.is_none();
            drop(s);
            if needs_picture {
                u.choose_picture();
            }
        });
        let u = ui.clone();
        pick.connect_activated(move |_| u.choose_picture());
        let u = ui.clone();
        blur.connect_value_changed(move |s| u.shared.settings.lock().unwrap().blur = s.value() as f32);
        let u = ui.clone();
        light.connect_value_changed(move |s| u.shared.settings.lock().unwrap().light = s.value() as f32);
        let u = ui.clone();
        framing.connect_active_notify(move |r| u.shared.settings.lock().unwrap().framing = r.is_active());
        let u = ui.clone();
        filter.connect_selected_notify(move |r| {
            u.shared.settings.lock().unwrap().filter = (r.selected() as usize).min(FILTERS.len() - 1)
        });
        let u = ui.clone();
        edge.connect_active_notify(move |r| set_class(&u.stage, "edge-light", r.is_active()));
        let u = ui.clone();
        ui.mirror.connect_active_notify(move |_| u.update_mirror());
        let u = ui.clone();
        ui.grid.connect_active_notify(move |_| u.guides.queue_draw());

        // Actions
        let u = ui.clone();
        ui.modes.connect_active_name_notify(move |_| u.mode_changed());
        let u = ui.clone();
        ui.shutter.connect_clicked(move |_| u.press_shutter());
        let u = ui.clone();
        retry.connect_clicked(move |_| {
            u.refresh_devices();
            u.open_camera();
        });
        let u = ui.clone();
        ui.cameras.connect_selected_notify(move |_| {
            if !u.updating.get() {
                u.open_camera();
            }
        });
        let u = ui.clone();
        ui.virtual_switch.connect_active_notify(move |r| u.toggle_virtual(r.is_active()));
        let u = ui.clone();
        code_copy.connect_clicked(move |_| {
            u.window.clipboard().set_text(&u.code_text.text());
            u.say("Copied");
        });
        let u = ui.clone();
        ui.code_open.connect_clicked(move |_| {
            gtk::UriLauncher::new(&u.code_text.text()).launch(Some(&u.window), gio::Cancellable::NONE, |_| {});
        });
        for (name, kind) in [("photos", glib::UserDirectory::Pictures), ("videos", glib::UserDirectory::Videos)] {
            let action = gio::SimpleAction::new(name, None);
            let u = ui.clone();
            action.connect_activate(move |_, _| {
                let dir = output::folder(kind);
                let _ = std::fs::create_dir_all(&dir);
                gtk::FileLauncher::new(Some(&gio::File::for_path(dir))).launch(Some(&u.window), gio::Cancellable::NONE, |_| {});
            });
            ui.window.add_action(&action);
        }
        let full = gio::SimpleAction::new("fullscreen", None);
        let u = ui.clone();
        full.connect_activate(move |_, _| u.window.set_fullscreened(!u.window.is_fullscreen()));
        ui.window.add_action(&full);
        app.set_accels_for_action("win.fullscreen", &["F11"]);
        app.set_accels_for_action("window.close", &["<Ctrl>w", "<Ctrl>q"]);

        // Drawing and updates
        let u = ui.clone();
        ui.guides.set_draw_func(move |_, cr, w, h| u.draw_guides(cr, w as f64, h as f64));
        let u = ui.clone();
        let seen = Cell::new(0);
        ui.picture.add_tick_callback(move |picture, _| {
            let (n, frame) = u.shared.latest.lock().unwrap().clone();
            if let Some(frame) = frame.filter(|_| n != seen.get()) {
                seen.set(n);
                picture.set_paintable(Some(&texture(frame)));
            }
            glib::ControlFlow::Continue
        });
        let u = ui.clone();
        glib::timeout_add_local(Duration::from_millis(250), move || {
            u.check();
            glib::ControlFlow::Continue
        });
        let u = ui.clone();
        ui.window.connect_suspended_notify(move |w| {
            // Turn the camera light off while nobody can see the window.
            if !w.is_suspended() {
                if u.camera.borrow().is_none() {
                    u.open_camera();
                }
            } else if u.busy.get() == 0 && u.recording_since.get().is_none() && !u.virtual_switch.is_active() {
                u.shot.set(u.shot.get() + 1);
                u.camera.take();
            }
        });
        let u = ui.clone();
        ui.window.connect_close_request(move |w| {
            u.closing.set(true);
            u.shot.set(u.shot.get() + 1);
            u.stop_recording();
            if u.busy.get() > 0 {
                w.set_visible(false);
                return glib::Propagation::Stop;
            }
            u.camera.take();
            if let Some(v) = u.shared.virtual_camera.lock().unwrap().take() {
                v.stop();
            }
            glib::Propagation::Proceed
        });
        ui.mode_changed();
        ui
    }

    fn say(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(glib::markup_escape_text(text)).timeout(4).build());
    }

    fn saved(&self, what: &str, path: PathBuf) {
        let toast = adw::Toast::builder().title(what).button_label("Open").timeout(5).build();
        let window = self.window.clone();
        toast.connect_button_clicked(move |_| {
            gtk::FileLauncher::new(Some(&gio::File::for_path(&path))).launch(Some(&window), gio::Cancellable::NONE, |_| {});
        });
        self.toasts.add_toast(toast);
    }

    fn mode(&self) -> String {
        self.modes.active_name().map(Into::into).unwrap_or_default()
    }

    fn latest(&self) -> Option<Arc<Frame>> {
        self.shared.latest.lock().unwrap().1.clone()
    }

    // Camera

    /// Rebuilds the camera list and keeps the current choice.
    fn refresh_devices(&self) {
        let before = self.device();
        let devices = controls::devices().0;
        let kept = devices.iter().position(|d| Some(d) == before.as_ref());
        let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
        self.updating.set(true);
        self.cameras.set_model(Some(&gtk::StringList::new(&names)));
        self.cameras.set_selected(kept.unwrap_or(0) as u32);
        self.updating.set(false);
        *self.devices.borrow_mut() = devices;
    }

    fn device(&self) -> Option<Device> {
        self.devices.borrow().get(self.cameras.selected() as usize).cloned()
    }

    fn open_camera(self: &Rc<Self>) {
        // While one camera is starting, the choice is compared again at the end.
        if self.opening.replace(true) {
            return;
        }
        self.stop_recording();
        self.virtual_switch.set_active(false);
        self.camera.take();
        // Lets a developer run the window without a webcam.
        let test_source = std::env::var("SUPER_CAMERA_SOURCE").ok();
        let chosen = self.device();
        if chosen.is_none() && test_source.is_none() {
            self.opening.set(false);
            self.fail("No camera found", "Plug in a webcam, then try again.");
            return;
        }
        let (u, shared, opened) = (self.clone(), self.shared.clone(), chosen.clone());
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || match (opened, test_source) {
                (_, Some(source)) => Camera::start(&source, &shared),
                (Some(device), _) => Camera::open(&device.path, &shared),
                _ => unreachable!("checked above"),
            })
            .await
            .expect("camera thread");
            u.opening.set(false);
            if u.closing.get() {
                return;
            }
            if u.device() != chosen {
                drop(result);
                u.open_camera();
                return;
            }
            match result {
                Ok(camera) => {
                    u.camera.replace(Some(camera));
                    u.stack.set_visible_child_name("live");
                    u.shutter.set_sensitive(true);
                    u.show_controls();
                }
                Err(e) => u.fail("The camera would not start", &format!("Another app may be using it. ({e:#})")),
            }
        });
    }

    fn fail(&self, title: &str, detail: &str) {
        self.camera.take();
        self.stop_countdown();
        self.problem.set_title(title);
        self.problem.set_description(Some(&glib::markup_escape_text(detail)));
        self.stack.set_visible_child_name("problem");
        self.shutter.set_sensitive(false);
    }

    /// Lists the settings this camera really has.
    fn show_controls(self: &Rc<Self>) {
        for row in self.camera_rows.take() {
            self.camera_group.remove(&row);
        }
        let Some(Device { path, .. }) = self.device() else { return };
        let Ok(list) = controls::list(&path) else { return };
        let mut rows: Vec<gtk::Widget> = Vec::new();
        let defaults: Vec<_> = list.iter().map(|c| (c.id, c.default)).collect();
        for c in list {
            let (u, path, id) = (self.clone(), path.clone(), c.id);
            let row: gtk::Widget = match c.kind {
                Kind::Range { min, max, step } => {
                    let (row, scale) = slider(&c.name, min as f64, max as f64, step as f64, c.value as f64);
                    scale.connect_value_changed(move |s| u.set_control(&path, id, s.value() as i32, false));
                    row.upcast()
                }
                Kind::Switch => {
                    // Standard V4L2 name of the setting that trades speed for brightness.
                    let slow = c.name == "Exposure, Dynamic Framerate";
                    let hint = if slow { "Brighter in the dark, but video gets choppy" } else { "" };
                    let row = switch(&c.name, hint, c.value != 0);
                    row.connect_active_notify(move |r| u.set_control(&path, id, r.is_active() as i32, true));
                    row.upcast()
                }
                Kind::Menu(items) => {
                    let names: Vec<_> = items.iter().map(|i| i.1.as_str()).collect();
                    let row = choices(&c.name, &names);
                    row.set_selected(items.iter().position(|i| i.0 == c.value).unwrap_or(0) as u32);
                    row.connect_selected_notify(move |r| {
                        if let Some(item) = items.get(r.selected() as usize) {
                            u.set_control(&path, id, item.0, true);
                        }
                    });
                    row.upcast()
                }
            };
            row.set_sensitive(c.active);
            rows.push(row);
        }
        if !rows.is_empty() {
            let reset = adw::ButtonRow::builder().title("Reset camera settings").build();
            let u = self.clone();
            reset.connect_activated(move |_| {
                for (id, value) in &defaults {
                    // Settings held by an automatic mode refuse changes, which is fine here.
                    let _ = controls::set(&path, *id, *value);
                }
                u.refresh_controls_soon();
            });
            rows.push(reset.upcast());
        }
        rows.iter().for_each(|r| self.camera_group.add(r));
        self.camera_rows.replace(rows);
    }

    fn set_control(self: &Rc<Self>, path: &str, id: u32, value: i32, refresh: bool) {
        if let Err(e) = controls::set(path, id, value) {
            self.say(&format!("The camera refused that setting ({e})"));
        }
        if refresh {
            self.refresh_controls_soon();
        }
    }

    /// Automatic modes switch other settings on and off, so the list is rebuilt after they change.
    fn refresh_controls_soon(self: &Rc<Self>) {
        let u = self.clone();
        glib::idle_add_local_once(move || u.show_controls());
    }

    fn choose_picture(self: &Rc<Self>) {
        let u = self.clone();
        glib::spawn_future_local(async move {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Pictures"));
            filter.add_mime_type("image/jpeg");
            filter.add_mime_type("image/png");
            let dialog = gtk::FileDialog::builder().title("Choose a background").default_filter(&filter).build();
            let Ok(file) = dialog.open_future(Some(&u.window)).await else { return };
            let Some(path) = file.path() else { return };
            match gio::spawn_blocking(move || output::load_image(&path)).await.expect("image thread") {
                Ok(image) => u.shared.settings.lock().unwrap().image = Some(Arc::new(image)),
                Err(e) => u.say(&e.to_string()),
            }
        });
    }

    fn toggle_virtual(self: &Rc<Self>, on: bool) {
        if !on {
            if let Some(v) = self.shared.virtual_camera.lock().unwrap().take() {
                v.stop();
            }
            return;
        }
        let Some(frame) = self.latest().filter(|_| self.camera.borrow().is_some()) else {
            self.virtual_switch.set_active(false);
            return;
        };
        let Some(device) = controls::devices().1.into_iter().next() else {
            self.virtual_switch.set_active(false);
            self.explain_loopback();
            return;
        };
        match Sink::virtual_camera(&device.path, (frame.w, frame.h)) {
            Ok(sink) => {
                *self.shared.virtual_camera.lock().unwrap() = Some(sink);
                self.say(&format!("Choose “{}” as the camera in your call", device.name));
            }
            Err(e) => {
                self.virtual_switch.set_active(false);
                self.say(&format!("The virtual camera would not start: {e}"));
            }
        }
    }

    fn explain_loopback(&self) {
        let dialog = adw::AlertDialog::new(
            Some("One step first"),
            Some("Ubuntu needs its virtual camera switched on. Run this in a terminal, then turn the switch on again. It lasts until you restart the computer."),
        );
        let command = gtk::Label::builder().label(LOOPBACK_COMMAND).selectable(true).wrap(true).css_classes(["monospace"]).build();
        dialog.set_extra_child(Some(&command));
        dialog.add_responses(&[("close", "Close"), ("copy", "Copy command")]);
        dialog.set_response_appearance("copy", adw::ResponseAppearance::Suggested);
        dialog.set_close_response("close");
        let clipboard = self.window.clipboard();
        dialog.connect_response(Some("copy"), move |_, _| clipboard.set_text(LOOPBACK_COMMAND));
        dialog.present(Some(&self.window));
    }

    // Taking pictures

    fn mode_changed(&self) {
        self.stop_countdown();
        let mode = self.mode();
        self.shared.settings.lock().unwrap().scanning = mode == "scan";
        *self.shared.document.lock().unwrap() = None;
        *self.shared.qr.lock().unwrap() = None;
        self.code.set_visible(false);
        self.guides.queue_draw();
        set_class(&self.shutter, "video", mode == "video");
        self.update_mirror();
        self.label_shutter();
    }

    /// Text on a page has to read the right way round, so scanning is never mirrored.
    fn update_mirror(&self) {
        let on = self.mirror.is_active() && self.mode() != "scan";
        set_class(&self.picture, "mirrored", on);
        set_class(&self.guides, "mirrored", on);
    }

    fn label_shutter(&self) {
        let label = match (self.mode().as_str(), self.recording_since.get().is_some()) {
            ("video", true) => "Stop recording",
            ("video", false) => "Start recording",
            ("scan", _) => "Save scan",
            ("strip", _) => "Take four photos",
            _ => "Take photo",
        };
        self.shutter.set_tooltip_text(Some(label));
        self.shutter.update_property(&[gtk::accessible::Property::Label(label)]);
    }

    fn stop_countdown(&self) {
        self.shot.set(self.shot.get() + 1);
        self.shooting.set(false);
        self.countdown.set_visible(false);
        self.flash.remove_css_class("on");
    }

    fn press_shutter(self: &Rc<Self>) {
        if self.shooting.get() {
            self.stop_countdown();
            return;
        }
        match self.mode().as_str() {
            "video" if self.recording_since.get().is_some() => self.stop_recording(),
            "video" => self.start_recording(),
            "scan" => self.save_scan(),
            mode => self.take_photos(if mode == "strip" { 4 } else { 1 }),
        }
    }

    fn take_photos(self: &Rc<Self>, count: usize) {
        self.shooting.set(true);
        let shot = self.shot.get();
        let u = self.clone();
        let seconds = COUNTDOWNS[(self.timer.selected() as usize).min(2)];
        glib::spawn_future_local(async move {
            let mut shots = Vec::new();
            for i in 0..count {
                // Later photos in a set get a short pause to change pose.
                let wait = if i == 0 { seconds } else { 2 };
                for n in (1..=wait).rev() {
                    u.countdown.set_text(&n.to_string());
                    u.countdown.set_visible(true);
                    glib::timeout_future(Duration::from_secs(1)).await;
                    if u.shot.get() != shot {
                        return;
                    }
                }
                u.countdown.set_visible(false);
                if u.use_flash.is_active() {
                    // Give the light time to reach the camera.
                    u.flash.add_css_class("on");
                    glib::timeout_future(Duration::from_millis(350)).await;
                }
                let frame = u.latest();
                u.flash.remove_css_class("on");
                if u.shot.get() != shot {
                    return;
                }
                shots.extend(frame);
            }
            u.shooting.set(false);
            if shots.len() == count {
                u.save(move || if count == 1 { output::save_photo(&shots[0]) } else { output::save_photo(&output::strip(&shots)) }, "Photo saved");
            }
        });
    }

    fn save_scan(self: &Rc<Self>) {
        let Some(frame) = self.latest() else { return };
        match scan::find_document(&frame) {
            Some(quad) => self.save(move || output::save_photo(&scan::straighten(&frame, &quad)), "Scan saved"),
            None => self.say("No page found. Put light paper on a darker surface."),
        }
    }

    fn save(self: &Rc<Self>, work: impl FnOnce() -> anyhow::Result<PathBuf> + Send + 'static, done: &'static str) {
        let u = self.clone();
        self.busy.set(self.busy.get() + 1);
        glib::spawn_future_local(async move {
            match gio::spawn_blocking(work).await.expect("save thread") {
                Ok(path) => u.saved(done, path),
                Err(e) => u.say(&format!("{e:#}")),
            }
            u.finished_work();
        });
    }

    fn finished_work(&self) {
        self.busy.set(self.busy.get() - 1);
        if self.closing.get() && self.busy.get() == 0 {
            self.window.close();
        }
    }

    fn start_recording(self: &Rc<Self>) {
        let Some(frame) = self.latest() else { return };
        self.shutter.set_sensitive(false);
        self.busy.set(self.busy.get() + 1);
        let u = self.clone();
        glib::spawn_future_local(async move {
            let started = gio::spawn_blocking(move || Sink::record((frame.w, frame.h))).await.expect("record thread");
            u.shutter.set_sensitive(true);
            match started {
                Ok(sink) => {
                    *u.shared.recorder.lock().unwrap() = Some(sink);
                    u.recording_since.set(Some(Instant::now()));
                    u.shutter.add_css_class("on");
                    u.modes.set_sensitive(false);
                    u.label_shutter();
                }
                Err(e) => u.say(&format!("Recording could not start: {e:#}")),
            }
            // The window may have been closed, or the camera lost, while this was starting.
            if u.closing.get() || u.camera.borrow().is_none() {
                u.stop_recording();
            }
            u.finished_work();
        });
    }

    fn stop_recording(self: &Rc<Self>) {
        let Some(sink) = self.shared.recorder.lock().unwrap().take() else { return };
        self.recording_since.set(None);
        self.clock.set_visible(false);
        self.shutter.remove_css_class("on");
        self.modes.set_sensitive(true);
        self.label_shutter();
        self.save(move || sink.finish().map(|p| p.expect("recordings have a path")), "Video saved");
    }

    // Regular updates

    fn check(self: &Rc<Self>) {
        let lost = self.camera.borrow().as_ref().and_then(Camera::error);
        if let Some(e) = lost {
            self.stop_recording();
            self.virtual_switch.set_active(false);
            self.fail("The camera stopped", &format!("Check that it is plugged in. ({e})"));
        }
        if let Some(e) = self.shared.problem.lock().unwrap().take() {
            self.say(&e);
        }
        let broken = self.shared.recorder.lock().unwrap().as_ref().and_then(Sink::error);
        if let Some(e) = broken {
            self.say(&format!("Recording stopped: {e}"));
            self.stop_recording();
        }
        let broken = self.shared.virtual_camera.lock().unwrap().as_ref().and_then(Sink::error);
        if let Some(e) = broken {
            self.say(&format!("The virtual camera stopped: {e}"));
            self.virtual_switch.set_active(false);
        }
        if let Some(since) = self.recording_since.get() {
            let s = since.elapsed().as_secs();
            self.clock.set_text(&format!("{:02}:{:02}", s / 60, s % 60));
            self.clock.set_visible(true);
        }
        if self.mode() == "scan" {
            self.guides.queue_draw();
            if let Some(text) = self.shared.qr.lock().unwrap().clone() {
                self.code_open.set_visible(text.starts_with("https://") || text.starts_with("http://"));
                self.code_text.set_text(&text);
                self.code.set_visible(true);
            }
        }
    }

    fn draw_guides(&self, cr: &gtk::cairo::Context, w: f64, h: f64) {
        let Some(frame) = self.latest() else { return };
        let scale = (w / frame.w as f64).min(h / frame.h as f64);
        let (pw, ph) = (frame.w as f64 * scale, frame.h as f64 * scale);
        let (x, y) = ((w - pw) / 2.0, (h - ph) / 2.0);
        if self.grid.is_active() {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.5);
            cr.set_line_width(1.0);
            for i in 1..3 {
                let part = i as f64 / 3.0;
                cr.move_to(x + pw * part, y);
                cr.line_to(x + pw * part, y + ph);
                cr.move_to(x, y + ph * part);
                cr.line_to(x + pw, y + ph * part);
            }
            let _ = cr.stroke();
        }
        if let Some(quad) = *self.shared.document.lock().unwrap() {
            for (qx, qy) in quad {
                cr.line_to(x + qx as f64 * pw, y + qy as f64 * ph);
            }
            cr.close_path();
            cr.set_source_rgba(0.2, 0.6, 1.0, 0.25);
            let _ = cr.fill_preserve();
            cr.set_source_rgb(0.3, 0.7, 1.0);
            cr.set_line_width(3.0);
            let _ = cr.stroke();
        }
    }
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on { widget.add_css_class(class) } else { widget.remove_css_class(class) }
}

fn texture(frame: Arc<Frame>) -> gdk::Texture {
    let (w, h) = (frame.w, frame.h);
    let bytes = glib::Bytes::from_owned(SharedFrame(frame));
    gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::R8g8b8x8, &bytes, w * 4).upcast()
}
