//! Native Wayland host for the DaFeiYu desktop pet.
//!
//! Same shared UI as the Electron app (`src/pet.html`, `src/pet.css`,
//! `src/pet.mjs`), rendered by WebKitGTK inside a gtk-layer-shell overlay:
//! no toplevel window, no taskbar/alt-tab entry, clicks pass through everywhere
//! the pet is not drawn, and the shell never grabs keyboard focus.
//!
//! The window is anchored to the monitor's top-left corner, so "position" is
//! the layer-shell margin the shell sets — Wayland gives clients no other way
//! to place a surface.

mod bridge;
mod layer;
mod serve;
mod tray;

use gtk::prelude::*;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dafeiyu::drag::{clamp_margin, Momentum, VelocityTracker};
use dafeiyu::magpie::{self, ActivityReader};
use dafeiyu::settings::{Settings, SIZES};

const ACTIVITY_INTERVAL_MS: u128 = 2_000;
const QUOTA_INTERVAL_MS: u128 = 30_000;
const MOMENTUM_STEP: Duration = Duration::from_millis(16);

enum Backend {
    Activity(Value),
    Quota(Value),
}

enum BackendCommand {
    RefreshQuota,
}

/// Drag and throw, tracked from GTK's pointer events.
///
/// The page cannot move a layer surface, and its own pointer events never
/// deliver the motion stream here, so the gesture lives in the shell.
struct NativeDrag {
    /// Pointer position inside the surface when the press started.
    origin: (f64, f64),
    /// Margins when the press started.
    base: (f64, f64),
    active: bool,
    tracker: VelocityTracker,
}

struct Host {
    root: PathBuf,
    origin: String,
    catalog: Value,
    settings: Settings,
    activity: Value,
    quota: Value,
    cached_quota: Option<Value>,
    window: gtk::Window,
    view: webkit2gtk::WebView,
    panel: Option<gtk::Window>,
    area: (f64, f64),
    /// Top-left offset inside the monitor, in pixels. Authoritative: GTK's
    /// `position()` reports nothing useful for a layer surface.
    position: (f64, f64),
    /// Space the compositor reserves at the monitor's left/top edges (a bar).
    /// Layer margins are measured from the monitor edge, while the pet must
    /// stay inside the usable area, so the clamp is shrunk by this much.
    inset: (f64, f64),
    content_height: Option<f64>,
    /// The size the measured `content_height` belongs to; the measurement is
    /// only allowed to grow within one size, which stops the wrap/shrink
    /// feedback loop between the dock height and the window height.
    content_height_for: Option<u32>,
    native_drag: Option<NativeDrag>,
    tray: Option<tray::Tray>,
    /// Latest pointer position inside the surface, from GTK motion events.
    pointer: (f64, f64),
    momentum: Option<Momentum>,
    commands: Sender<BackendCommand>,
}

/// Space reserved by the compositor's bars at the monitor's left/top edges.
/// Hyprland publishes it through `hyprctl monitors`; elsewhere it is 0, and the
/// pet can then be clamped against the whole monitor.
fn reserved_inset() -> (f64, f64) {
    let Ok(output) = std::process::Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return (0.0, 0.0);
    };
    if !output.status.success() {
        return (0.0, 0.0);
    }
    let Ok(monitors) = serde_json::from_slice::<Value>(&output.stdout) else { return (0.0, 0.0) };
    let Some(monitor) = monitors
        .as_array()
        .and_then(|list| list.iter().find(|monitor| monitor.get("focused").and_then(Value::as_bool) == Some(true)).or_else(|| list.first()))
    else {
        return (0.0, 0.0);
    };
    let reserved = monitor.get("reserved").and_then(Value::as_array).cloned().unwrap_or_default();
    // `reserved` is [left, top, right, bottom].
    let at = |index: usize| reserved.get(index).and_then(Value::as_f64).unwrap_or(0.0);
    (at(0).max(0.0), at(1).max(0.0))
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as i64).unwrap_or(0)
}

fn monotonic_ms() -> i64 {
    glib::monotonic_time() / 1_000
}

/// Locate the app payload: `DAFEIYU_ROOT`, else the directory holding the
/// executable, else a few parent levels (for `cargo run` from `linux/`).
fn resolve_root() -> PathBuf {
    if let Some(root) = std::env::var_os("DAFEIYU_ROOT") {
        return PathBuf::from(root);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        candidates.push(executable);
    }
    if let Ok(directory) = std::env::current_dir() {
        candidates.push(directory.join("entry"));
    }
    for candidate in candidates {
        let mut directory = candidate.parent().map(Path::to_path_buf);
        for _ in 0..4 {
            let Some(current) = directory else { break };
            if current.join("src/pet.html").is_file() && current.join("assets/catalog.json").is_file() {
                return current;
            }
            directory = current.parent().map(Path::to_path_buf);
        }
    }
    PathBuf::from(".")
}

fn window_size(settings: &Settings, content_height: Option<f64>) -> (i32, i32) {
    let base = (settings.size as f64 * 9.0 / 16.0).round() + 112.0;
    let height = match content_height {
        Some(height) => height.clamp(base - 40.0, base + 200.0),
        None => base,
    };
    (settings.size as i32, height.round() as i32)
}

fn spawn_backend(port: u16, key: String, sender: Sender<Backend>, commands: Receiver<BackendCommand>) {
    std::thread::spawn(move || {
        let mut reader = ActivityReader::new();
        let mut last_activity = -1_i64;
        let mut last_quota = -1_i64;
        loop {
            let mut force = false;
            while let Ok(command) = commands.try_recv() {
                match command {
                    BackendCommand::RefreshQuota => force = true,
                }
            }
            let now = now_ms();
            if force || last_activity < 0 || (now - last_activity) as u128 >= ACTIVITY_INTERVAL_MS {
                last_activity = now;
                if sender.send(Backend::Activity(reader.read(port, &key, now))).is_err() {
                    return;
                }
            }
            if force || last_quota < 0 || (now - last_quota) as u128 >= QUOTA_INTERVAL_MS {
                last_quota = now;
                if sender.send(Backend::Quota(magpie::read_quota(port, &key, now))).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(if force { 20 } else { 200 }));
        }
    });
}

fn menu_spec(host: &Host) -> Value {
    let toggles = [
        ("followTasks", "跟随 Magpie 请求", host.settings.follow_tasks),
        ("showBulbs", "显示请求灯泡", host.settings.show_bulbs),
        ("showQuotas", "显示账号额度", host.settings.show_quotas),
        ("active", "随机玩耍", host.settings.active),
        ("paused", "暂停动画", host.settings.paused),
        ("locked", "锁定位置", host.settings.locked),
    ];
    let mut items = vec![
        json!({ "kind": "header", "label": host.activity.get("label").and_then(Value::as_str).unwrap_or("正在读取任务状态") }),
        json!({ "kind": "separator" }),
        json!({ "id": "panel", "label": "额度与设置…" }),
        json!({ "id": "open-magpie", "label": "打开 Magpie" }),
        json!({ "id": "actions", "label": "点播全部动作" }),
        json!({ "kind": "separator" }),
    ];
    for (key, label, checked) in toggles {
        items.push(json!({ "id": format!("toggle:{key}"), "label": label, "kind": "check", "checked": checked }));
    }
    items.push(json!({ "id": "recenter", "label": "回到屏幕内" }));
    items.push(json!({ "kind": "header", "label": "大小" }));
    for size in SIZES {
        let label = match size {
            360 => "小",
            460 => "中",
            _ => "大",
        };
        items.push(json!({ "id": format!("size:{size}"), "label": label, "kind": "check",
            "checked": host.settings.size == size }));
    }
    items.push(json!({ "kind": "separator" }));
    items.push(json!({ "id": "hide", "label": if host.window.is_visible() { "隐藏桌宠" } else { "显示桌宠" } }));
    items.push(json!({ "id": "quit", "label": "退出蓝色大肥鱼" }));
    json!({ "items": items })
}

fn action_menu_spec(host: &Host) -> Value {
    let mut items = vec![json!({ "kind": "header", "label": "点播全部动作" })];
    for category in host.catalog.get("categories").and_then(Value::as_array).cloned().unwrap_or_default() {
        let Some(name) = category.get("id").and_then(Value::as_str) else { continue };
        items.push(json!({ "kind": "header", "label": name }));
        for action in category.get("actions").and_then(Value::as_array).cloned().unwrap_or_default() {
            if let Some(action) = action.as_str() {
                items.push(json!({ "id": format!("action:{action}"), "label": action }));
            }
        }
    }
    for key in ["idle", "clicks"] {
        for action in host.catalog.get(key).and_then(Value::as_array).cloned().unwrap_or_default() {
            if let Some(action) = action.as_str() {
                items.push(json!({ "id": format!("action:{action}"), "label": action }));
            }
        }
    }
    json!({ "items": items })
}

fn snapshot(host: &Host) -> Value {
    json!({
        "catalog": host.catalog,
        "settings": host.settings.to_json(),
        "activity": host.activity,
        "quota": host.quota,
    })
}

fn emit_to(_host: &Host, view: &webkit2gtk::WebView, channel: &str, payload: &Value) {
    bridge::emit(view, channel, payload);
}

fn broadcast(host: &Host, channel: &str, payload: &Value) {
    emit_to(host, &host.view, channel, payload);
    if let Some(panel) = &host.panel {
        if let Some(child) = panel.children().into_iter().find_map(|child| child.downcast::<webkit2gtk::WebView>().ok()) {
            bridge::emit(&child, channel, payload);
        }
    }
}

fn publish_origin(host: &Host) {
    let (x, y) = host.position;
    bridge::emit(&host.view, "origin", &json!({ "x": x.round() as i64, "y": y.round() as i64 }));
}

fn apply_size(host: &mut Host) {
    let (width, height) = window_size(&host.settings, host.content_height);
    host.window.resize(width, height);
    host.window.set_size_request(width, height);
    host.view.set_size_request(width, height);
    // The surface grew downwards; keep the whole pet on screen.
    let (x, y) = host.position;
    move_to(host, x, y);
}

/// The size to clamp against: the requested size and the size GTK actually
/// allocated, whichever is larger. A layer surface can lag one frame behind a
/// resize, and clamping with a stale (smaller) size would push the pet off
/// the bottom of the monitor.
fn effective_size(host: &Host) -> (f64, f64) {
    let requested = window_size(&host.settings, host.content_height);
    let allocated = host.window.size();
    (
        requested.0.max(allocated.0) as f64,
        requested.1.max(allocated.1) as f64,
    )
}

fn move_to(host: &mut Host, x: f64, y: f64) -> (i32, i32) {
    let (width, height) = effective_size(host);
    let usable = (host.area.0 - host.inset.0, host.area.1 - host.inset.1);
    let (x, y) = clamp_margin(x, y, usable.0, usable.1, width, height);
    host.position = (x as f64, y as f64);
    layer::set_position(&host.window, x, y);
    publish_origin(host);
    (x, y)
}

fn recenter(host: &mut Host) {
    let (width, height) = effective_size(host);
    let usable = (host.area.0 - host.inset.0, host.area.1 - host.inset.1);
    move_to(host, (usable.0 - width) / 2.0, (usable.1 - height) / 2.0);
}

fn persist(host: &mut Host) {
    let (x, y) = host.position;
    host.settings.set_position(x.round() as i32, y.round() as i32);
    let _ = host.settings.save();
}

fn open_magpie() {
    let candidates = [
        "magpie",
        "/usr/bin/magpie",
        "/usr/local/bin/magpie",
        "/opt/magpie/magpie",
    ];
    for candidate in candidates {
        if candidate.contains('/') {
            if std::path::Path::new(candidate).is_file() {
                let _ = std::process::Command::new(candidate).spawn();
                return;
            }
            continue;
        }
        if let Ok(path) = std::env::var("PATH") {
            for directory in path.split(':') {
                let path = Path::new(directory).join(candidate);
                if path.is_file() {
                    let _ = std::process::Command::new(path).spawn();
                    return;
                }
            }
        }
    }
}

fn show_panel(host: Rc<RefCell<Host>>) {
    let (root, origin, state) = {
        let host = host.borrow();
        (host.root.clone(), host.origin.clone(), snapshot(&host))
    };
    {
        let host_ref = host.borrow();
        if let Some(panel) = &host_ref.panel {
            panel.show_all();
            panel.present();
            return;
        }
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("蓝色大肥鱼 · 陪伴面板");
    window.set_decorated(false);
    window.set_resizable(false);
    window.set_default_size(460, 680);
    window.set_size_request(460, 680);
    window.set_app_paintable(true);
    if let Some(screen) = gtk::prelude::GtkWindowExt::screen(&window) {
        if let Some(visual) = screen.rgba_visual() {
            window.set_visual(Some(&visual));
        }
    }
    layer::init_panel(&window);
    if let Some(icon) = gtk::gdk_pixbuf::Pixbuf::from_file(root.join("assets/tray-icon.png")).ok() {
        window.set_icon(Some(&icon));
    }
    let page = bridge::new_page(&format!("{origin}/src/panel.html"), false);
    window.add(&page.view);
    {
        let host = host.clone();
        bridge::on_message(&page, move |source, message| handle_message(host.clone(), source, message));
    }
    window.connect_delete_event(|window, _event| {
        window.hide();
        gtk::glib::Propagation::Stop
    });
    window.show_all();
    let _ = state;
    host.borrow_mut().panel = Some(window);
}

fn close_menu(host: &Host) {
    bridge::emit(&host.view, "menu", &Value::Null);
}

fn start_drag(host: &Rc<RefCell<Host>>, x: f64, y: f64) {
    let mut host = host.borrow_mut();
    if host.settings.locked || host.native_drag.is_some() {
        return;
    }
    if std::env::var_os("DAFEIYU_DEBUG").is_some() {
        eprintln!("drag: press at {x:.0},{y:.0} margins {:?}", host.position);
    }
    host.momentum = None;
    host.native_drag = Some(NativeDrag {
        origin: (x, y),
        base: host.position,
        active: false,
        tracker: VelocityTracker::new(),
    });
}

fn update_drag(host: &Rc<RefCell<Host>>, x: f64, y: f64) {
    let mut host = host.borrow_mut();
    let Some(drag) = host.native_drag.as_mut() else { return };
    if !drag.active {
        if (x - drag.origin.0).hypot(y - drag.origin.1) <= 5.0 {
            return;
        }
        drag.active = true;
        if std::env::var_os("DAFEIYU_DEBUG").is_some() {
            eprintln!("drag: start at {x:.0},{y:.0}");
        }
    }
    drag.tracker.push(monotonic_ms(), x, y);
    let target = (drag.base.0 + (x - drag.origin.0), drag.base.1 + (y - drag.origin.1));
    move_to(&mut host, target.0, target.1);
}

fn finish_drag(host: &Rc<RefCell<Host>>) {
    let mut host = host.borrow_mut();
    let Some(drag) = host.native_drag.take() else { return };
    if !drag.active {
        return;
    }
    let now = monotonic_ms();
    let (vx, vy) = drag.tracker.velocity(now);
    if std::env::var_os("DAFEIYU_DEBUG").is_some() {
        eprintln!("drag: release v=({vx:.0},{vy:.0}) at {:?}", host.position);
    }
    if drag.tracker.is_recent(now) && (vx.abs() > 200.0 || vy.abs() > 200.0) {
        let (x, y) = host.position;
        host.momentum = Some(Momentum::new(x, y, vx, vy, now));
    }
    persist(&mut host);
}

/// Drag and throw. Two independent entry points, because WebKit claims button
/// sequences with its own gesture controllers on the widget: a competing
/// `GestureMultiPress` on the web view, plus the toplevel GdkWindow's own
/// button signal. Whichever sees the press starts the gesture; the other is
/// ignored while one is active. Motion arrives through the widget signal, which
/// does reach us.
fn wire_native_drag(host: &Rc<RefCell<Host>>, view: &webkit2gtk::WebView) {
    view.add_events(
        gtk::gdk::EventMask::BUTTON_PRESS_MASK
            | gtk::gdk::EventMask::BUTTON_RELEASE_MASK
            | gtk::gdk::EventMask::POINTER_MOTION_MASK,
    );

    let press = gtk::GestureMultiPress::new(view);
    press.set_button(1);
    // WebKit's own controllers claim button sequences in the bubble phase, so
    // run ours in the capture phase to see the press first.
    {
        use gtk::prelude::EventControllerExt;
        let controller: &gtk::EventController = press.upcast_ref();
        controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    }
    {
        let host = host.clone();
        press.connect_pressed(move |_gesture, _n_press, x, y| start_drag(&host, x, y));
    }
    {
        let host = host.clone();
        press.connect_released(move |_gesture, _n_press, _x, _y| finish_drag(&host));
    }

    {
        let host = host.clone();
        view.connect_motion_notify_event(move |_view, event| {
            let (x, y) = event.position();
            host.borrow_mut().pointer = (x, y);
            update_drag(&host, x, y);
            gtk::glib::Propagation::Proceed
        });
    }
}

fn refresh_tray(host: &Host) {
    let Some(tray) = &host.tray else { return };
    tray.refresh(
        &[
            ("toggle:followTasks", host.settings.follow_tasks),
            ("toggle:showBulbs", host.settings.show_bulbs),
            ("toggle:showQuotas", host.settings.show_quotas),
            ("toggle:active", host.settings.active),
            ("toggle:paused", host.settings.paused),
            ("toggle:locked", host.settings.locked),
        ],
        host.window.is_visible(),
    );
}

fn handle_menu_action(host: &Rc<RefCell<Host>>, id: &str) {
    if let Some(name) = id.strip_prefix("action:") {
        let name = name.to_string();
        broadcast(&host.borrow(), "play", &json!(name));
        return;
    }
    if let Some(key) = id.strip_prefix("toggle:") {
        let mut host = host.borrow_mut();
        let key = key.to_string();
        let current = match key.as_str() {
            "followTasks" => host.settings.follow_tasks,
            "showBulbs" => host.settings.show_bulbs,
            "showQuotas" => host.settings.show_quotas,
            "active" => host.settings.active,
            "paused" => host.settings.paused,
            _ => host.settings.locked,
        };
        if host.settings.apply(&key, &json!(!current)) {
            let settings = host.settings.to_json();
            let _ = host.settings.save();
            broadcast(&host, "settings", &settings);
            refresh_tray(&host);
        }
        return;
    }
    if let Some(size) = id.strip_prefix("size:") {
        let mut host = host.borrow_mut();
        if let Ok(size) = size.parse::<u64>() {
            if host.settings.apply("size", &json!(size)) {
                host.content_height = None;
                host.content_height_for = None;
                apply_size(&mut host);
                let settings = host.settings.to_json();
                let _ = host.settings.save();
                broadcast(&host, "settings", &settings);
                refresh_tray(&host);
            }
        }
        return;
    }
    close_menu(&host.borrow());
    match id {
        "panel" => {
            close_menu(&host.borrow());
            show_panel(host.clone());
        }
        "open-magpie" => open_magpie(),
        "actions" => {
            let spec = action_menu_spec(&host.borrow());
            bridge::emit(&host.borrow().view, "menu", &spec);
            return;
        }
        "recenter" => recenter(&mut host.borrow_mut()),
        "visibility" | "hide" => {
            let host = host.borrow();
            if host.window.is_visible() {
                host.window.hide();
            } else {
                host.window.show_all();
            }
            refresh_tray(&host);
        }
        "quit" => {
            persist(&mut host.borrow_mut());
            gtk::main_quit();
        }
        _ => {}
    }
}

fn handle_message(host: Rc<RefCell<Host>>, source: &webkit2gtk::WebView, message: Value) {
    if std::env::var_os("DAFEIYU_DEBUG").is_some() {
        eprintln!("message: {message}");
    }
    let kind = message.get("t").and_then(Value::as_str).unwrap_or("").to_string();
    match kind.as_str() {
        "play" => {
            if let Some(name) = message.get("name").and_then(Value::as_str) {
                broadcast(&host.borrow(), "play", &json!(name));
            }
        }
        "menu" => {
            let spec = menu_spec(&host.borrow());
            bridge::emit(&host.borrow().view, "menu", &spec);
        }
        "panel-close" => {
            if let Some(panel) = &host.borrow().panel {
                panel.hide();
            }
        }
        "close-menu" => {
            bridge::emit(&host.borrow().view, "menu", &Value::Null);
        }
        "menu-action" => {
            if let Some(id) = message.get("id").and_then(Value::as_str) {
                handle_menu_action(&host, id);
            }
        }
        "panel" => {
            close_menu(&host.borrow());
            show_panel(host.clone());
        }
        "quota-refresh" => {
            let host = host.borrow();
            let _ = host.commands.send(BackendCommand::RefreshQuota);
        }
        "setting" => {
            let mut host = host.borrow_mut();
            let Some(key) = message.get("key").and_then(Value::as_str).map(str::to_string) else { return };
            let value = message.get("value").cloned().unwrap_or(Value::Null);
            if host.settings.apply(&key, &value) {
                let settings = host.settings.to_json();
                if key == "size" {
                    apply_size(&mut host);
                }
                let _ = host.settings.save();
                broadcast(&host, "settings", &settings);
                refresh_tray(&host);
            }
        }
        "resize" => {
            let height = message.get("height").and_then(Value::as_f64).unwrap_or(0.0);
            let mut host = host.borrow_mut();
            if !(height > 0.0) {
                return;
            }
            let size = host.settings.size;
            let next = if host.content_height_for == Some(size) {
                host.content_height.unwrap_or(height).max(height)
            } else {
                height
            };
            if host.content_height == Some(next) && host.content_height_for == Some(size) {
                return;
            }
            host.content_height = Some(next);
            host.content_height_for = Some(size);
            apply_size(&mut host);
        }
        "rects" => {
            let rects: Vec<layer::InputRect> = message
                .get("rects")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|rect| rect.as_array())
                        .filter_map(|rect| {
                            let values: Vec<f64> = rect.iter().filter_map(Value::as_f64).collect();
                            if values.len() != 4 {
                                return None;
                            }
                            Some(layer::InputRect::new(values[0], values[1], values[2], values[3]))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let host = host.borrow();
            if std::env::var_os("DAFEIYU_NO_INPUT_REGION").is_some() {
                return;
            }
            // An empty region would make the pet completely unclickable, so a
            // page that has not measured anything yet keeps the whole surface.
            if rects.is_empty() {
                return;
            }
            if let Some(window) = host.window.window() {
                layer::set_input_region(&window, &rects);
            }
        }
        "drag-start" => {
            let pointer = host.borrow().pointer;
            start_drag(&host, pointer.0, pointer.1);
        }
        "drag-end" => finish_drag(&host),
        "ready" => {
            let host_ref = host.borrow();
            let state = snapshot(&host_ref);
            bridge::emit(source, "snapshot", &state);
            bridge::emit(source, "settings", &state["settings"]);
            bridge::emit(source, "activity", &state["activity"]);
            bridge::emit(source, "quota", &state["quota"]);
            drop(host_ref);
            publish_origin(&host.borrow());
        }
        "open-magpie" => open_magpie(),
        "open-repository" => {
            let _ = gtk::show_uri_on_window(
                None::<&gtk::Window>,
                "https://github.com/wolfvoid/magpie-DaFeiYu",
                gtk::current_event_time(),
            );
        }
        _ => {}
    }
}

fn main() {
    let root = resolve_root();
    let catalog: Value = std::fs::read_to_string(root.join("assets/catalog.json"))
        .ok()
        .and_then(|body| serde_json::from_str(&body).ok())
        .unwrap_or_else(|| json!({ "names": [], "idle": [], "clicks": [], "categories": [], "states": {} }));

    if gtk::init().is_err() {
        eprintln!("无法初始化 GTK，请在 Wayland 会话中运行。");
        std::process::exit(1);
    }
    if !layer::is_supported() {
        eprintln!(
            "当前合成器不支持 wlr-layer-shell。\n\
             该原生外壳需要支持 layer-shell 的 Wayland 合成器（Hyprland、sway、KDE 等）。\n\
             Electron 版本可以退回到 XWayland：npm start -- --ozone-platform=x11"
        );
        std::process::exit(2);
    }

    let Some(server) = serve::start(root.clone()) else {
        eprintln!("无法在 127.0.0.1 上启动本地资源服务。");
        std::process::exit(3);
    };
    let origin = server.origin.clone();

    let settings = Settings::load();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("蓝色大肥鱼");
    window.set_decorated(false);
    window.set_resizable(false);
    window.set_app_paintable(true);
    if let Some(screen) = gtk::prelude::GtkWindowExt::screen(&window) {
        if let Some(visual) = screen.rgba_visual() {
            window.set_visual(Some(&visual));
        }
    }
    // Without this the theme paints an opaque background behind the pet.
    if let Some(screen) = gtk::prelude::GtkWindowExt::screen(&window) {
        let provider = gtk::CssProvider::new();
        if provider.load_from_data(b"window, window.background { background: transparent; background-color: rgba(0,0,0,0); }").is_ok() {
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    }
    layer::init_overlay(&window);

    let page = bridge::new_page(&format!("{origin}/src/pet.html"), true);
    window.add(&page.view);

    let (width, height) = window_size(&settings, None);
    window.set_default_size(width, height);
    window.set_size_request(width, height);
    page.view.set_size_request(width, height);

    let (backend_tx, backend_rx) = channel::<Backend>();
    let (command_tx, command_rx) = channel::<BackendCommand>();
    let (left_inset, top_inset) = reserved_inset();
    let (area_x, area_y) = window
        .display()
        .primary_monitor()
        .map(|monitor| {
            let geometry = monitor.geometry();
            (geometry.width() as f64, geometry.height() as f64)
        })
        .unwrap_or((1920.0, 1080.0));

    let host = Rc::new(RefCell::new(Host {
        root: root.clone(),
        origin: origin.clone(),
        catalog,
        settings,
        activity: magpie::unknown_activity(now_ms()),
        quota: json!({ "ok": false, "windows": [], "observedAt": now_ms(), "error": "正在连接 Magpie…" }),
        cached_quota: None,
        window: window.clone(),
        view: page.view.clone(),
        panel: None,
        area: (area_x, area_y),
        position: (0.0, 0.0),
        inset: (left_inset, top_inset),
        content_height: None,
        content_height_for: None,
        native_drag: None,
        tray: None,
        pointer: (0.0, 0.0),
        momentum: None,
        commands: command_tx.clone(),
    }));

    {
        let host = host.clone();
        bridge::on_message(&page, move |source, message| handle_message(host.clone(), source, message));
    }
    wire_native_drag(&host, &page.view);

    // Initial placement: saved position, else bottom-right of the monitor.
    {
        let mut host_ref = host.borrow_mut();
        let (width, height) = window_size(&host_ref.settings, None);
        let usable = (area_x - left_inset, area_y - top_inset);
        let (x, y) = match (host_ref.settings.x, host_ref.settings.y) {
            (Some(x), Some(y)) => (x as f64, y as f64),
            _ => (usable.0 - width as f64 - 20.0, usable.1 - height as f64 - 12.0),
        };
        move_to(&mut host_ref, x, y);
    }

    window.show_all();
    window.set_keep_above(true);

    {
        let host_for_tray = host.clone();
        let action: Rc<dyn Fn(&str)> = Rc::new(move |id: &str| {
            handle_menu_action(&host_for_tray, id);
        });
        let tray = tray::Tray::new(&root.join("assets"), action);
        let mut host_ref = host.borrow_mut();
        host_ref.tray = tray;
        refresh_tray(&host_ref);
    }
    publish_origin(&host.borrow());

    let port = magpie::resolve_port();
    let key = magpie::resolve_key(std::env::var("MAGPIE_API_KEY").ok().as_deref());
    spawn_backend(port, key, backend_tx.clone(), command_rx);

    // Backend results, merged like `refreshQuota` in src/main.cjs.
    {
        let host = host.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            while let Ok(event) = backend_rx.try_recv() {
                let mut host = host.borrow_mut();
                match event {
                    Backend::Activity(activity) => {
                        host.activity = activity.clone();
                        let activity = host.activity.clone();
                        broadcast(&host, "activity", &activity);
                    }
                    Backend::Quota(quota) => {
                        let merged = if quota.get("ok").and_then(Value::as_bool) == Some(true) {
                            host.cached_quota = Some(quota.clone());
                            quota
                        } else {
                            match &host.cached_quota {
                                Some(previous) => magpie::merge_cached_quota(previous, &quota),
                                None => quota,
                            }
                        };
                        host.quota = merged.clone();
                        broadcast(&host, "quota", &merged);
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Momentum: the "throw" after a fast drag release.
    {
        let host = host.clone();
        glib::timeout_add_local(MOMENTUM_STEP, move || {
            let mut host = host.borrow_mut();
            let now = monotonic_ms();
            let (width, height) = effective_size(&host);
            let area = (host.area.0 - host.inset.0, host.area.1 - host.inset.1);
            let Some(momentum) = host.momentum.as_mut() else { return glib::ControlFlow::Continue };
            let (x, y) = momentum.step(now, area.0, area.1, width, height);
            let finished = momentum.finished(now);
            layer::set_position(&host.window, x, y);
            publish_origin(&host);
            if finished {
                host.momentum = None;
                persist(&mut host);
            }
            glib::ControlFlow::Continue
        });
    }

    window.connect_delete_event(|_window, _event| {
        gtk::main_quit();
        gtk::glib::Propagation::Stop
    });

    // Scripted smoke test: `DAFEIYU_SELFTEST=1 BlueDaFeiYu` drives the same
    // page API a pointer would, so a headless run can check the overlay.
    if std::env::var_os("DAFEIYU_SELFTEST").is_some() {
        let steps: [(u32, &str); 7] = [
            (3, "window.pet.drag('start');"),
            (5, "window.pet.drag('end');"),
            (7, "window.pet.play('凭空生花');"),
            (10, "window.pet.menu();"),
            (13, "window.pet.setting('size', 560);"),
            (15, "window.pet.panel();"),
            (21, "window.pet.setting('paused', true);"),
        ];
        for (seconds, script) in steps {
            let host = host.clone();
            let script = script.to_string();
            glib::timeout_add_seconds_local(seconds, move || {
                bridge::run(&host.borrow().view, &script);
                glib::ControlFlow::Continue
            });
        }
        // Momentum is the one path a pointer-less session cannot reach: kick it
        // directly so the timer, the margins and the stop condition run for real.
        {
            let host = host.clone();
            glib::timeout_add_seconds_local(17, move || {
                let mut host_ref = host.borrow_mut();
                let (x, y) = host_ref.position;
                let now = monotonic_ms();
                if std::env::var_os("DAFEIYU_DEBUG").is_some() {
                    eprintln!("selftest: throw from {x:.0},{y:.0}");
                }
                host_ref.momentum = Some(Momentum::new(x, y, -1200.0, -600.0, now));
                glib::ControlFlow::Continue
            });
        }
        {
            let host = host.clone();
            glib::timeout_add_seconds_local(21, move || {
                if std::env::var_os("DAFEIYU_DEBUG").is_some() {
                    eprintln!("selftest: after throw at {:?}", host.borrow().position);
                }
                glib::ControlFlow::Continue
            });
        }
        glib::timeout_add_seconds_local(26, || {
            gtk::main_quit();
            glib::ControlFlow::Continue
        });
    }

    gtk::main();
}
