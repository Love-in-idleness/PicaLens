use std::{cell::RefCell, rc::Rc};

use adw::prelude::*;
use gtk::glib;

use crate::{
    render_client,
    session::Result,
    settings::{Crop, DEFAULT_ID, Filter, Layout, Presentation, Preset, normalize_app_id},
};

use super::{
    View,
    widgets::{combo, index},
};

impl View {
    pub(super) fn preset_name(&self, preset: &Preset) -> String {
        if preset.name.is_empty() {
            self.t("default_preset")
        } else {
            preset.name.clone()
        }
    }

    pub(super) fn reload_presets(self: &Rc<Self>) {
        while let Some(row) = self.presets.first_child() {
            self.presets.remove(&row);
        }
        let settings = self.settings.borrow();
        let ids = settings.preset_ids();
        let mut names = Vec::with_capacity(ids.len());
        for id in &ids {
            let preset = settings.preset(id);
            let name = self.preset_name(&preset);
            let mut subtitle = [
                preset.layout.id(),
                preset.filter.id(),
                preset.presentation.id(),
            ]
            .map(|key| self.t(key))
            .join(" · ");
            if preset.post_sharpen && preset.filter != Filter::Cas {
                subtitle.push_str(&format!(" + {}", self.t("post_sharpen")));
            }
            if preset.post_deband {
                subtitle.push_str(&format!(" + {}", self.t("post_deband")));
            }
            if !preset.crop.is_empty() {
                let [l, t, r, b] = preset.crop.values();
                subtitle.push_str(&format!(" · {} {l}/{t}/{r}/{b}", self.t("cropped")));
            }
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&name))
                .subtitle(subtitle)
                .build();
            let edit = self.preset_button("document-edit-symbolic", "edit");
            let copy = self.preset_button("edit-copy-symbolic", "duplicate");
            row.add_suffix(&edit);
            row.add_suffix(&copy);
            for (button, duplicate) in [(edit, false), (copy, true)] {
                button.connect_clicked({
                    let weak = Rc::downgrade(self);
                    let preset = preset.clone();
                    let id = id.clone();
                    move |_| {
                        if let Some(view) = weak.upgrade() {
                            let mut preset = preset.clone();
                            if duplicate {
                                preset.name =
                                    format!("{} ({})", view.preset_name(&preset), view.t("copy"));
                            }
                            view.edit_preset((!duplicate).then(|| id.clone()), preset);
                        }
                    }
                });
            }
            if id != DEFAULT_ID {
                let remove = self.preset_button("user-trash-symbolic", "delete");
                row.add_suffix(&remove);
                remove.connect_clicked({
                    let weak = Rc::downgrade(self);
                    let id = id.clone();
                    move |_| {
                        if let Some(view) = weak.upgrade() {
                            let result = view.settings.borrow_mut().delete("preset", &id);
                            match result {
                                Ok(()) => view.reload_presets(),
                                Err(error) => view.save_failed(error),
                            }
                        }
                    }
                });
            }
            self.presets.append(&row);
            names.push(name);
        }
        self.filling_presets.set(true);
        let selected = ids
            .iter()
            .position(|id| *id == settings.selected())
            .unwrap_or(0);
        self.chooser.set_model(Some(&gtk::StringList::new(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        )));
        self.chooser.set_selected(selected as u32);
        self.filling_presets.set(false);
        drop(settings);
        self.reload_app_rules();
        self.show_mode();
    }

    pub(super) fn reload_app_rules(self: &Rc<Self>) {
        while let Some(row) = self.app_rules.first_child() {
            self.app_rules.remove(&row);
        }
        let settings = self.settings.borrow();
        let rules = settings.app_rules();
        if rules.is_empty() {
            let empty = adw::ActionRow::builder()
                .title(self.t("no_app_rules"))
                .build();
            empty.add_css_class("dim-label");
            self.app_rules.append(&empty);
            return;
        }
        let ids = settings.preset_ids();
        for (app, preset_id) in rules {
            let preset = if ids.contains(&preset_id) {
                settings.preset(&preset_id)
            } else {
                settings.preset(DEFAULT_ID)
            };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&app))
                .subtitle(glib::markup_escape_text(&self.preset_name(&preset)))
                .build();
            let edit = self.preset_button("document-edit-symbolic", "edit");
            let remove = self.preset_button("user-trash-symbolic", "delete");
            row.add_suffix(&edit);
            row.add_suffix(&remove);
            edit.connect_clicked({
                let weak = Rc::downgrade(self);
                let app = app.clone();
                let preset_id = preset_id.clone();
                move |_| {
                    if let Some(view) = weak.upgrade() {
                        view.edit_app_rule(Some(app.clone()), preset_id.clone());
                    }
                }
            });
            remove.connect_clicked({
                let weak = Rc::downgrade(self);
                move |_| {
                    if let Some(view) = weak.upgrade() {
                        let result = view.settings.borrow_mut().remove_app_rule(&app);
                        match result {
                            Ok(()) => view.reload_app_rules(),
                            Err(error) => view.save_failed(error),
                        }
                    }
                }
            });
            self.app_rules.append(&row);
        }
    }

    pub(super) fn new_app_rule(self: &Rc<Self>) {
        let initial_preset = self.settings.borrow().selected();
        self.edit_app_rule(None, initial_preset);
    }

    #[allow(deprecated)]
    fn edit_app_rule(self: &Rc<Self>, original: Option<String>, preset_id: String) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some(&self.t("edit_app_rule")),
            None,
        );
        let group = adw::PreferencesGroup::new();
        let initial_app = original
            .clone()
            .or_else(|| self.last_app_id.borrow().clone())
            .unwrap_or_default();
        let app_entry = adw::EntryRow::builder()
            .title(self.t("app_id"))
            .text(initial_app)
            .build();
        let settings = self.settings.borrow();
        let ids = settings.preset_ids();
        let names = ids
            .iter()
            .map(|id| self.preset_name(&settings.preset(id)))
            .collect::<Vec<_>>();
        drop(settings);
        let selected = ids.iter().position(|id| *id == preset_id).unwrap_or(0);
        let preset_row = adw::ComboRow::builder()
            .title(self.t("current_preset"))
            .model(&gtk::StringList::new(
                &names.iter().map(String::as_str).collect::<Vec<_>>(),
            ))
            .selected(selected as u32)
            .build();
        let hint = gtk::Label::builder()
            .label(self.t("app_id_hint"))
            .wrap(true)
            .xalign(0.0)
            .build();
        hint.add_css_class("dim-label");
        group.add(&app_entry);
        group.add(&preset_row);
        group.add(&hint);
        dialog.set_extra_child(Some(&group));
        dialog.add_response("cancel", &self.t("cancel"));
        dialog.add_response("save", &self.t("save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        dialog.set_response_enabled("save", normalize_app_id(&app_entry.text()).is_some());
        app_entry.connect_changed({
            let dialog = dialog.downgrade();
            move |entry| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled("save", normalize_app_id(&entry.text()).is_some());
                }
            }
        });
        dialog.connect_response(Some("save"), {
            let weak = Rc::downgrade(self);
            move |_, _| {
                let Some(view) = weak.upgrade() else { return };
                let Some(normalized) = normalize_app_id(&app_entry.text()) else {
                    view.toast("invalid_app_id");
                    return;
                };
                let chosen = ids
                    .get(preset_row.selected() as usize)
                    .cloned()
                    .unwrap_or_else(|| DEFAULT_ID.into());
                let result = (|| -> Result<()> {
                    let mut settings = view.settings.borrow_mut();
                    if let Some(old) = original.as_deref()
                        && old != normalized
                    {
                        settings.remove_app_rule(old)?;
                    }
                    settings.set_app_rule(&normalized, &chosen)
                })();
                match result {
                    Ok(()) => view.reload_app_rules(),
                    Err(error) => view.save_failed(error),
                }
            }
        });
        dialog.present();
    }

    pub(super) fn preset_button(&self, icon: &str, title: &str) -> gtk::Button {
        gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(self.t(title))
            .valign(gtk::Align::Center)
            .build()
    }

    pub(super) fn new_preset(self: &Rc<Self>) {
        self.edit_preset(None, Preset::default());
    }

    #[allow(deprecated)]
    fn edit_preset(self: &Rc<Self>, id: Option<String>, preset: Preset) {
        let dialog =
            adw::MessageDialog::new(Some(&self.window), Some(&self.t("edit_preset")), None);
        let group = adw::PreferencesGroup::new();
        let name = adw::EntryRow::builder()
            .title(self.t("name"))
            .text(self.preset_name(&preset))
            .build();
        if id.is_none() && preset.name.is_empty() {
            name.set_text("");
        }
        let layout = combo(
            self.locale,
            "scaler",
            Layout::ALL.iter().map(|item| item.id()),
            index(Layout::ALL, preset.layout),
        );
        let filter = combo(
            self.locale,
            "filter",
            Filter::ALL.iter().map(|item| item.id()),
            index(Filter::ALL, preset.filter),
        );
        let mode = combo(
            self.locale,
            "mode",
            Presentation::ALL.iter().map(|item| item.id()),
            index(Presentation::ALL, preset.presentation),
        );
        let device = adw::ComboRow::builder().title(self.t("render_gpu")).build();
        device.connect_selected_item_notify(|row| {
            let title = row
                .selected_item()
                .and_downcast::<gtk::StringObject>()
                .map(|item| item.string());
            row.set_tooltip_text(title.as_deref());
        });
        let saved_device = preset.render_device.clone();
        let device_ids = Rc::new(RefCell::new(vec![String::new()]));
        let automatic = self.t("render_gpu_auto");
        let missing = self.t("render_gpu_saved");
        let model = gtk::StringList::new(&[&automatic]);
        if !saved_device.is_empty() {
            model.append(&format!("{missing} ({saved_device})"));
            device_ids.borrow_mut().push(saved_device.clone());
        }
        device.set_model(Some(&model));
        device.set_selected(u32::from(!saved_device.is_empty()));

        let sharpness = adw::SpinRow::with_range(0.0, 100.0, 5.0);
        sharpness.set_title(&self.t("filter_sharpness"));
        sharpness.set_subtitle(&self.t("filter_sharpness_hint"));
        sharpness.set_value(f64::from(preset.sharpness));

        let post_sharpen = adw::SwitchRow::builder()
            .title(self.t("post_sharpen"))
            .subtitle(self.t("post_sharpen_hint"))
            .active(preset.post_sharpen)
            .build();
        let post_deband = adw::SwitchRow::builder()
            .title(self.t("post_deband"))
            .subtitle(self.t("post_deband_hint"))
            .active(preset.post_deband)
            .build();

        let sync_gpu_controls = {
            let filter = filter.downgrade();
            let device = device.downgrade();
            let sharpness = sharpness.downgrade();
            let post_sharpen = post_sharpen.downgrade();
            let post_deband = post_deband.downgrade();
            move || {
                let (
                    Some(filter),
                    Some(device),
                    Some(sharpness),
                    Some(post_sharpen),
                    Some(post_deband),
                ) = (
                    filter.upgrade(),
                    device.upgrade(),
                    sharpness.upgrade(),
                    post_sharpen.upgrade(),
                    post_deband.upgrade(),
                )
                else {
                    return;
                };
                let selected = Filter::ALL[filter.selected() as usize];
                let gpu = selected.uses_gpu();
                device.set_visible(gpu);
                post_sharpen.set_visible(gpu && selected != Filter::Cas);
                post_deband.set_visible(gpu);
                sharpness.set_visible(
                    selected.supports_sharpness()
                        || (gpu && selected != Filter::Cas && post_sharpen.is_active()),
                );
            }
        };
        sync_gpu_controls();
        filter.connect_selected_notify({
            let sync = sync_gpu_controls.clone();
            move |_| sync()
        });
        post_sharpen.connect_active_notify({
            let sync = sync_gpu_controls.clone();
            move |_| sync()
        });
        glib::spawn_future_local({
            let device = device.downgrade();
            let ids = device_ids.clone();
            let unavailable = self.t("render_gpu_list_failed");
            async move {
                let result = render_client::devices().await;
                let Some(device) = device.upgrade() else {
                    return;
                };
                let Ok(choices) = result else {
                    device.set_subtitle(&unavailable);
                    return;
                };
                let mut ids = ids.borrow_mut();
                let selected = ids
                    .get(device.selected() as usize)
                    .cloned()
                    .unwrap_or_default();
                let new_model = gtk::StringList::new(&[&automatic]);
                ids.truncate(1);
                for item in choices {
                    new_model.append(&item.title());
                    ids.push(item.id);
                }
                if !saved_device.is_empty() && !ids.contains(&saved_device) {
                    new_model.append(&format!("{missing} ({saved_device})"));
                    ids.push(saved_device);
                }
                device.set_model(Some(&new_model));
                device.set_selected(ids.iter().position(|id| *id == selected).unwrap_or(0) as u32);
            }
        });
        group.add(&name);
        for row in [&layout, &filter, &mode] {
            group.add(row);
        }
        group.add(&device);
        group.add(&sharpness);
        group.add(&post_sharpen);
        group.add(&post_deband);
        let crop_expander = adw::ExpanderRow::builder()
            .title(self.t("crop"))
            .subtitle(self.t("crop_hint"))
            .expanded(!preset.crop.is_empty())
            .build();
        let crop_spin = |key: &str, initial: u32| {
            let row = adw::SpinRow::with_range(0.0, f64::from(Crop::MAX), 1.0);
            row.set_title(&self.t(key));
            row.set_value(f64::from(initial));
            crop_expander.add_row(&row);
            row
        };
        let crop_left = crop_spin("crop_left", preset.crop.left);
        let crop_top = crop_spin("crop_top", preset.crop.top);
        let crop_right = crop_spin("crop_right", preset.crop.right);
        let crop_bottom = crop_spin("crop_bottom", preset.crop.bottom);
        group.add(&crop_expander);
        let hint = gtk::Label::builder()
            .label(self.t("preview_only_options"))
            .wrap(true)
            .xalign(0.0)
            .build();
        hint.add_css_class("dim-label");
        group.add(&hint);
        dialog.set_extra_child(Some(&group));
        dialog.add_response("cancel", &self.t("cancel"));
        dialog.add_response("save", &self.t("save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        dialog.set_response_enabled("save", !name.text().trim().is_empty());
        name.connect_changed({
            let dialog = dialog.downgrade();
            move |name| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled("save", !name.text().trim().is_empty());
                }
            }
        });
        dialog.connect_response(Some("save"), {
            let weak = Rc::downgrade(self);
            move |_, _| {
                let Some(view) = weak.upgrade() else { return };
                let id = id
                    .clone()
                    .unwrap_or_else(|| glib::uuid_string_random().to_string());
                let name = name.text();
                let preset = Preset {
                    name: if id == DEFAULT_ID && name == view.t("default_preset") {
                        String::new()
                    } else {
                        name.trim().into()
                    },
                    layout: Layout::ALL[layout.selected() as usize],
                    filter: Filter::ALL[filter.selected() as usize],
                    presentation: Presentation::ALL[mode.selected() as usize],
                    render_device: device_ids
                        .borrow()
                        .get(device.selected() as usize)
                        .cloned()
                        .unwrap_or_default(),
                    crop: Crop::from_values([
                        crop_left.value() as u32,
                        crop_top.value() as u32,
                        crop_right.value() as u32,
                        crop_bottom.value() as u32,
                    ]),
                    sharpness: sharpness.value().round().clamp(0.0, 100.0) as u32,
                    post_sharpen: post_sharpen.is_active(),
                    post_deband: post_deband.is_active(),
                };
                let result = view.settings.borrow_mut().save_preset(&id, &preset);
                match result {
                    Ok(()) => view.reload_presets(),
                    Err(error) => view.save_failed(error),
                }
            }
        });
        dialog.present();
    }
}
