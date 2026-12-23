// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use adw::subclass::prelude::*;
use gtk::{gio, glib, prelude::*, CompositeTemplate};

use crate::{
    audio::RepeatMode,
    i18n::{i18n, i18n_f},
    volume_control::VolumeControl,
};

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/io/github/gp_slick_coder/Bongo/playback-control.ui")]
    pub struct PlaybackControl {
        // Template widgets
        #[template_child]
        pub start_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub center_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub end_box: TemplateChild<gtk::Box>,

        #[template_child]
        pub previous_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub play_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub next_button: TemplateChild<gtk::Button>,

        #[template_child]
        pub volume_control: TemplateChild<VolumeControl>,

        #[template_child]
        pub playlist_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub shuffle_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub repeat_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub primary_menu: TemplateChild<gio::Menu>,
        #[template_child]
        pub output_menu: TemplateChild<gio::Menu>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlaybackControl {
        const NAME: &'static str = "BongoPlaybackControl";
        type Type = super::PlaybackControl;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);

            klass.set_layout_manager_type::<gtk::BinLayout>();
            klass.set_css_name("playbackcontrol");
            klass.set_accessible_role(gtk::AccessibleRole::Group);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            VolumeControl::static_type();
            obj.init_template();
        }
    }

    impl ObjectImpl for PlaybackControl {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            self.menu_button.set_primary(true);

            // The submenus of a menu can not be template children, so this
            // one is added to the section of the ReplayGain submenu here
            let menu = self.primary_menu.get();
            let section = (0..menu.n_items())
                .filter_map(|i| menu.item_link(i, gio::MENU_LINK_SECTION))
                .find(|s| s.item_link(0, gio::MENU_LINK_SUBMENU).is_some())
                .and_downcast::<gio::Menu>();
            if let Some(section) = section {
                section.append_submenu(Some(&i18n("_Output Device")), &self.output_menu.get());
            }
        }
    }

    impl WidgetImpl for PlaybackControl {}
}

glib::wrapper! {
    pub struct PlaybackControl(ObjectSubclass<imp::PlaybackControl>)
        @extends gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible,
                    gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for PlaybackControl {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl PlaybackControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn play_button(&self) -> gtk::Button {
        self.imp().play_button.get()
    }

    pub fn repeat_button(&self) -> gtk::Button {
        self.imp().repeat_button.get()
    }

    pub fn menu_button(&self) -> gtk::MenuButton {
        self.imp().menu_button.get()
    }

    /// Fills the menu of output devices.
    ///
    /// `renderers` are the names and the unique device names; without any,
    /// `placeholder` is shown.
    pub fn set_outputs(&self, renderers: &[(String, String)], placeholder: &str) {
        let mut items = vec![(i18n("_This Computer"), Some(String::new()))];
        for (name, udn) in renderers {
            // Underscores mark the mnemonic of a menu item
            items.push((name.replace('_', "__"), Some(udn.clone())));
        }
        if renderers.is_empty() {
            items.push((placeholder.to_string(), None));
        }

        // Only touch what changed, so that an open menu stays usable
        let menu = self.imp().output_menu.get();
        for (pos, (label, udn)) in items.iter().enumerate() {
            let pos = pos as i32;
            let item = gio::MenuItem::new(Some(label), None);
            // An action that does not exist makes the item insensitive
            item.set_action_and_target_value(
                Some(udn.as_ref().map_or("win.no-output", |_| "win.output")),
                udn.as_ref().map(|u| u.to_variant()).as_ref(),
            );

            let attribute = |name: &str| {
                (pos < menu.n_items())
                    .then(|| menu.item_attribute_value(pos, name, None))
                    .flatten()
            };
            let same = attribute("label") == Some(label.to_variant())
                && attribute("target") == udn.as_ref().map(|u| u.to_variant());
            if !same {
                if pos < menu.n_items() {
                    menu.remove(pos);
                }
                menu.insert_item(pos, &item);
            }
        }
        while menu.n_items() > items.len() as i32 {
            menu.remove(menu.n_items() - 1);
        }
    }

    /// Shows the name of the active renderer on the menu button.
    pub fn set_output_name(&self, name: Option<&str>) {
        let button = self.imp().menu_button.get();
        match name {
            Some(name) => {
                button.add_css_class("suggested-action");
                button.set_tooltip_text(Some(&i18n_f("Main Menu – Playing on {}", &[name])));
            }
            None => {
                button.remove_css_class("suggested-action");
                button.set_tooltip_text(Some(&i18n("Main Menu")));
            }
        }
    }

    pub fn volume_control(&self) -> VolumeControl {
        self.imp().volume_control.get()
    }

    pub fn set_repeat_mode(&self, repeat_mode: RepeatMode) {
        let repeat_button = self.imp().repeat_button.get();
        match repeat_mode {
            RepeatMode::Consecutive => {
                repeat_button.set_icon_name("media-playlist-consecutive-symbolic");
                repeat_button.set_tooltip_text(Some(&i18n("Do Not Repeat")));
            }
            RepeatMode::RepeatAll => {
                repeat_button.set_icon_name("media-playlist-repeat-symbolic");
                repeat_button.set_tooltip_text(Some(&i18n("Repeat All Songs")));
            }
            RepeatMode::RepeatOne => {
                repeat_button.set_icon_name("media-playlist-repeat-song-symbolic");
                repeat_button.set_tooltip_text(Some(&i18n("Repeat the Current Song")));
            }
        }
    }
}
