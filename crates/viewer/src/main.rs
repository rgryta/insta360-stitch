//! A window that shows Insta360 photos and videos as a 360-degree view, without an export.

// A release program on Windows has no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use eframe::egui::{self, Key};
use eframe::{egui_wgpu, wgpu};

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
    /// The name of the open file.
    name: Option<String>,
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
            name: None,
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
        self.resume = false;
        self.player.ask(Want::Open(file));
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
        let clock = |time: f64| format!("{}:{:04.1}", time as u64 / 60, time % 60.0);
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
        let pressed = |key| ui.input(|input| input.key_pressed(key));
        if pressed(Key::Space) {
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
        let (area, mouse) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        self.view.drag(mouse.drag_delta(), area.size());
        if mouse.hovered() {
            let wheel = ui.input(|input| input.smooth_scroll_delta().y);
            self.view.zoom((wheel / 400.0).exp());
        }
        if mouse.double_clicked() {
            self.view = View::default();
        }
        let (picture, open, error) = {
            let mut shown = self.player.shown();
            (
                shown.picture.take(),
                shown.media.is_some(),
                shown.error.clone(),
            )
        };
        if open {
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
            (None, Some(name)) if !open => format!("Opening {name}"),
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
