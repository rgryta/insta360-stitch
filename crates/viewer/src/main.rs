//! A window that shows Insta360 photos and videos as a 360-degree view, without an export.

// A release program on Windows has no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use eframe::egui::{self, Key};
use eframe::{egui_wgpu, wgpu};
use insta360_stitch::DiveCase;

// The CLI has the same file. Some parts of it are only for the CLI.
#[allow(dead_code)]
#[path = "../../cli/src/input.rs"]
mod input;
mod media;
mod player;
mod sound;
#[cfg(test)]
#[path = "../../insta360-stitch/tests/common/mod.rs"]
mod trailer;
mod view;

use player::{Player, Want};
use view::{Paint, Screen, View};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Prepares the start of ffmpeg or ffprobe.
fn program(name: &str) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: else each start opens a console window.
        command.creation_flags(0x0800_0000);
    }
    command
}

fn main() -> eframe::Result {
    let result = run();
    if let Err(error) = &result {
        // Without a console, nobody sees the error of `main`. On Linux, the message needs the program zenity.
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("insta360-stitch-viewer")
            .set_description(format!("The viewer cannot start: {error}"))
            .show();
    }
    result
}

fn run() -> eframe::Result {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 760.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        // egui asks for textures of 8192 pixels. A photo can have 11904.
        let device = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter: &wgpu::Adapter| {
            let mut device = device(adapter);
            let largest = adapter.limits().max_texture_dimension_2d.min(16384);
            let limit = &mut device.required_limits.max_texture_dimension_2d;
            *limit = largest.max(*limit);
            device
        });
    }
    let file = std::env::args_os().nth(1).map(PathBuf::from);
    eframe::run_native(
        "insta360-stitch-viewer",
        options,
        Box::new(|context| {
            let app = App::new(context, file).map_err(|error| error.to_string())?;
            Ok(Box::new(app))
        }),
    )
}

struct App {
    player: Player,
    view: View,
    /// The open file and its name.
    file: Option<PathBuf>,
    name: Option<String>,
    /// The user tells that the dive case was above water.
    above_water: bool,
    /// The play goes on after the drag on the timeline.
    resume: bool,
    original: bool,
    muted: bool,
}

impl App {
    fn new(context: &eframe::CreationContext<'_>, file: Option<PathBuf>) -> Result<Self> {
        let render = context.wgpu_render_state.as_ref().ok_or("no GPU")?;
        let screen = Screen::new(&render.device, render.target_format);
        render.renderer.write().callback_resources.insert(screen);
        let limit = render.device.limits().max_texture_dimension_2d as usize;
        let window = context.egui_ctx.clone();
        let mut app = App {
            player: Player::start(limit, move || window.request_repaint()),
            view: View::default(),
            file: None,
            name: None,
            above_water: false,
            resume: false,
            original: false,
            muted: false,
        };
        if let Some(file) = file {
            app.open(&context.egui_ctx, file);
        }
        Ok(app)
    }

    fn open(&mut self, window: &egui::Context, file: PathBuf) {
        let name = file.file_name().unwrap_or(file.as_os_str());
        let name = name.to_string_lossy().into_owned();
        window.send_viewport_cmd(egui::ViewportCommand::Title(name.clone()));
        self.name = Some(name);
        self.view = View::default();
        self.above_water = false;
        self.file = Some(file);
        self.read();
    }

    /// Reads the open file, with the lens model of the dive case that the user selected.
    fn read(&mut self) {
        self.resume = false;
        let place = match self.above_water {
            true => DiveCase::AboveWater,
            false => DiveCase::Underwater,
        };
        if let Some(file) = self.file.clone() {
            self.player.ask(Want::Open(file, place));
        }
    }

    /// Starts the play, or stops it with the sharp picture. At the end, the play starts again.
    fn play_or_stop(&self, playing: bool, time: f64, end: f64, fps: f64) {
        self.player.ask(match playing {
            true => Want::Jump { time, drag: false },
            false => Want::Play {
                time: if time + 0.5 / fps < end { time } else { 0.0 },
                original: self.original,
            },
        });
    }

    fn timeline(&mut self, ui: &mut egui::Ui, end: f64, fps: f64, has_small: bool) {
        let (mut time, playing) = {
            let shown = self.player.shown();
            (shown.time, shown.playing)
        };
        if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
            self.play_or_stop(playing, time, end, fps);
        }
        if ui.toggle_value(&mut self.muted, "Mute").clicked() {
            self.player.mute(self.muted);
        }
        let label = format!("{} / {}", clock(time), clock(end));
        ui.label(egui::RichText::new(label).monospace());
        if has_small && ui.checkbox(&mut self.original, "Full quality").changed() && playing {
            let original = self.original;
            self.player.ask(Want::Play { time, original });
        }
        ui.spacing_mut().slider_width = ui.available_width();
        let slider = egui::Slider::new(&mut time, 0.0..=end).show_value(false);
        let slider = ui.add(slider);
        // The window has the keys: an arrow is one frame, not one step of the slider.
        slider.surrender_focus();
        if slider.changed() {
            self.resume |= playing;
            self.player.ask(Want::Jump { time, drag: true });
        }
        if slider.drag_stopped() && std::mem::take(&mut self.resume) {
            let original = self.original;
            self.player.ask(Want::Play { time, original });
        }
    }

    fn keys(&mut self, ui: &egui::Ui, end: f64, fps: f64, has_small: bool) {
        let (time, playing) = {
            let shown = self.player.shown();
            (shown.time, shown.playing)
        };
        // Without this, an arrow also moves the focus, and Space then presses a different button.
        if let Some(id) = ui.memory(|memory| memory.focused()) {
            let filter = egui::EventFilter {
                horizontal_arrows: true,
                ..Default::default()
            };
            ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
        }
        let pressed = |key| ui.input(|input| input.key_pressed(key));
        // Space also presses the button that has the focus.
        if pressed(Key::Space) && ui.memory(|memory| memory.focused().is_none()) {
            self.play_or_stop(playing, time, end, fps);
        }
        if pressed(Key::M) {
            self.muted ^= true;
            self.player.mute(self.muted);
        }
        for (key, to) in [
            (Key::ArrowLeft, time - 1.0 / fps),
            (Key::ArrowRight, time + 1.0 / fps),
            (Key::Home, 0.0),
            (Key::End, end),
        ] {
            if pressed(key) {
                let time = to.clamp(0.0, end);
                // Without a small copy, the fast picture is a key frame: a step of one frame must not show it.
                let drag = has_small;
                self.player.ask(Want::Jump { time, drag });
            }
        }
    }

    fn picture(&mut self, ui: &mut egui::Ui) {
        // Not `click_and_drag`: with the focus, the picture would take the Space key.
        let sense = egui::Sense::CLICK | egui::Sense::DRAG;
        let (area, mouse) = ui.allocate_exact_size(ui.available_size(), sense);
        self.view.drag(mouse.drag_delta(), area.size());
        if mouse.hovered() {
            let wheel = ui.input(|input| input.smooth_scroll_delta().y);
            self.view.zoom((wheel / 400.0).exp());
        }
        if mouse.double_clicked() {
            self.view = View::default();
        }
        let (picture, seen, error) = {
            let mut shown = self.player.shown();
            (shown.picture.take(), shown.seen, shown.error.clone())
        };
        if seen {
            let paint = Paint {
                view: self.view,
                size: area.size(),
                picture: Mutex::new(picture),
            };
            ui.painter()
                .add(egui_wgpu::Callback::new_paint_callback(area, paint));
        }
        let text = match (error, &self.name) {
            (Some(error), _) => error,
            (None, None) => "Drop a photo or a video here, or select Open".into(),
            (None, Some(name)) if !seen => format!("Opening {name}"),
            _ => return,
        };
        let text = egui::RichText::new(text)
            .color(ui.visuals().strong_text_color())
            .background_color(ui.visuals().panel_fill);
        ui.put(
            area,
            egui::Label::new(text)
                .wrap()
                .selectable(false)
                .sense(egui::Sense::hover()),
        );
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let dropped = ui.input(|input| {
            let file = input.raw.dropped_files.first()?;
            Some(file.path().to_path_buf())
        });
        let mut file = dropped;
        let media = self.player.shown().media.clone();
        egui::Panel::bottom("controls").show(ui, |ui| {
            ui.add_space(4.0);
            for note in media.iter().flat_map(|media| &media.notes) {
                ui.label(note);
            }
            ui.horizontal(|ui| {
                if ui.button("Open").clicked() {
                    file = rfd::FileDialog::new()
                        .add_filter("Insta360", &["insp", "insv", "lrv", "jpg", "jpeg"])
                        .pick_file();
                }
                if let Some(media) = &media {
                    // The file does not tell where the camera was.
                    if media.has_dive_case {
                        let above = ui.checkbox(&mut self.above_water, "Dive case above water");
                        if above.changed() {
                            self.read();
                        }
                    }
                    if let Some((end, fps)) = media.video {
                        self.timeline(ui, end, fps, media.has_small);
                        self.keys(ui, end, fps, media.has_small);
                    }
                }
            });
            ui.add_space(4.0);
        });
        egui::CentralPanel::no_frame().show(ui, |ui| self.picture(ui));
        if let Some(file) = file {
            self.open(&ui.ctx().clone(), file);
        }
    }
}

/// Minutes and seconds.
fn clock(time: f64) -> String {
    let tenths = (time * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

#[cfg(test)]
mod tests {
    use eframe::App as _;

    use super::*;
    use crate::media::Picture;
    use crate::player::MediaInfo;

    /// The window with an open video of 2 s, without a screen.
    fn app() -> App {
        let media = MediaInfo {
            video: Some((2.0, 30.0)),
            has_small: true,
            ..Default::default()
        };
        App {
            player: Player::idle(media),
            view: View::default(),
            file: Some("a".into()),
            name: Some("a".into()),
            above_water: false,
            resume: false,
            original: false,
            muted: false,
        }
    }

    const SPACE: Option<(egui::Modifiers, Key)> = Some((egui::Modifiers::NONE, Key::Space));
    const TAB: Option<(egui::Modifiers, Key)> = Some((egui::Modifiers::NONE, Key::Tab));
    const BACK: Option<(egui::Modifiers, Key)> = Some((egui::Modifiers::SHIFT, Key::Tab));
    const LEFT: Option<(egui::Modifiers, Key)> = Some((egui::Modifiers::NONE, Key::ArrowLeft));
    const RIGHT: Option<(egui::Modifiers, Key)> = Some((egui::Modifiers::NONE, Key::ArrowRight));

    /// Draws the window one time after a press of `key`. Gives the texts, and tells if the 360-degree picture is there.
    fn draw(
        context: &egui::Context,
        app: &mut App,
        key: Option<(egui::Modifiers, Key)>,
    ) -> (String, bool) {
        let press = |(modifiers, key)| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 760.0),
            )),
            events: key.map(press).into_iter().collect(),
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        let mut output = context.run_ui(input, |ui| app.ui(ui, &mut frame));
        output.textures_delta.clear();
        let (mut texts, mut picture) = (String::new(), false);
        for clipped in output.shapes {
            match clipped.shape {
                egui::Shape::Text(text) => texts += text.galley.text(),
                egui::Shape::Callback(_) => picture = true,
                _ => {}
            }
        }
        (texts, picture)
    }

    #[test]
    fn space_does_one_thing_at_each_focus() {
        // 0: no focus. Then Play, Mute, Full quality and what comes after them. -1: the last one, with Shift and Tab.
        // Not Open: it opens a dialog.
        // An arrow is one frame: it does not move the focus.
        let all = [0, 2, 3, 4, 5, -1i32].into_iter();
        for (tabs, arrow) in all.flat_map(|tabs| [None, LEFT, RIGHT].map(|arrow| (tabs, arrow))) {
            let (context, mut app) = (egui::Context::default(), app());
            let mut open = None;
            draw(&context, &mut app, None);
            for tab in 0..tabs.abs() {
                draw(&context, &mut app, if tabs < 0 { BACK } else { TAB });
                draw(&context, &mut app, None);
                let focus = context.memory(|memory| memory.focused());
                if tab == 0 && tabs > 0 {
                    open = focus;
                }
                draw(&context, &mut app, arrow);
                let jump = matches!(app.player.asked(), Some(Want::Jump { .. }));
                assert_eq!(jump, arrow.is_some());
                draw(&context, &mut app, None);
                assert_eq!(context.memory(|memory| memory.focused()), focus, "{tabs}");
                assert!(tab == 0 || focus.is_none() || focus != open, "{tabs}: Open");
            }
            draw(&context, &mut app, SPACE);
            let asked = app.player.asked();
            let play = matches!(
                asked,
                Some(Want::Play {
                    original: false,
                    ..
                })
            );
            let playing = app.player.shown().playing;
            let result = (play && playing, app.muted, app.original);
            let want = match tabs {
                3 => (false, true, false),
                4 => (false, false, true),
                _ => (true, false, false),
            };
            assert_eq!(result, want, "{tabs}: {asked:?}");
        }
    }

    #[test]
    fn a_dive_case_has_a_box_for_above_water() {
        let (context, mut app) = (egui::Context::default(), app());
        let (texts, _) = draw(&context, &mut app, None);
        assert!(!texts.contains("above water"), "{texts}");
        app.player.shown().media.as_mut().unwrap().has_dive_case = true;
        let (texts, _) = draw(&context, &mut app, None);
        assert!(texts.contains("Dive case above water"), "{texts}");
        // The box comes after Open.
        for _ in 0..2 {
            draw(&context, &mut app, TAB);
            draw(&context, &mut app, None);
        }
        draw(&context, &mut app, SPACE);
        let want = Want::Open("a".into(), DiveCase::AboveWater);
        assert_eq!(app.player.asked(), Some(want));
        // The next file starts with the default.
        app.open(&context, "b".into());
        let want = Want::Open("b".into(), DiveCase::Underwater);
        assert_eq!(app.player.asked(), Some(want));
    }

    #[test]
    fn the_clock_never_shows_60_seconds() {
        let times = [0.0, 9.94, 59.94, 59.96, 60.0, 3599.99];
        let shown = ["0:00.0", "0:09.9", "0:59.9", "1:00.0", "1:00.0", "60:00.0"];
        assert_eq!(times.map(clock), shown);
    }

    #[test]
    fn play_at_the_end_starts_again() {
        for (time, from) in [(2.0, 0.0), (1.0, 1.0)] {
            let (context, mut app) = (egui::Context::default(), app());
            app.player.shown().time = time;
            draw(&context, &mut app, SPACE);
            let asked = app.player.asked();
            assert!(
                matches!(asked, Some(Want::Play { time, .. }) if time == from),
                "{asked:?}"
            );
        }
    }

    #[test]
    fn an_arrow_asks_for_the_fast_picture_only_with_a_small_copy() {
        for has_small in [true, false] {
            let (context, mut app) = (egui::Context::default(), app());
            app.player.shown().media.as_mut().unwrap().has_small = has_small;
            draw(&context, &mut app, RIGHT);
            let asked = app.player.asked();
            assert!(
                matches!(asked, Some(Want::Jump { drag, .. }) if drag == has_small),
                "{asked:?}"
            );
        }
    }

    #[test]
    fn a_new_file_does_not_show_the_picture_of_the_old_file() {
        let (context, mut app) = (egui::Context::default(), app());
        // The length is known, and the first picture is not there.
        let (texts, picture) = draw(&context, &mut app, None);
        assert!(!picture && texts.contains("Opening a"), "{texts}");
        app.player.shown().error = Some("damaged".into());
        let (texts, picture) = draw(&context, &mut app, None);
        assert!(!picture && texts.contains("damaged"), "{texts}");
        app.player.shown().error = None;
        app.player.shown().picture = Some(Picture {
            width: 2,
            height: 2,
            yuv: false,
            live: None,
            data: vec![0; 16],
        });
        app.player.shown().seen = true;
        assert!(draw(&context, &mut app, None).1);
        // The GPU has the picture now.
        assert!(app.player.shown().picture.is_none());
        let (texts, picture) = draw(&context, &mut app, None);
        assert!(picture && !texts.contains("Opening"), "{texts}");
    }
}
