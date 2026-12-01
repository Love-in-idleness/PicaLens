mod presets;
mod preview_window;
mod widgets;

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use adw::prelude::*;
use futures_channel::oneshot;
use futures_util::FutureExt;
use gtk::{gdk, gio, glib};

use crate::{
    game_page::GamePage,
    gnome, kwin,
    locale::Locale,
    native,
    preview::{self, StopSender},
    session::{self, Result, Stop, Target},
    settings::{
        Filter, HIDE_CURSOR_CHOICES, Language, Layout, Presentation, Preset, Settings, Theme,
        normalize_app_id,
    },
    shortcut::{self, DesktopShortcut},
};

use self::widgets::{
    IdleInhibitor, apply_theme, combo, edit_shortcut, index, next_screenshot_path,
    update_shortcut_label,
};

const APP_ID: &str = "io.github.LoveInIdleness.PicaLens";
const HIDE_CURSOR_LABELS: &[&str] = &[
    "hide_cursor_off",
    "hide_cursor_1s",
    "hide_cursor_2s",
    "hide_cursor_3s",
    "hide_cursor_5s",
];

pub fn run() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    match args.get(1).and_then(|arg| arg.to_str()) {
        None if args.len() == 1 => {}
        Some("toggle" | "screenshot") if args.len() == 2 => {}
        Some("doctor") if args.len() == 2 => return crate::doctor::run(),
        flag => {
            let locale = Locale::new(Settings::load().language());
            let help = locale.text("cli_help");
            return if args.len() == 2 && matches!(flag, Some("-h" | "--help")) {
                println!("{help}");
                std::process::ExitCode::SUCCESS
            } else {
                diagnostic!("{help}");
                std::process::ExitCode::from(2)
            };
        }
    }

    gdk::set_allowed_backends("wayland");
    if let Err(error) = gtk::init() {
        let locale = Locale::new(Settings::load().language());
        diagnostic!("{} ({error})", locale.text("need_wayland"));
        return std::process::ExitCode::FAILURE;
    }
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let view = RefCell::new(None::<Rc<View>>);
    app.connect_command_line(move |app, command| {
        let view = view
            .borrow_mut()
            .get_or_insert_with(|| View::new(app))
            .clone();
        let arguments = command.arguments();
        if arguments.len() == 1 {
            if !view.stop("PicaLens opened") {
                view.window.present();
            }
        } else if arguments.get(1).and_then(|arg| arg.to_str()) == Some("screenshot") {
            view.trigger_screenshot();
        } else if !view.stop("toggle") {
            let target = if session::portal_desktop() {
                Target::Choose
            } else {
                Target::Active
            };
            view.start(app, target);
        }
        glib::ExitCode::SUCCESS
    });
    app.run_with_args(
        &args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>(),
    )
    .into()
}

pub(super) struct View {
    pub(super) window: adw::ApplicationWindow,
    pub(super) status: adw::ActionRow,
    pub(super) backend: adw::ActionRow,
    pub(super) launch: gtk::Button,
    pub(super) toasts: adw::ToastOverlay,
    pub(super) settings: Rc<RefCell<Settings>>,
    pub(super) locale: Locale,
    pub(super) chooser: adw::ComboRow,
    pub(super) presets: gtk::ListBox,
    pub(super) app_rules: gtk::ListBox,
    pub(super) filling_presets: Cell<bool>,
    pub(super) active: RefCell<Option<StopSender>>,
    pub(super) capture_window: RefCell<Option<adw::ApplicationWindow>>,
    pub(super) preview_screenshot: RefCell<Option<Rc<dyn Fn()>>>,
    pub(super) kwin_active: Cell<bool>,
    pub(super) last_app_id: RefCell<Option<String>>,
    pub(super) closing: Cell<bool>,
    _games: Rc<GamePage>,
}

impl View {
    fn new(app: &adw::Application) -> Rc<Self> {
        let settings = Rc::new(RefCell::new(Settings::load()));
        let locale = Locale::new(settings.borrow().language());
        let style = app.style_manager();
        let current_theme = settings.borrow().theme();
        apply_theme(&style, current_theme);
        let t = |key| locale.text(key);
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(t("app_name"))
            .default_width(850)
            .default_height(640)
            .build();
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new(&t("magnify"), &t("app_name"));
        header.set_title_widget(Some(&title));
        let nav = gtk::Button::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text(t("navigation"))
            .build();
        header.pack_start(&nav);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&stack));

        let sidebar = gtk::StackSidebar::builder().stack(&stack).build();
        let split = adw::OverlaySplitView::builder()
            .min_sidebar_width(155.0)
            .max_sidebar_width(205.0)
            .sidebar(&sidebar)
            .content(&toolbar)
            .show_sidebar(true)
            .build();
        nav.connect_clicked({
            let split = split.downgrade();
            move |_| {
                if let Some(split) = split.upgrade() {
                    split.set_show_sidebar(!split.shows_sidebar());
                }
            }
        });
        window.add_tick_callback({
            let split = split.downgrade();
            move |window, _| {
                if let Some(split) = split.upgrade() {
                    let collapsed = window.width() < 690;
                    if split.is_collapsed() != collapsed {
                        split.set_collapsed(collapsed);
                        split.set_show_sidebar(!collapsed);
                    }
                }
                glib::ControlFlow::Continue
            }
        });
        stack.connect_visible_child_name_notify({
            let split = split.downgrade();
            move |stack| {
                if let Some(page) = stack.visible_child().map(|child| stack.page(&child)) {
                    title.set_title(page.title().as_deref().unwrap_or_default());
                }
                if let Some(split) = split.upgrade()
                    && split.is_collapsed()
                {
                    split.set_show_sidebar(false);
                }
            }
        });
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));
        window.set_content(Some(&toasts));

        let home = adw::PreferencesPage::new();
        let main_group = adw::PreferencesGroup::builder()
            .title(t("open_window"))
            .build();
        let status = adw::ActionRow::builder().title(t("ready")).build();
        let launch = gtk::Button::with_label(&t("choose_window"));
        launch.add_css_class("suggested-action");
        launch.set_valign(gtk::Align::Center);
        status.add_suffix(&launch);
        main_group.add(&status);
        let chooser = adw::ComboRow::builder().title(t("current_preset")).build();
        main_group.add(&chooser);
        let backend = adw::ActionRow::builder()
            .title(t("backend"))
            .subtitle(t("backend_auto"))
            .build();
        main_group.add(&backend);
        home.add(&main_group);

        let preset_page = adw::PreferencesPage::new();
        let preset_group = adw::PreferencesGroup::builder().title(t("presets")).build();
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(t("add_preset"))
            .build();
        preset_group.set_header_suffix(Some(&add));
        let presets = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        presets.add_css_class("boxed-list");
        preset_group.add(&presets);
        preset_page.add(&preset_group);

        let app_rules_group = adw::PreferencesGroup::builder()
            .title(t("app_rules"))
            .description(t("app_rules_hint"))
            .build();
        let add_rule = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(t("add_app_rule"))
            .build();
        app_rules_group.set_header_suffix(Some(&add_rule));
        let app_rules = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        app_rules.add_css_class("boxed-list");
        app_rules_group.add(&app_rules);
        preset_page.add(&app_rules_group);

        let games = GamePage::new(&window, settings.clone(), locale);
        let options = adw::PreferencesPage::new();
        let ui = adw::PreferencesGroup::builder()
            .title(t("appearance"))
            .build();
        let theme = combo(
            locale,
            "theme",
            Theme::ALL.iter().map(|item| item.id()),
            index(Theme::ALL, current_theme),
        );
        ui.add(&theme);
        let language = combo(
            locale,
            "language",
            Language::ALL.iter().map(|item| item.id()),
            Language::ALL
                .iter()
                .position(|item| *item == settings.borrow().language())
                .unwrap_or(0),
        );
        language.set_subtitle(&t("language_restart"));
        ui.add(&language);
        options.add(&ui);

        let behavior = adw::PreferencesGroup::builder()
            .title(t("magnification_behavior"))
            .build();
        let current_hide_cursor = settings.borrow().hide_cursor_seconds();
        let hide_cursor = combo(
            locale,
            "hide_cursor",
            HIDE_CURSOR_LABELS.iter().copied(),
            index(HIDE_CURSOR_CHOICES, current_hide_cursor),
        );
        behavior.add(&hide_cursor);
        let inhibit_idle = adw::SwitchRow::builder()
            .title(t("inhibit_idle"))
            .subtitle(t("inhibit_idle_hint"))
            .active(settings.borrow().inhibit_idle())
            .build();
        behavior.add(&inhibit_idle);
        let current_shot_dir = settings.borrow().screenshot_dir();
        let screenshot_dir = adw::ActionRow::builder()
            .title(t("screenshot_dir"))
            .subtitle(if current_shot_dir.is_empty() {
                t("screenshot_ask")
            } else {
                current_shot_dir.clone()
            })
            .build();
        let choose_shot_dir = gtk::Button::with_label(&t("choose_folder"));
        choose_shot_dir.set_valign(gtk::Align::Center);
        let clear_shot_dir = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text(t("clear"))
            .valign(gtk::Align::Center)
            .visible(!current_shot_dir.is_empty())
            .build();
        screenshot_dir.add_suffix(&choose_shot_dir);
        screenshot_dir.add_suffix(&clear_shot_dir);
        behavior.add(&screenshot_dir);
        options.add(&behavior);
        let shortcuts = adw::PreferencesGroup::builder()
            .title(t("shortcuts"))
            .build();
        let toggle = adw::ActionRow::builder()
            .title(t("toggle_magnification"))
            .build();
        if let Some(desktop) = DesktopShortcut::detect() {
            let key = gtk::Label::new(None);
            key.add_css_class("dim-label");
            let edit = gtk::Button::with_label(&t("edit"));
            edit.set_valign(gtk::Align::Center);
            toggle.add_suffix(&key);
            toggle.add_suffix(&edit);
            toggle.set_activatable_widget(Some(&edit));
            edit.connect_clicked({
                let window = window.downgrade();
                let key = key.clone();
                let desktop = desktop.clone();
                move |_| {
                    if let Some(window) = window.upgrade() {
                        edit_shortcut(&window, &key, desktop.clone(), locale);
                    }
                }
            });
            glib::spawn_future_local(async move {
                update_shortcut_label(&key, &desktop, locale).await;
            });
        } else {
            toggle.set_subtitle(&t("shortcut_command_hint"));
            let command = shortcut::toggle_command().unwrap_or_else(|_| "picalens toggle".into());
            let label = gtk::Label::new(Some(&command));
            label.set_wrap(true);
            label.set_selectable(true);
            toggle.add_suffix(&label);
        }
        shortcuts.add(&toggle);
        options.add(&shortcuts);

        stack.add_titled(&home, Some("magnify"), &t("magnify"));
        stack.add_titled(&preset_page, Some("presets"), &t("presets"));
        stack.add_titled(&games.widget, Some("games"), &t("games"));
        stack.add_titled(&options, Some("settings"), &t("settings"));

        let view = Rc::new(Self {
            window,
            status,
            backend,
            launch,
            toasts,
            settings,
            locale,
            chooser,
            presets,
            app_rules,
            filling_presets: Cell::new(false),
            active: RefCell::new(None),
            capture_window: RefCell::new(None),
            preview_screenshot: RefCell::new(None),
            kwin_active: Cell::new(false),
            last_app_id: RefCell::new(None),
            closing: Cell::new(false),
            _games: games,
        });
        view.reload_presets();
        for (button, handler) in [
            (add, Self::new_preset as fn(&Rc<Self>)),
            (add_rule, Self::new_app_rule as fn(&Rc<Self>)),
            (view.launch.clone(), Self::launch),
        ] {
            button.connect_clicked({
                let weak = Rc::downgrade(&view);
                move |_| {
                    if let Some(view) = weak.upgrade() {
                        handler(&view);
                    }
                }
            });
        }
        view.chooser.connect_selected_notify({
            let weak = Rc::downgrade(&view);
            move |row| {
                let Some(view) = weak.upgrade() else { return };
                if view.filling_presets.get() {
                    return;
                }
                let id = view
                    .settings
                    .borrow()
                    .preset_ids()
                    .get(row.selected() as usize)
                    .cloned();
                if let Some(id) = id {
                    let result = view.settings.borrow_mut().select(&id);
                    if let Err(error) = result {
                        view.save_failed(error);
                        view.reload_presets();
                    }
                }
                view.show_mode();
            }
        });
        language.connect_selected_notify({
            let weak = Rc::downgrade(&view);
            move |row| {
                let Some(view) = weak.upgrade() else { return };
                if let Some(&language) = Language::ALL.get(row.selected() as usize) {
                    let result = view.settings.borrow_mut().set_language(language);
                    match result {
                        Ok(()) => view.toast("language_restart"),
                        Err(error) => view.save_failed(error),
                    }
                }
            }
        });
        theme.connect_selected_notify({
            let weak = Rc::downgrade(&view);
            move |row| {
                let (Some(view), Some(&theme)) =
                    (weak.upgrade(), Theme::ALL.get(row.selected() as usize))
                else {
                    return;
                };
                let saved = view.settings.borrow().theme();
                if theme == saved {
                    return;
                }
                let result = view.settings.borrow_mut().set_theme(theme);
                match result {
                    Ok(()) => apply_theme(&style, theme),
                    Err(error) => {
                        row.set_selected(index(Theme::ALL, saved) as u32);
                        view.save_failed(error);
                    }
                }
            }
        });
        hide_cursor.connect_selected_notify({
            let weak = Rc::downgrade(&view);
            move |row| {
                let (Some(view), Some(&seconds)) = (
                    weak.upgrade(),
                    HIDE_CURSOR_CHOICES.get(row.selected() as usize),
                ) else {
                    return;
                };
                let saved = view.settings.borrow().hide_cursor_seconds();
                if seconds == saved {
                    return;
                }
                let result = view.settings.borrow_mut().set_hide_cursor_seconds(seconds);
                if let Err(error) = result {
                    row.set_selected(index(HIDE_CURSOR_CHOICES, saved) as u32);
                    view.save_failed(error);
                }
            }
        });
        inhibit_idle.connect_active_notify({
            let weak = Rc::downgrade(&view);
            move |row| {
                let Some(view) = weak.upgrade() else { return };
                let active = row.is_active();
                if active == view.settings.borrow().inhibit_idle() {
                    return;
                }
                let result = view.settings.borrow_mut().set_inhibit_idle(active);
                if let Err(error) = result {
                    row.set_active(!active);
                    view.save_failed(error);
                }
            }
        });
        choose_shot_dir.connect_clicked({
            let weak = Rc::downgrade(&view);
            let row = screenshot_dir.downgrade();
            let clear = clear_shot_dir.downgrade();
            move |_| {
                let Some(view) = weak.upgrade() else { return };
                let picker = gtk::FileDialog::builder()
                    .title(view.t("screenshot_dir"))
                    .modal(true)
                    .build();
                let current = view.settings.borrow().screenshot_dir();
                if !current.is_empty() {
                    picker.set_initial_folder(Some(&gio::File::for_path(current)));
                }
                let window = view.window.clone();
                let row = row.clone();
                let clear = clear.clone();
                glib::spawn_future_local(async move {
                    let Ok(folder) = picker.select_folder_future(Some(&window)).await else {
                        return;
                    };
                    let Some(path) = folder.path() else { return };
                    let Some(text) = path.to_str() else { return };
                    let result = view.settings.borrow_mut().set_screenshot_dir(text);
                    match result {
                        Ok(()) => {
                            if let Some(row) = row.upgrade() {
                                row.set_subtitle(text);
                            }
                            if let Some(clear) = clear.upgrade() {
                                clear.set_visible(true);
                            }
                        }
                        Err(error) => view.save_failed(error),
                    }
                });
            }
        });
        clear_shot_dir.connect_clicked({
            let weak = Rc::downgrade(&view);
            let row = screenshot_dir.downgrade();
            move |button| {
                let Some(view) = weak.upgrade() else { return };
                let result = view.settings.borrow_mut().set_screenshot_dir("");
                match result {
                    Ok(()) => {
                        if let Some(row) = row.upgrade() {
                            row.set_subtitle(&view.t("screenshot_ask"));
                        }
                        button.set_visible(false);
                    }
                    Err(error) => view.save_failed(error),
                }
            }
        });
        view.window.connect_close_request({
            let weak = Rc::downgrade(&view);
            move |window| {
                if let Some(view) = weak.upgrade() {
                    view.closing.set(true);
                    if !view.stop("window closed")
                        && let Some(app) = window.application()
                    {
                        app.quit();
                    }
                }
                window.set_visible(false);
                glib::Propagation::Stop
            }
        });
        view.window.add_controller(view.escape());
        view
    }

    pub(super) fn t(&self, key: &str) -> String {
        self.locale.text(key)
    }

    pub(super) fn toast(&self, key: &str) {
        self.toasts.add_toast(adw::Toast::new(&self.t(key)));
    }

    pub(super) fn save_failed(&self, error: Box<dyn std::error::Error>) {
        diagnostic!("picalens could not save settings: {error}");
        self.toast("save_failed");
    }

    fn active_preset(&self) -> Preset {
        let settings = self.settings.borrow();
        settings.preset(&settings.selected())
    }

    pub(super) fn show_mode(&self) {
        let preset = self.active_preset();
        let preview_only = portal_required(&preset);
        let desktop = native::Desktop::current();
        let key = if !preview_only && session::interactive_desktop_unsupported() {
            "desktop_interactive_unsupported"
        } else if interactive_gpu(&preset) {
            "backend_gpu_auto"
        } else if preview_only {
            "backend_portal"
        } else if is_plasma() {
            "backend_auto"
        } else if let Some(shell) = active_shell() {
            shell.auto_label()
        } else if preset.layout == Layout::Fit && desktop.is_some() {
            "backend_native_auto"
        } else {
            "backend_portal"
        };
        self.backend.set_subtitle(&self.t(key));
    }

    fn launch(self: &Rc<Self>) {
        if !self.stop("Stop button")
            && let Some(app) = self.window.application()
        {
            self.start(&app, Target::Choose);
        }
    }

    pub(super) fn escape(self: &Rc<Self>) -> gtk::EventControllerKey {
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let weak = Rc::downgrade(self);
            move |_, key, _, _| {
                if key == gdk::Key::Escape && weak.upgrade().is_some_and(|view| view.stop("Escape"))
                {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
        });
        keys
    }

    fn start(self: &Rc<Self>, app: &impl IsA<gio::Application>, target: Target) {
        let fallback_preset = self.active_preset();
        let inhibit = self.settings.borrow().inhibit_idle();
        let (sender, receiver) = oneshot::channel();
        self.active
            .replace(Some(Rc::new(RefCell::new(Some(sender)))));
        self.status.set_tooltip_text(None);
        self.status.set_title(&self.t(match target {
            Target::Active => "starting_active_window",
            Target::Choose => "select_window",
        }));
        self.launch.set_label(&self.t("cancel"));
        let hold = app.hold();
        let idle = inhibit.then(|| IdleInhibitor::acquire(&self.window));
        let view = self.clone();
        let signals = [libc::SIGINT, libc::SIGTERM].map(|signal| {
            let weak = Rc::downgrade(self);
            glib::source::unix_signal_add_local(signal, move || {
                if let Some(view) = weak.upgrade() {
                    view.closing.set(true);
                    view.stop("termination signal");
                }
                glib::ControlFlow::Continue
            })
        });
        glib::spawn_future_local(async move {
            let _hold = hold;
            let _idle = idle;
            let preset = if target == Target::Active {
                view.resolve_active_preset().await.unwrap_or(fallback_preset)
            } else {
                fallback_preset
            };
            let result = view.magnify(receiver, &preset, target).await;
            for signal in signals {
                signal.remove();
            }
            view.active.borrow_mut().take();
            view.reset(result, target);
        });
    }

    async fn resolve_active_preset(&self) -> Option<Preset> {
        let conn = self.window.application()?.dbus_connection()?;
        let app_id = if is_plasma() {
            let _ = kwin::discover().await;
            kwin::active_app_id(&conn).await
        } else if let Some(shell) = active_shell() {
            gnome::active_app_id(&conn, shell).await
        } else {
            None
        }?;
        let normalized = normalize_app_id(&app_id)?;
        self.last_app_id.replace(Some(normalized.clone()));
        let settings = self.settings.borrow();
        let preset_id = settings.preset_for_app(&normalized)?;
        diagnostic!("picalens matched app={normalized} preset={preset_id}");
        Some(settings.preset(&preset_id))
    }

    fn trigger_screenshot(&self) {
        if let Some(capture) = self.preview_screenshot.borrow().clone() {
            capture();
            return;
        }
        if !self.kwin_active.get() {
            return;
        }
        let Some(conn) = self
            .window
            .application()
            .and_then(|app| app.dbus_connection())
        else {
            return;
        };
        let dir = self.auto_screenshot_dir();
        glib::spawn_future_local(async move {
            if let Err(error) = std::fs::create_dir_all(&dir) {
                diagnostic!("picalens could not create screenshot directory: {error}");
                return;
            }
            let path = next_screenshot_path(&dir);
            match kwin::capture_screenshot(&conn, &path).await {
                Ok(true) => diagnostic!("picalens requested screenshot path={}", path.display()),
                Ok(false) => diagnostic!("picalens screenshot unavailable"),
                Err(error) => diagnostic!("picalens screenshot failed: {error}"),
            }
        });
    }

    fn auto_screenshot_dir(&self) -> PathBuf {
        let configured = self.settings.borrow().screenshot_dir();
        if !configured.is_empty() {
            return PathBuf::from(configured);
        }
        glib::user_special_dir(glib::UserDirectory::Pictures)
            .unwrap_or_else(glib::home_dir)
            .join("PicaLens")
    }

    pub(super) fn stop(&self, reason: &'static str) -> bool {
        if let Some(stop) = self.active.borrow().as_ref() {
            preview::request_stop(stop, reason);
            true
        } else {
            false
        }
    }

    async fn magnify(
        self: &Rc<Self>,
        mut stop: Stop,
        preset: &Preset,
        target: Target,
    ) -> Result<String> {
        let interactive_gpu = interactive_gpu(preset);
        if interactive_gpu && preset.layout == Layout::Integer {
            return Err("interactive_filter_unavailable".into());
        }
        let preview_only = portal_required(preset);
        let render_worker = preset.uses_render_worker();
        if render_worker && !preview_only && !is_plasma() {
            return Err("interactive_gpu_backend".into());
        }
        if !preview_only && session::interactive_desktop_unsupported() {
            return Err("desktop_interactive_unsupported".into());
        }
        let desktop = native::Desktop::current();
        if !preview_only
            && !render_worker
            && preset.layout == Layout::Fit
            && let Some(desktop) = desktop
        {
            if !preset.crop.is_empty() {
                return Err("interactive_crop_unavailable".into());
            }
            let backend = futures_util::select_biased! {
                reason = stop => return Ok(reason.unwrap_or("application shutdown").into()),
                backend = native::discover(desktop, preset.filter).fuse() => backend,
            };
            if let Some(backend) = backend {
                self.backend.set_subtitle(&self.t(desktop.label()));
                self.window.set_visible(false);
                return native::magnify(backend, stop, preset.filter).await;
            }
        }
        let hide_cursor_seconds = self.settings.borrow().hide_cursor_seconds();
        let needs_portal = preview_only || session::portal_desktop();
        if needs_portal && target == Target::Active && !interactive_gpu {
            return Err("active_window_preset".into());
        }
        let conn = self
            .window
            .application()
            .and_then(|app| app.dbus_connection());
        if !needs_portal {
            let needs_kwin_worker = kwin_needs_render_worker(preset);
            let backend = futures_util::select_biased! {
                reason = stop => return Ok(reason.unwrap_or("application shutdown").into()),
                backend = async {
                    let Some(backend) = kwin::discover().await? else { return Ok::<_, Box<dyn std::error::Error>>(None) };
                    if needs_kwin_worker && !kwin::supports_render_worker(&backend).await? {
                        return Err("interactive_gpu_backend".into());
                    }
                    if !kwin::supports_filter(&backend, preset.filter).await? {
                        return Err("interactive_filter_unavailable".into());
                    }
                    if kwin::supports_layout(&backend, preset.layout).await? { Ok(Some(backend)) } else { Err("kwin_upgrade".into()) }
                }.fuse() => backend,
            }?;
            if let Some(backend) = backend {
                self.backend.set_subtitle(&self.t("backend_kwin"));
                let active = if target == Target::Active {
                    Some(conn.as_ref().ok_or("active_window_backend")?)
                } else {
                    self.window.set_visible(false);
                    None
                };
                self.kwin_active.set(true);
                let result = kwin::magnify(backend, stop, preset, hide_cursor_seconds, active).await;
                self.kwin_active.set(false);
                return result;
            }
        }
        if render_worker && interactive_gpu {
            return Err("interactive_gpu_backend".into());
        }
        if interactive_gpu {
            return Err("interactive_filter_unavailable".into());
        }
        if !needs_portal
            && let Some(shell) = active_shell()
            && let Some(conn) = conn.as_ref()
        {
            let available = futures_util::select_biased! {
                reason = stop => return Ok(reason.unwrap_or("application shutdown").into()),
                supported = gnome::available(conn, shell, preset.layout).fuse() => supported,
            }?;
            if available {
                self.backend.set_subtitle(&self.t(shell.active_label()));
                if target == Target::Choose {
                    self.window.set_visible(false);
                }
                return gnome::magnify(
                    conn,
                    shell,
                    stop,
                    preset,
                    hide_cursor_seconds,
                    self.locale,
                    target,
                )
                .await;
            }
        }
        if target == Target::Active {
            return Err("active_window_backend".into());
        }
        if !preview_only && (active_shell().is_some() || matches!(desktop, Some(native::Desktop::Niri))) {
            return Err("desktop_interactive_unsupported".into());
        }
        self.backend.set_subtitle(&self.t("backend_portal"));
        self.window.set_visible(false);
        diagnostic!("picalens backend=portal mode=view-only");
        session::capture_window(None, stop, |capture, size| {
            self.show_capture(capture, preset, size, hide_cursor_seconds)
        })
        .await
        .map(str::to_owned)
    }

    fn reset(&self, result: Result<String>, target: Target) {
        self.preview_screenshot.borrow_mut().take();
        self.kwin_active.set(false);
        let preview = self.capture_window.take();
        let showed_preview = preview.is_some();
        if let Some(window) = preview {
            window.destroy();
        }
        self.launch.set_label(&self.t("choose_window"));
        let mut show_controls = target == Target::Choose;
        match result {
            Ok(reason) => {
                diagnostic!("picalens stopped: {reason}");
                let key = if reason == session::PORTAL_CLOSED && !showed_preview {
                    "portal_closed_before_frame"
                } else {
                    "ready"
                };
                self.status.set_title(&self.t(key));
                if reason == native::FINISHED {
                    // The compositor may have just transferred focus to a modal window.
                    show_controls = false;
                } else {
                    show_controls |= reason == "PicaLens opened";
                }
            }
            Err(error) => {
                diagnostic!("picalens stopped: {error}");
                let error = error.to_string();
                let key = match error.as_str() {
                    "no_frame"
                    | "window_portal_unavailable"
                    | "portal_non_window"
                    | "kwin_upgrade"
                    | "gnome_unavailable"
                    | "gnome_no_windows"
                    | "gnome_source_lost"
                    | "gnome_upgrade"
                    | "cinnamon_unavailable"
                    | "cinnamon_no_windows"
                    | "cinnamon_source_lost"
                    | "cinnamon_upgrade"
                    | "native_backend_lost"
                    | "native_backend_busy"
                    | "desktop_interactive_unsupported"
                    | "interactive_filter_unavailable"
                    | "interactive_gpu_backend"
                    | "render_gpu_missing"
                    | "render_gpu_driver"
                    | "render_size"
                    | "render_worker_failed"
                    | "no_active_window"
                    | "active_window_preset"
                    | "active_window_backend"
                    | "invalid_crop"
                    | "interactive_crop_unavailable" => error.as_str(),
                    _ => "magnify_failed",
                };
                self.status.set_title(&self.t(key));
                self.status.set_tooltip_text(Some(&error));
                show_controls = true;
            }
        }
        self.show_mode();
        if self.closing.get() {
            if let Some(app) = self.window.application() {
                app.quit();
            }
        } else if show_controls {
            self.window.present();
        }
    }
}

fn portal_required(preset: &Preset) -> bool {
    preset.presentation != Presentation::Fullscreen
        || preset.layout == Layout::Integer
        || (preset.filter != Filter::Linear && !preset.filter.uses_gpu())
}

fn interactive_gpu(preset: &Preset) -> bool {
    preset.presentation == Presentation::Fullscreen && preset.filter.uses_gpu()
}

fn kwin_needs_render_worker(preset: &Preset) -> bool {
    matches!(preset.filter, Filter::Xbrz | Filter::Anime4k) || !preset.render_device.is_empty()
}

fn active_shell() -> Option<gnome::Shell> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    for entry in desktop.split(':') {
        if entry.eq_ignore_ascii_case("GNOME") {
            return Some(gnome::Shell::Gnome);
        }
        if entry.eq_ignore_ascii_case("X-Cinnamon") || entry.eq_ignore_ascii_case("Cinnamon") {
            return Some(gnome::Shell::Cinnamon);
        }
    }
    None
}

fn is_plasma() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .any(|desktop| {
            ["KDE", "Plasma"]
                .iter()
                .any(|name| desktop.eq_ignore_ascii_case(name))
        })
}
