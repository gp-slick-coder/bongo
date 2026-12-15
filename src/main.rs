// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

mod application;
mod audio;
mod config;
mod cover_picture;
mod drag_overlay;
mod i18n;
mod marquee;
mod playback_control;
mod playlist_view;
mod queue_row;
mod search;
mod song_cover;
mod song_details;
mod sort;
mod utils;
mod volume_control;
mod waveform_view;
mod window;

use std::{
    env,
    path::{Path, PathBuf},
};

use config::{APPLICATION_ID, GETTEXT_PACKAGE, LOCALEDIR, PKGDATADIR, PROFILE};
use gettextrs::{bind_textdomain_codeset, bindtextdomain, setlocale, textdomain, LocaleCategory};
use gtk::{gio, glib, prelude::*};
use log::{debug, error, LevelFilter};

use self::application::Application;

/// Returns `<prefix>/share` relative to the running executable, if it looks
/// like an installed Bongo tree (`<prefix>/bin/bongo`).
///
/// This lets the same binary work wherever it is installed, e.g. in
/// `~/.local`, instead of only at the prefix chosen at build time.
fn relocated_share_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let share = exe.parent()?.parent()?.join("share");
    share
        .join("bongo")
        .join("bongo.gresource")
        .is_file()
        .then_some(share)
}

fn main() -> glib::ExitCode {
    let mut builder = pretty_env_logger::formatted_builder();
    if APPLICATION_ID.ends_with("Devel") {
        builder.filter(Some("bongo"), LevelFilter::Debug);
    } else {
        builder.filter(Some("bongo"), LevelFilter::Info);
    }
    builder.init();

    // Set up gettext translations
    debug!("Setting up locale data");
    setlocale(LocaleCategory::LcAll, "");

    let share_dir = relocated_share_dir();
    let locale_dir = share_dir
        .as_ref()
        .map(|d| d.join("locale"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| PathBuf::from(LOCALEDIR));
    debug!("Using locale directory {}", locale_dir.display());

    bindtextdomain(GETTEXT_PACKAGE, locale_dir).expect("Unable to bind the text domain");
    bind_textdomain_codeset(GETTEXT_PACKAGE, "UTF-8")
        .expect("Unable to set the text domain encoding");
    textdomain(GETTEXT_PACKAGE).expect("Unable to switch to the text domain");

    debug!("Setting up pulseaudio environment");
    let app_id = APPLICATION_ID.trim_end_matches(".Devel");
    env::set_var("PULSE_PROP_application.icon_name", app_id);
    env::set_var("PULSE_PROP_application.metadata().name", "Bongo");
    env::set_var("PULSE_PROP_media.role", "music");

    debug!("Loading resources");
    let resources = match env::var("MESON_DEVENV") {
        Err(_) => {
            let resource_path = share_dir
                .as_ref()
                .map(|d| d.join("bongo").join("bongo.gresource"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| Path::new(PKGDATADIR).join("bongo.gresource"));
            debug!("Loading {}", resource_path.display());
            gio::Resource::load(&resource_path).expect("Unable to find bongo.gresource")
        }
        Ok(_) => match env::current_exe() {
            Ok(path) => {
                let mut resource_path = path;
                resource_path.pop();
                resource_path.push("bongo.gresource");
                gio::Resource::load(&resource_path)
                    .expect("Unable to find bongo.gresource in devenv")
            }
            Err(err) => {
                error!("Unable to find the current path: {}", err);
                return glib::ExitCode::FAILURE;
            }
        },
    };
    gio::resources_register(&resources);

    debug!("Setting up application (profile: {})", &PROFILE);
    glib::set_application_name("Bongo");
    glib::set_program_name(Some("bongo"));

    gst::init().expect("Failed to initialize gstreamer");

    let ctx = glib::MainContext::default();
    let _guard = ctx.acquire().unwrap();

    Application::new().run()
}
