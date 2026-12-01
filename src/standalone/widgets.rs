use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, glib};

use crate::{locale::Locale, settings::Theme, shortcut::DesktopShortcut};

pub(super) fn apply_theme(style: &adw::StyleManager, theme: Theme) {
    style.set_color_scheme(match theme {
        Theme::System => adw::ColorScheme::Default,
        Theme::Light => adw::ColorScheme::ForceLight,
        Theme::Dark => adw::ColorScheme::ForceDark,
    });
}

pub(super) fn index<T: PartialEq>(items: &[T], item: T) -> usize {
    items.iter().position(|value| *value == item).unwrap_or(0)
}

pub(super) fn combo<'a>(
    locale: Locale,
    title: &str,
    ids: impl IntoIterator<Item = &'a str>,
    selected: usize,
) -> adw::ComboRow {
    let labels = ids
        .into_iter()
        .map(|id| locale.text(id))
        .collect::<Vec<_>>();
    let model = gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
    adw::ComboRow::builder()
        .title(locale.text(title))
        .model(&model)
        .selected(selected as u32)
        .build()
}

pub(super) async fn update_shortcut_label(
    label: &gtk::Label,
    desktop: &DesktopShortcut,
    locale: Locale,
) {
    match desktop.label().await {
        Ok(key) => label.set_label(&key.unwrap_or_else(|| locale.text("disabled"))),
        Err(error) => {
            diagnostic!("picalens could not read desktop shortcut: {error}");
            label.set_label(&locale.text("unavailable"));
        }
    }
}

#[allow(deprecated)] // AdwMessageDialog is available with the libadwaita 1.4 minimum.
pub(super) fn edit_shortcut(
    window: &adw::ApplicationWindow,
    label: &gtk::Label,
    desktop: DesktopShortcut,
    locale: Locale,
) {
    let dialog = adw::MessageDialog::new(
        Some(window),
        Some(&locale.text("set_shortcut")),
        Some(&locale.text("shortcut_hint")),
    );
    dialog.add_response("cancel", &locale.text("cancel"));
    dialog.set_close_response("cancel");

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let dialog = dialog.downgrade();
        let label = label.clone();
        let saving = Rc::new(Cell::new(false));
        move |controller, key, _, modifiers| {
            use glib::Propagation::{Proceed, Stop};
            let Some(dialog) = dialog.upgrade() else {
                return Proceed;
            };
            if saving.get() {
                return Stop;
            }
            let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
            if key == gdk::Key::Escape && modifiers.is_empty() {
                dialog.close();
                return Stop;
            }
            if controller.current_event().is_some_and(|event| {
                event
                    .downcast_ref::<gdk::KeyEvent>()
                    .is_some_and(gdk::KeyEvent::is_modifier)
            }) {
                return Stop;
            }
            let chord = if key == gdk::Key::BackSpace && modifiers.is_empty() {
                None
            } else {
                let key = key.to_lower();
                let usable = modifiers.intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK
                        | gdk::ModifierType::META_MASK,
                ) || (gdk::Key::F1..=gdk::Key::F35).contains(&key);
                if !usable || !gtk::accelerator_valid(key, modifiers) {
                    dialog.set_body(&locale.text("shortcut_invalid"));
                    return Stop;
                }
                Some((key, modifiers))
            };

            saving.set(true);
            dialog.set_response_enabled("cancel", false);
            let saving = saving.clone();
            let desktop = desktop.clone();
            let label = label.clone();
            glib::spawn_future_local(async move {
                match desktop.save(chord).await {
                    Ok(()) => {
                        update_shortcut_label(&label, &desktop, locale).await;
                        dialog.close();
                    }
                    Err(error) => {
                        dialog.set_body(&format!(
                            "{}\n{error}",
                            locale.text("shortcut_failed")
                        ));
                        dialog.set_response_enabled("cancel", true);
                        saving.set(false);
                    }
                }
            });
            Stop
        }
    });
    dialog.add_controller(keys);
    dialog.present();
}

pub(super) struct IdleInhibitor {
    app: gtk::Application,
    cookie: u32,
}

impl IdleInhibitor {
    pub(super) fn acquire(window: &adw::ApplicationWindow) -> Option<Self> {
        let app = window.application()?;
        let cookie = app.inhibit(
            Some(window),
            gtk::ApplicationInhibitFlags::IDLE,
            Some("PicaLens window magnification"),
        );
        (cookie != 0).then_some(Self { app, cookie })
    }
}

impl Drop for IdleInhibitor {
    fn drop(&mut self) {
        self.app.uninhibit(self.cookie);
    }
}

pub(super) fn default_screenshot_name() -> String {
    let stamp = glib::DateTime::now_local()
        .and_then(|now| now.format("%Y%m%d-%H%M%S"))
        .map(String::from)
        .unwrap_or_else(|_| "capture".into());
    format!("PicaLens-{stamp}.png")
}

pub(super) fn next_screenshot_path(dir: &Path) -> PathBuf {
    let base = default_screenshot_name();
    let candidate = dir.join(&base);
    if !candidate.exists() {
        return candidate;
    }
    let stem = base.strip_suffix(".png").unwrap_or(&base);
    for suffix in 1..1000 {
        let next = dir.join(format!("{stem}-{suffix}.png"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}-{}.png", glib::uuid_string_random()))
}

#[cfg(test)]
mod tests {
    use super::{super::preview_window::frame_crop_scale, next_screenshot_path};
    use gtk::glib;

    #[test]
    fn computes_portal_crop_scale_and_unique_screenshot_paths() {
        assert!((frame_crop_scale((1200, 900), Some((800, 600))) - 1.5).abs() < 1e-6);
        assert_eq!(frame_crop_scale((800, 600), None), 1.0);
        assert_eq!(frame_crop_scale((1600, 600), Some((800, 600))), 1.0);

        let dir = std::env::temp_dir().join(glib::uuid_string_random().as_str());
        std::fs::create_dir(&dir).unwrap();
        let first = next_screenshot_path(&dir);
        assert!(
            first
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("PicaLens-")
        );
        std::fs::write(&first, b"png").unwrap();
        let second = next_screenshot_path(&dir);
        assert_ne!(first, second);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
