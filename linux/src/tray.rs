//! StatusNotifier tray icon via `libappindicator3` (GTK3).
//!
//! The Electron app has a real tray; this shell had none, so quitting meant
//! finding the pet first. The menu mirrors the in-page menu and reuses its
//! action ids, so both entry points go through one dispatcher.

use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};
use std::path::Path;
use std::rc::Rc;

/// `AppIndicatorCategory::APPLICATION_STATUS`
const CATEGORY_APPLICATION_STATUS: c_int = 0;
/// `AppIndicatorStatus::ACTIVE`
const STATUS_ACTIVE: c_int = 1;

#[link(name = "appindicator3")]
extern "C" {
    fn app_indicator_new(id: *const c_char, icon_name: *const c_char, category: c_int) -> *mut c_void;
    fn app_indicator_set_status(indicator: *mut c_void, status: c_int);
    fn app_indicator_set_icon_theme_path(indicator: *mut c_void, path: *const c_char);
    fn app_indicator_set_icon_full(indicator: *mut c_void, name: *const c_char, description: *const c_char);
    fn app_indicator_set_title(indicator: *mut c_void, title: *const c_char);
    fn app_indicator_set_menu(indicator: *mut c_void, menu: *mut gtk::ffi::GtkMenu);
}

/// A label plus the action id the shell understands.
struct Entry {
    id: &'static str,
    label: &'static str,
    kind: Kind,
}

enum Kind {
    Item,
    Check,
    Separator,
    Header,
}

const ENTRIES: &[Entry] = &[
    Entry { id: "", label: "蓝色大肥鱼 · Magpie 伴侣", kind: Kind::Header },
    Entry { id: "", label: "-", kind: Kind::Separator },
    Entry { id: "panel", label: "额度与设置…", kind: Kind::Item },
    Entry { id: "open-magpie", label: "打开 Magpie", kind: Kind::Item },
    Entry { id: "actions", label: "点播全部动作", kind: Kind::Item },
    Entry { id: "", label: "-", kind: Kind::Separator },
    Entry { id: "toggle:followTasks", label: "跟随 Magpie 请求", kind: Kind::Check },
    Entry { id: "toggle:showBulbs", label: "显示请求灯泡", kind: Kind::Check },
    Entry { id: "toggle:showQuotas", label: "显示账号额度", kind: Kind::Check },
    Entry { id: "toggle:active", label: "随机玩耍", kind: Kind::Check },
    Entry { id: "toggle:paused", label: "暂停动画", kind: Kind::Check },
    Entry { id: "toggle:locked", label: "锁定位置", kind: Kind::Check },
    Entry { id: "recenter", label: "回到屏幕内", kind: Kind::Item },
    Entry { id: "", label: "-", kind: Kind::Separator },
    Entry { id: "visibility", label: "隐藏桌宠", kind: Kind::Item },
    Entry { id: "quit", label: "退出蓝色大肥鱼", kind: Kind::Item },
];

pub struct Tray {
    checks: HashMap<&'static str, gtk::CheckMenuItem>,
    /// Set while mirroring settings into the menu: GTK emits `activate` for
    /// programmatic `set_active`, which would otherwise re-enter the action
    /// dispatcher and toggle the setting it is displaying.
    suppress: Rc<Cell<bool>>,
    visibility: gtk::MenuItem,
    // Kept alive for the process lifetime; libappindicator holds its own ref.
    _indicator: *mut c_void,
    _menu: gtk::Menu,
}

impl Tray {
    /// Build the indicator. Returns `None` when the library or a tray host is
    /// missing, in which case the in-page menu is still the way to quit.
    pub fn new(icon_directory: &Path, action: Rc<dyn Fn(&str)>) -> Option<Tray> {
        let menu = gtk::Menu::new();
        let suppress = Rc::new(Cell::new(false));
        let mut checks: HashMap<&'static str, gtk::CheckMenuItem> = HashMap::new();
        let mut visibility: Option<gtk::MenuItem> = None;

        for entry in ENTRIES {
            match entry.kind {
                Kind::Separator => menu.append(&gtk::SeparatorMenuItem::new()),
                Kind::Header => {
                    let item = gtk::MenuItem::with_label(entry.label);
                    item.set_sensitive(false);
                    menu.append(&item);
                }
                Kind::Item => {
                    let item = gtk::MenuItem::with_label(entry.label);
                    let id = entry.id.to_string();
                    let action = action.clone();
                    let suppress = suppress.clone();
                    item.connect_activate(move |_| {
                        if suppress.get() {
                            return;
                        }
                        action(&id);
                    });
                    if entry.id == "visibility" {
                        visibility = Some(item.clone());
                    }
                    menu.append(&item);
                }
                Kind::Check => {
                    let item = gtk::CheckMenuItem::with_label(entry.label);
                    let id = entry.id.to_string();
                    let action = action.clone();
                    let suppress = suppress.clone();
                    item.connect_activate(move |_| {
                        if suppress.get() {
                            return;
                        }
                        action(&id);
                    });
                    menu.append(&item);
                    checks.insert(entry.id, item);
                }
            }
        }
        menu.show_all();

        let theme_path = std::ffi::CString::new(icon_directory.to_string_lossy().as_bytes()).ok()?;
        let indicator = unsafe {
            let indicator = app_indicator_new(
                b"blue-dafeiyu\0".as_ptr() as *const c_char,
                b"tray-icon\0".as_ptr() as *const c_char,
                CATEGORY_APPLICATION_STATUS,
            );
            if indicator.is_null() {
                return None;
            }
            app_indicator_set_icon_theme_path(indicator, theme_path.as_ptr());
            let description = std::ffi::CString::new("蓝色大肥鱼").unwrap();
            let title = std::ffi::CString::new("蓝色大肥鱼").unwrap();
            app_indicator_set_icon_full(
                indicator,
                b"tray-icon\0".as_ptr() as *const c_char,
                description.as_ptr(),
            );
            app_indicator_set_title(indicator, title.as_ptr());
            let raw: *mut gtk::ffi::GtkMenu = menu.to_glib_none().0;
            app_indicator_set_menu(indicator, raw);
            app_indicator_set_status(indicator, STATUS_ACTIVE);
            indicator
        };

        Some(Tray {
            checks,
            suppress,
            visibility: visibility.unwrap_or_else(|| gtk::MenuItem::new()),
            _indicator: indicator,
            _menu: menu,
        })
    }

    /// Mirror the current settings and visibility into the menu.
    pub fn refresh(&self, checks: &[(&'static str, bool)], visible: bool) {
        self.suppress.set(true);
        for (id, state) in checks {
            if let Some(item) = self.checks.get(id) {
                item.set_active(*state);
            }
        }
        self.visibility.set_label(if visible { "隐藏桌宠" } else { "显示桌宠" });
        self.suppress.set(false);
    }
}
