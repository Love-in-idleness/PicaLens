use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use gtk::{gio, glib, prelude::ToVariant};

use crate::{
    gamescope::{self, Gamescope},
    native, render_client, session,
};

const EXTENSION_UUID: &str = "picalens@love-in-idleness.github.io";
const DBUS_SERVICES: &[(&str, &str)] = &[
    ("org.freedesktop.portal.Desktop", "XDG Desktop Portal"),
    ("org.kde.KWin", "KWin (Plasma)"),
    ("org.gnome.Shell", "GNOME Shell"),
    ("org.Cinnamon", "Cinnamon"),
    ("io.github.LoveInIdleness.PicaLens", "PicaLens instance"),
];

pub fn run() -> ExitCode {
    print!("{}", collect_report());
    ExitCode::SUCCESS
}

pub fn collect_report() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "PicaLens Diagnostics");
    let _ = writeln!(out, "====================");

    let exe = env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "<unknown>".into());
    let worker = render_client::worker_path();
    let worker_present = worker.is_file();
    let _ = writeln!(out, "Version:       {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(out, "Executable:    {exe}");
    let _ = writeln!(
        out,
        "Render worker: {} ({})",
        worker.display(),
        if worker_present { "found" } else { "missing" }
    );

    let _ = writeln!(out, "\nSession");
    let _ = writeln!(out, "-------");
    for key in [
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "DESKTOP_SESSION",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "XDG_RUNTIME_DIR",
        "NIRI_SOCKET",
        "HYPRLAND_INSTANCE_SIGNATURE",
    ] {
        let value = env::var(key).unwrap_or_else(|_| "<unset>".into());
        let _ = writeln!(out, "{key:28} {value}");
    }
    let _ = writeln!(out, "{:28} {}", "Detected backend mode:", detected_mode());

    let _ = writeln!(out, "\nInstalled Desktop Components");
    let _ = writeln!(out, "----------------------------");
    let user_data = glib::user_data_dir();
    let gnome_paths = [
        PathBuf::from("/usr/share/gnome-shell/extensions")
            .join(EXTENSION_UUID)
            .join("extension.js"),
        user_data
            .join("gnome-shell/extensions")
            .join(EXTENSION_UUID)
            .join("extension.js"),
    ];
    let cinnamon_paths = [
        PathBuf::from("/usr/share/cinnamon/extensions")
            .join(EXTENSION_UUID)
            .join("extension.js"),
        user_data
            .join("cinnamon/extensions")
            .join(EXTENSION_UUID)
            .join("extension.js"),
    ];
    let _ = writeln!(
        out,
        "GNOME extension:    {}",
        describe_first_existing(&gnome_paths)
    );
    let _ = writeln!(
        out,
        "Cinnamon extension: {}",
        describe_first_existing(&cinnamon_paths)
    );
    let kwin_backends = list_kwin_backends(Path::new("/usr/lib/picalens/kwin/backends"));
    let _ = writeln!(
        out,
        "KWin backends:      {}",
        if kwin_backends.is_empty() {
            "none".into()
        } else {
            kwin_backends.join(", ")
        }
    );

    let _ = writeln!(out, "\nSession D-Bus Services");
    let _ = writeln!(out, "----------------------");
    match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(bus) => {
            for &(name, label) in DBUS_SERVICES {
                let status = dbus_name_status(&bus, name);
                let _ = writeln!(out, "{label:22} {status} ({name})");
            }
        }
        Err(error) => {
            let _ = writeln!(out, "Session bus unavailable: {error}");
        }
    }

    let _ = writeln!(out, "\nGPU & Gamescope");
    let _ = writeln!(out, "---------------");
    if worker_present {
        match list_render_devices(&worker) {
            Ok(devices) if devices.is_empty() => {
                let _ = writeln!(out, "EGL/DRM render nodes: none detected");
            }
            Ok(devices) => {
                let _ = writeln!(out, "EGL/DRM render nodes:");
                for device in devices {
                    let _ = writeln!(out, "  - {device}");
                }
            }
            Err(error) => {
                let _ = writeln!(out, "EGL/DRM render nodes: probe failed ({error})");
            }
        }
    } else {
        let _ = writeln!(out, "EGL/DRM render nodes: skipped (render worker missing)");
    }

    let vk_devices = gamescope::detected_vk_devices();
    let _ = writeln!(
        out,
        "Vulkan PCI devices:   {}",
        if vk_devices.is_empty() {
            "none".into()
        } else {
            vk_devices.join(", ")
        }
    );

    match Gamescope::detect() {
        Ok(Some(gs)) => {
            let mut flags = Vec::new();
            for flag in [
                "--prefer-vk-device",
                "--hdr-enabled",
                "--adaptive-sync",
                "--immediate-flips",
                "--mangoapp",
            ] {
                if gs.has(flag) {
                    flags.push(flag);
                }
            }
            let _ = writeln!(
                out,
                "Gamescope:            available ({})",
                if flags.is_empty() {
                    "basic flags".into()
                } else {
                    flags.join(" ")
                }
            );
        }
        Ok(None) => {
            let _ = writeln!(out, "Gamescope:            not installed");
        }
        Err(error) => {
            let _ = writeln!(out, "Gamescope:            detection error ({error})");
        }
    }

    out
}

fn detected_mode() -> &'static str {
    if session::interactive_desktop_unsupported() {
        return "Interactive unsupported (Portal view-only)";
    }
    if session::desktop_matches(&["KDE", "Plasma"]) {
        return "KDE Plasma (KWin interactive / Portal fallback)";
    }
    if session::desktop_matches(&["GNOME"]) {
        return "GNOME Shell (extension interactive / Portal fallback)";
    }
    if session::desktop_matches(&["X-Cinnamon", "Cinnamon"]) {
        return "Cinnamon (extension interactive / Portal fallback)";
    }
    if let Some(desktop) = native::Desktop::current() {
        return match desktop {
            native::Desktop::Niri => "niri (native socket / Portal fallback)",
            native::Desktop::Hyprland => "Hyprland (native socket / Portal fallback)",
        };
    }
    if session::portal_desktop() {
        "Portal view-only desktop"
    } else {
        "Generic Wayland (Portal)"
    }
}

fn describe_first_existing(paths: &[PathBuf]) -> String {
    for path in paths {
        if path.is_file() {
            return format!("installed ({})", path.display());
        }
    }
    "not installed".into()
}

fn list_kwin_backends(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut versions = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.join("picalens.so").is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
        {
            versions.push(name.to_owned());
        }
    }
    versions.sort();
    versions
}

fn dbus_name_status(bus: &gio::DBusConnection, name: &str) -> &'static str {
    let reply = bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&(name,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
    );
    match reply.ok().and_then(|v| v.get::<(bool,)>()) {
        Some((true,)) => "active",
        Some((false,)) => "inactive",
        None => "error",
    }
}

fn list_render_devices(worker: &Path) -> Result<Vec<String>, String> {
    let mut child = Command::new(worker)
        .arg("--list")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing stdout".to_owned())?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        use std::io::Read;
        let mut buf = String::new();
        let mut reader = stdout;
        let _ = reader.read_to_string(&mut buf);
        let _ = tx.send(buf);
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(output) => {
            let status = child.wait().map_err(|error| error.to_string())?;
            if !status.success() {
                return Err(format!("exit status {status}"));
            }
            Ok(output
                .lines()
                .filter_map(|line| {
                    let (id, label) = line.split_once('\t')?;
                    Some(format!("{id} ({label})"))
                })
                .collect())
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err("timed out after 5s".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_structured_diagnostic_report() {
        let report = collect_report();
        assert!(report.contains("PicaLens Diagnostics"));
        assert!(report.contains(env!("CARGO_PKG_VERSION")));
        assert!(report.contains("Session"));
        assert!(report.contains("Installed Desktop Components"));
        assert!(report.contains("Session D-Bus Services"));
        assert!(report.contains("GPU & Gamescope"));
    }
}
