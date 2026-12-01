use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::{gdk, glib};

use crate::{
    capture::Capture,
    gpu::GpuUpscaler,
    preview,
    render_client::RenderUpscaler,
    session::Result,
    settings::{Presentation, Preset},
    upscale::{Pixels, Upscaler},
    viewport::Viewport,
};

use super::{
    View,
    widgets::{default_screenshot_name, next_screenshot_path},
};

impl View {
    pub(super) async fn show_capture(
        self: &Rc<Self>,
        capture: Capture,
        preset: &Preset,
        logical_size: Option<(i32, i32)>,
        hide_cursor_seconds: u32,
    ) -> Result<&'static str> {
        let started = Instant::now();
        let viewport = Viewport::new(preset.layout, preset.filter);
        let mut upscaler = Upscaler::new(preset.filter)?;
        let mut render_worker = if preset.uses_render_worker() {
            viewport.require_scaled();
            let hint = if preset.render_device.is_empty() {
                crate::gpu::current_render_node(&viewport.display())
            } else {
                None
            };
            Some(RenderUpscaler::new(preset, hint)?)
        } else {
            None
        };
        let mut gpu = preset
            .filter
            .uses_gpu()
            .then(|| GpuUpscaler::new(preset.filter, preset.sharpness_f32()))
            .filter(|_| render_worker.is_none());
        viewport.update_property(&[gtk::accessible::Property::Label(&self.t("preview_image"))]);
        let mut toasts = None;
        loop {
            if let Some(error) = capture.take_error() {
                return Err(error.into());
            }
            if let Some(frame) = capture.take_frame() {
                let mut pixels = Pixels::from(frame);
                if !preset.crop.is_empty() {
                    let scale = frame_crop_scale(pixels.size, logical_size);
                    let rect = preset
                        .crop
                        .visible(pixels.size, scale)
                        .ok_or("invalid_crop")?;
                    pixels = pixels.crop(rect).ok_or("invalid_crop")?;
                }
                viewport.set_frame(preview::rgba_texture(pixels.size, &pixels.bytes)?.upcast());
                if let Some(upscaler) = &mut upscaler {
                    upscaler.set_source(pixels);
                } else if let Some(worker) = &mut render_worker {
                    worker.set_source(pixels);
                } else if let Some(gpu) = &mut gpu {
                    gpu.set_source(pixels);
                }
                if toasts.is_none() {
                    toasts = Some(self.open_preview(
                        &viewport,
                        preset.presentation != Presentation::Windowed,
                        hide_cursor_seconds,
                    )?);
                    diagnostic!("picalens portal first frame drawn");
                }
            }
            if let Some(upscaler) = &mut upscaler
                && let Some(frame) = upscaler.update(viewport.processing_size())?
            {
                viewport.set_scaled_frame(frame)?;
            }
            if let Some(upscaler) = &mut gpu {
                match upscaler.update(&viewport.display(), viewport.processing_size()) {
                    Ok(Some((source, texture))) => viewport.set_scaled_texture(source, texture),
                    Ok(None) => {}
                    Err(error) => {
                        diagnostic!("picalens preview GPU filter unavailable: {error}");
                        gpu = None;
                        viewport.clear_scaled_texture();
                        if let Some(toasts) = &toasts {
                            toasts.add_toast(adw::Toast::new(&self.t("gpu_filter_fallback")));
                        }
                    }
                }
            }
            if let Some(worker) = &mut render_worker
                && let Some(frame) = worker.update(viewport.processing_size())?
            {
                viewport.set_scaled_frame(frame)?;
            }
            if toasts.is_none() && started.elapsed() > Duration::from_secs(15) {
                return Err("no_frame".into());
            }
            glib::timeout_future(Duration::from_millis(16)).await;
        }
    }

    fn open_preview(
        self: &Rc<Self>,
        viewport: &Viewport,
        fullscreen: bool,
        hide_cursor_seconds: u32,
    ) -> Result<adw::ToastOverlay> {
        let app = self.window.application().ok_or("application shutdown")?;
        let window = adw::ApplicationWindow::builder()
            .application(&app)
            .title(self.t("backend_portal"))
            .default_width(960)
            .default_height(640)
            .build();
        let view = gtk::Overlay::builder().child(viewport).build();
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tools.add_css_class("toolbar");
        tools.set_halign(gtk::Align::Center);
        tools.set_valign(gtk::Align::Start);
        tools.set_margin_top(8);
        let fullscreen_button = self.preset_button("view-fullscreen-symbolic", "toggle_fullscreen");
        let screenshot = self.preset_button("camera-photo-symbolic", "screenshot");
        let stop = gtk::Button::with_label(&self.t("stop"));
        for button in [&fullscreen_button, &screenshot, &stop] {
            tools.append(button);
        }
        view.add_overlay(&tools);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&view));
        window.set_content(Some(&toasts));
        toasts.add_toast(adw::Toast::new(&self.t("preview_hint")));

        let idle_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let arm_hide_cursor: Rc<dyn Fn()> = Rc::new({
            let view = view.downgrade();
            let tools = tools.downgrade();
            let idle_timer = idle_timer.clone();
            move || {
                if let Some(id) = idle_timer.borrow_mut().take() {
                    id.remove();
                }
                if let Some(view) = view.upgrade() {
                    view.set_cursor(None);
                }
                if hide_cursor_seconds == 0 {
                    return;
                }
                let view = view.clone();
                let tools = tools.clone();
                let timer_slot = idle_timer.clone();
                let id = glib::timeout_add_local_once(
                    Duration::from_secs(u64::from(hide_cursor_seconds)),
                    move || {
                        timer_slot.borrow_mut().take();
                        if let Some(view) = view.upgrade() {
                            let hidden = gdk::Cursor::from_name("none", None);
                            view.set_cursor(hidden.as_ref());
                        }
                        if let Some(tools) = tools.upgrade() {
                            set_tools_visible(&tools, false);
                        }
                    },
                );
                idle_timer.borrow_mut().replace(id);
            }
        });
        arm_hide_cursor();

        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        motion.connect_motion({
            let tools = tools.downgrade();
            let arm = arm_hide_cursor.clone();
            move |_, _, y| {
                arm();
                if let Some(tools) = tools.upgrade() {
                    set_tools_visible(&tools, y <= 58.0);
                }
            }
        });
        view.add_controller(motion);
        window.connect_destroy({
            let idle_timer = idle_timer.clone();
            move |_| {
                if let Some(id) = idle_timer.borrow_mut().take() {
                    id.remove();
                }
            }
        });
        let switch = {
            let window = window.downgrade();
            move || {
                if let Some(window) = window.upgrade() {
                    if window.is_fullscreen() {
                        window.unfullscreen();
                    } else {
                        window.fullscreen();
                    }
                }
            }
        };
        fullscreen_button.connect_clicked({
            let switch = switch.clone();
            move |_| switch()
        });
        let save: Rc<dyn Fn()> = Rc::new({
            let weak = Rc::downgrade(self);
            let viewport = viewport.downgrade();
            let window = window.downgrade();
            let toasts = toasts.downgrade();
            move || {
                if let (Some(owner), Some(viewport), Some(window), Some(toasts)) = (
                    weak.upgrade(),
                    viewport.upgrade(),
                    window.upgrade(),
                    toasts.upgrade(),
                ) {
                    owner.capture_screenshot(&viewport, &window, &toasts);
                }
            }
        });
        self.preview_screenshot.replace(Some(save.clone()));
        screenshot.connect_clicked({
            let save = save.clone();
            move |_| save()
        });
        stop.connect_clicked({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(view) = weak.upgrade() {
                    view.stop("Stop button");
                }
            }
        });
        let keys = self.escape();
        window.add_controller(keys);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, _| {
            match key {
                gdk::Key::F11 => switch(),
                gdk::Key::F12 => save(),
                gdk::Key::Tab => {
                    set_tools_visible(&tools, true);
                    return glib::Propagation::Proceed;
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        window.add_controller(keys);
        window.connect_close_request({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(view) = weak.upgrade() {
                    view.stop("preview window closed");
                }
                glib::Propagation::Stop
            }
        });
        if fullscreen {
            window.fullscreen();
        }
        window.present();
        self.capture_window.replace(Some(window));
        Ok(toasts)
    }

    fn capture_screenshot(
        &self,
        viewport: &Viewport,
        window: &adw::ApplicationWindow,
        toasts: &adw::ToastOverlay,
    ) {
        let Some(image) = viewport.screenshot() else {
            return;
        };
        let configured_dir = self.settings.borrow().screenshot_dir();
        if !configured_dir.is_empty() {
            let dir = PathBuf::from(configured_dir);
            let key = if std::fs::create_dir_all(&dir).is_ok()
                && image.save_to_png(next_screenshot_path(&dir)).is_ok()
            {
                "screenshot_saved"
            } else {
                "screenshot_failed"
            };
            toasts.add_toast(adw::Toast::new(&self.t(key)));
            return;
        }
        let picker = gtk::FileDialog::builder()
            .title(self.t("screenshot"))
            .modal(true)
            .build();
        picker.set_initial_name(Some(&default_screenshot_name()));
        let window = window.clone();
        let toasts = toasts.clone();
        let locale = self.locale;
        glib::spawn_future_local(async move {
            let Ok(file) = picker.save_future(Some(&window)).await else {
                return;
            };
            let key = if let Some(path) = file.path() {
                if image.save_to_png(path).is_ok() {
                    "screenshot_saved"
                } else {
                    "screenshot_failed"
                }
            } else {
                "screenshot_failed"
            };
            toasts.add_toast(adw::Toast::new(&locale.text(key)));
        });
    }
}

fn set_tools_visible(tools: &gtk::Box, visible: bool) {
    tools.set_opacity(if visible { 1.0 } else { 0.0 });
    tools.set_can_target(visible);
}

pub(super) fn frame_crop_scale((width, height): (u32, u32), logical: Option<(i32, i32)>) -> f64 {
    let Some((lw, lh)) = logical.filter(|&(w, h)| w > 0 && h > 0) else {
        return 1.0;
    };
    let sx = f64::from(width) / f64::from(lw);
    let sy = f64::from(height) / f64::from(lh);
    if (sx - sy).abs() <= 0.05 && sx > 0.0 {
        sx
    } else {
        1.0
    }
}
