use std::{cell::RefCell, collections::HashMap, rc::Rc};

use futures_channel::oneshot;
use futures_util::FutureExt;
use gtk::{gio, glib, prelude::*};

use crate::{
    locale::Locale,
    session::{Result, Stop, Target},
    settings::{Layout, Preset},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Gnome,
    Cinnamon,
}

impl Shell {
    fn bus_name(self) -> &'static str {
        match self {
            Self::Gnome => "org.gnome.Shell",
            Self::Cinnamon => "org.Cinnamon",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Gnome => "/io/github/LoveInIdleness/PicaLens/Gnome",
            Self::Cinnamon => "/io/github/LoveInIdleness/PicaLens/Cinnamon",
        }
    }

    fn interface(self) -> &'static str {
        match self {
            Self::Gnome => "io.github.LoveInIdleness.PicaLens.Gnome1",
            Self::Cinnamon => "io.github.LoveInIdleness.PicaLens.Cinnamon1",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Gnome => "gnome",
            Self::Cinnamon => "cinnamon",
        }
    }

    fn unavailable(self) -> &'static str {
        match self {
            Self::Gnome => "gnome_unavailable",
            Self::Cinnamon => "cinnamon_unavailable",
        }
    }

    fn upgrade(self) -> &'static str {
        match self {
            Self::Gnome => "gnome_upgrade",
            Self::Cinnamon => "cinnamon_upgrade",
        }
    }

    fn source_lost(self) -> &'static str {
        match self {
            Self::Gnome => "gnome_source_lost",
            Self::Cinnamon => "cinnamon_source_lost",
        }
    }

    fn choose_hint(self) -> &'static str {
        match self {
            Self::Gnome => "gnome_choose_hint",
            Self::Cinnamon => "cinnamon_choose_hint",
        }
    }

    pub fn auto_label(self) -> &'static str {
        match self {
            Self::Gnome => "backend_gnome_auto",
            Self::Cinnamon => "backend_cinnamon_auto",
        }
    }

    pub fn active_label(self) -> &'static str {
        match self {
            Self::Gnome => "backend_gnome",
            Self::Cinnamon => "backend_cinnamon",
        }
    }
}

async fn call(
    conn: &gio::DBusConnection,
    shell: Shell,
    method: &str,
    arguments: Option<&glib::Variant>,
) -> std::result::Result<glib::Variant, glib::Error> {
    conn.call_future(
        Some(shell.bus_name()),
        shell.path(),
        shell.interface(),
        method,
        arguments,
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        2000,
    )
    .await
}

pub async fn available(conn: &gio::DBusConnection, shell: Shell, layout: Layout) -> Result<bool> {
    match call(conn, shell, "GetLayouts", None).await {
        Ok(layouts) => Ok(layouts
            .get::<(Vec<String>,)>()
            .is_some_and(|(layouts,)| layouts.iter().any(|item| item == layout.id()))),
        Err(error)
            if [
                gio::DBusError::ServiceUnknown,
                gio::DBusError::NameHasNoOwner,
                gio::DBusError::UnknownObject,
                gio::DBusError::UnknownInterface,
                gio::DBusError::UnknownMethod,
            ]
            .into_iter()
            .any(|kind| error.matches(kind)) =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn active_app_id(conn: &gio::DBusConnection, shell: Shell) -> Option<String> {
    let reply = call(conn, shell, "GetActiveAppId", None).await.ok()?;
    let (app,) = reply.get::<(String,)>()?;
    (!app.is_empty()).then_some(app)
}

fn options_variant(preset: &Preset, hide_cursor_seconds: u32) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    dict.insert("layout", preset.layout.id());
    dict.insert("cropLeft", preset.crop.left as i32);
    dict.insert("cropTop", preset.crop.top as i32);
    dict.insert("cropRight", preset.crop.right as i32);
    dict.insert("cropBottom", preset.crop.bottom as i32);
    dict.insert(
        "hideCursorMs",
        hide_cursor_seconds.saturating_mul(1000) as i32,
    );
    dict.end()
}

pub async fn magnify(
    conn: &gio::DBusConnection,
    shell: Shell,
    mut stop: Stop,
    preset: &Preset,
    hide_cursor_seconds: u32,
    locale: Locale,
    target: Target,
) -> Result<String> {
    let layout = preset.layout;
    let unavailable = shell.unavailable();
    let (sender, finished) = oneshot::channel::<String>();
    let sender = Rc::new(RefCell::new(Some(sender)));
    let _finished = conn.subscribe_to_signal(
        Some(shell.bus_name()),
        Some(shell.interface()),
        Some("Finished"),
        Some(shell.path()),
        None,
        gio::DBusSignalFlags::NONE,
        {
            let sender = sender.clone();
            move |signal| {
                if let Some((reason,)) = signal.parameters.get::<(String,)>()
                    && let Some(sender) = sender.borrow_mut().take()
                {
                    let _ = sender.send(reason);
                }
            }
        },
    );
    let _owner = conn.subscribe_to_signal(
        Some("org.freedesktop.DBus"),
        Some("org.freedesktop.DBus"),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some(shell.bus_name()),
        gio::DBusSignalFlags::NONE,
        move |_| {
            if let Some(sender) = sender.borrow_mut().take() {
                let _ = sender.send(unavailable.into());
            }
        },
    );
    let options = options_variant(preset, hide_cursor_seconds);
    let response = if target == Target::Active {
        match call(
            conn,
            shell,
            "StartActiveWithOptions",
            Some(&(options,).to_variant()),
        )
        .await
        {
            Err(error) if error.matches(gio::DBusError::UnknownMethod) => {
                if !preset.crop.is_empty() {
                    return Err(shell.upgrade().into());
                }
                match call(conn, shell, "StartActive", Some(&(layout.id(),).to_variant())).await {
                    Err(error) if error.matches(gio::DBusError::UnknownMethod) => {
                        return Err("active_window_backend".into());
                    }
                    result => result?,
                }
            }
            result => result?,
        }
    } else {
        let labels = [
            ("heading", "choose_window"),
            ("description", shell.choose_hint()),
            ("untitled", "gnome_untitled_window"),
            ("cancel", "cancel"),
        ]
        .into_iter()
        .map(|(key, id)| (key, locale.text(id)))
        .collect::<HashMap<_, _>>();
        match call(
            conn,
            shell,
            "StartWithOptions",
            Some(&(options, labels.clone()).to_variant()),
        )
        .await
        {
            Err(error) if error.matches(gio::DBusError::UnknownMethod) => {
                if !preset.crop.is_empty() {
                    return Err(shell.upgrade().into());
                }
                call(
                    conn,
                    shell,
                    "Start",
                    Some(&(layout.id(), labels).to_variant()),
                )
                .await?
            }
            result => result?,
        }
    };
    let (error,) = response.get::<(String,)>().ok_or(unavailable)?;
    if !error.is_empty() {
        return Err(error.into());
    }
    diagnostic!("picalens backend={} mode=interactive", shell.name());
    let reason = futures_util::select_biased! {
        reason = stop => {
            call(conn, shell, "Stop", None).await?;
            reason.unwrap_or("application shutdown").to_owned()
        }
        reason = finished.fuse() => reason?,
    };
    if reason == shell.source_lost() || reason == unavailable || reason == "invalid_crop" {
        return Err(reason.into());
    }
    Ok(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GNOME_EXTENSION: &str =
        include_str!("../gnome/picalens@love-in-idleness.github.io/extension.js");
    const GNOME_METADATA: &str =
        include_str!("../gnome/picalens@love-in-idleness.github.io/metadata.json");
    const CINNAMON_EXTENSION: &str =
        include_str!("../cinnamon/picalens@love-in-idleness.github.io/extension.js");
    const CINNAMON_METADATA: &str =
        include_str!("../cinnamon/picalens@love-in-idleness.github.io/metadata.json");

    #[test]
    fn gnome_and_cinnamon_extensions_match_rust_dbus_contract() {
        let required_methods = [
            "GetLayouts",
            "GetActiveAppId",
            "Start",
            "StartActive",
            "StartWithOptions",
            "StartActiveWithOptions",
            "Stop",
        ];
        let required_options = [
            "layout",
            "cropLeft",
            "cropTop",
            "cropRight",
            "cropBottom",
            "hideCursorMs",
        ];

        for (shell, source, metadata) in [
            (Shell::Gnome, GNOME_EXTENSION, GNOME_METADATA),
            (Shell::Cinnamon, CINNAMON_EXTENSION, CINNAMON_METADATA),
        ] {
            assert!(
                metadata.contains("\"uuid\": \"picalens@love-in-idleness.github.io\""),
                "{} metadata missing expected UUID",
                shell.name()
            );
            assert!(
                source.contains("const APP = 'io.github.LoveInIdleness.PicaLens';"),
                "{} extension missing APP constant",
                shell.name()
            );
            let expanded = source.replace("${APP}", "io.github.LoveInIdleness.PicaLens");
            assert!(
                expanded.contains(shell.path()),
                "{} extension missing D-Bus path {}",
                shell.name(),
                shell.path()
            );
            assert!(
                expanded.contains(&format!("<interface name=\"{}\">", shell.interface())),
                "{} extension missing D-Bus interface {}",
                shell.name(),
                shell.interface()
            );
            assert!(
                expanded.contains("<signal name=\"Finished\">"),
                "{} extension missing Finished signal",
                shell.name()
            );
            for method in required_methods {
                let decl = format!("<method name=\"{method}\"");
                assert!(
                    expanded.contains(&decl),
                    "{} extension missing D-Bus method {method}",
                    shell.name()
                );
            }
            for option in required_options {
                assert!(
                    expanded.contains(option),
                    "{} extension missing option key {option}",
                    shell.name()
                );
            }
        }
    }
}
