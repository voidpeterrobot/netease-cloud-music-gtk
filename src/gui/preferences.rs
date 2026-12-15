//
// preferences.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//

use std::cell::RefCell;

use adw::prelude::*;
use gettextrs::gettext;
use gio::Settings;
use gtk::gio::SettingsBindFlags;
use gtk::glib::clone;
use gtk::{CompositeTemplate, glib, subclass::prelude::*, *};
use once_cell::sync::OnceCell;

use crate::audio::{OutputMode, enumerate_devices};
use crate::gui::PlayerControls;

glib::wrapper! {
    pub struct NeteaseCloudMusicGtk4Preferences(ObjectSubclass<imp::NeteaseCloudMusicGtk4Preferences>)
        @extends adw::PreferencesDialog, adw::Dialog, Widget,
        @implements Accessible, Buildable, ConstraintTarget, Native, Root, ShortcutManager;
}

impl NeteaseCloudMusicGtk4Preferences {
    pub fn new() -> Self {
        glib::Object::new()
    }

    fn setup_settings(&self) {
        let settings = Settings::new(crate::APP_ID);
        self.imp()
            .settings
            .set(settings)
            .expect("Could not set `Settings`.");
    }

    fn settings(&self) -> &Settings {
        self.imp().settings.get().expect("Could not get settings.")
    }

    fn bind_settings(&self) {
        let switch = self.imp().exit_switch.get();
        self.settings()
            .bind("exit-switch", &switch, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let mute_start_switch = self.imp().mute_start_switch.get();
        self.settings()
            .bind("mute-start", &mute_start_switch, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let not_ignore_grey_switch = self.imp().not_ignore_grey_switch.get();
        self.settings()
            .bind("not-ignore-grey", &not_ignore_grey_switch, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let entry = self.imp().proxy_entry.get();
        self.settings()
            .bind("proxy-address", &entry, "text")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let rate = self.imp().switch_rate.get();
        self.settings()
            .bind("music-rate", &rate, "selected")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let cache_clear = self.imp().cache_clear.get();
        self.settings()
            .bind("cache-clear", &cache_clear, "selected")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let desktop_lyrics = self.imp().desktop_lyrics.get();
        self.settings()
            .bind("desktop-lyrics", &desktop_lyrics, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let imp = self.imp();
        self.settings()
            .bind("output-bit-perfect", &imp.fixed_volume.get(), "active")
            .build();
        self.settings()
            .bind("output-mode", &imp.output_mode.get(), "selected")
            .flags(SettingsBindFlags::NO_SENSITIVITY)
            .mapping(|value, _| {
                let direct = OutputMode::from_str(value.str()?) == OutputMode::Direct;
                Some(u32::from(direct).to_value())
            })
            .set_mapping(|value, _| {
                let mode = match value.get::<u32>().ok()? {
                    1 => OutputMode::Direct,
                    _ => OutputMode::Auto,
                };
                Some(mode.as_str().to_variant())
            })
            .build();
    }

    pub fn set_cache_size_label(&self, size: f64, unit: String) {
        self.imp()
            .cache_clear
            .get()
            .set_property("subtitle", format!("{:.1} {}", size, unit));
    }

    pub fn bind_output_format(&self, player: &PlayerControls) {
        player
            .bind_property("output-format", &self.imp().output_format.get(), "subtitle")
            .sync_create()
            .build();
    }

    fn setup_output(&self) {
        let imp = self.imp();
        self.refresh_devices();
        imp.refresh_devices.connect_clicked(clone!(
            #[weak(rename_to = obj)]
            self,
            move |_| obj.refresh_devices()
        ));
        imp.output_mode.connect_selected_notify(clone!(
            #[weak(rename_to = obj)]
            self,
            move |_| obj.update_output_rows()
        ));
        imp.output_device.connect_selected_notify(clone!(
            #[weak(rename_to = obj)]
            self,
            move |row| {
                let ids = obj.imp().devices.borrow();
                if let Some(id) = ids.get(row.selected() as usize) {
                    obj.settings().set_string("output-device", id).unwrap();
                    obj.update_output_rows();
                }
            }
        ));
    }

    fn refresh_devices(&self) {
        let imp = self.imp();
        let devices = enumerate_devices();
        let saved = self.settings().string("output-device");
        let mut ids = vec![String::new()];
        let labels = gtk::StringList::new(&[]);
        labels.append(&gettext("Select a device"));
        for device in devices {
            labels.append(&format!("{} ({})", device.label(), device.id));
            ids.push(device.id);
        }
        let selected = ids.iter().position(|id| id == saved.as_str());
        if selected.is_none() {
            labels.splice(0, 1, &[&gettext("Saved device unavailable")]);
        }

        // 重建列表时忽略 selected 通知，避免覆盖已保存的设备。
        imp.devices.borrow_mut().clear();
        imp.output_device.set_model(Some(&labels));
        imp.output_device.set_selected(selected.unwrap_or(0) as u32);
        imp.devices.replace(ids);
        self.update_output_rows();
    }

    fn update_output_rows(&self) {
        let imp = self.imp();
        let available = imp.devices.borrow().len() > 1;
        let direct = imp.output_mode.selected() == 1;
        imp.output_group.set_description(Some(&if available {
            gettext("Output changes take effect on the next track.")
        } else {
            gettext("No ALSA playback device available. Using the system default.")
        }));
        imp.output_mode.set_sensitive(available || direct);
        imp.output_device.set_sensitive(available && direct);
        imp.fixed_volume_row
            .set_sensitive(available && direct && imp.output_device.selected() != 0);
    }
}

impl Default for NeteaseCloudMusicGtk4Preferences {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {

    use adw::subclass::prelude::*;

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/preferences.ui")]
    pub struct NeteaseCloudMusicGtk4Preferences {
        pub settings: OnceCell<Settings>,
        #[template_child]
        pub exit_switch: TemplateChild<Switch>,
        #[template_child]
        pub mute_start_switch: TemplateChild<Switch>,
        #[template_child]
        pub not_ignore_grey_switch: TemplateChild<Switch>,
        #[template_child]
        pub proxy_entry: TemplateChild<Entry>,
        #[template_child]
        pub switch_rate: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub cache_clear: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub desktop_lyrics: TemplateChild<Switch>,
        #[template_child]
        pub output_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub output_mode: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub output_device: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub refresh_devices: TemplateChild<Button>,
        #[template_child]
        pub fixed_volume_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub fixed_volume: TemplateChild<Switch>,
        #[template_child]
        pub output_format: TemplateChild<adw::ActionRow>,
        pub devices: RefCell<Vec<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NeteaseCloudMusicGtk4Preferences {
        const NAME: &'static str = "NeteaseCloudMusicGtk4Preferences";
        type Type = super::NeteaseCloudMusicGtk4Preferences;
        type ParentType = adw::PreferencesDialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for NeteaseCloudMusicGtk4Preferences {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();

            obj.setup_settings();
            obj.bind_settings();
            obj.setup_output();
        }
    }
    impl WidgetImpl for NeteaseCloudMusicGtk4Preferences {}
    impl AdwDialogImpl for NeteaseCloudMusicGtk4Preferences {}
    impl PreferencesDialogImpl for NeteaseCloudMusicGtk4Preferences {}
}
