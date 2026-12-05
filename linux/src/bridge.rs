//! WebKitGTK page plumbing: one WebView per window, a shared `window.pet`
//! bridge injected at document start, and JSON in both directions.

use gtk::prelude::*;
use javascriptcore::ValueExt;
use serde_json::Value;
use webkit2gtk::{
    UserContentInjectedFrames, UserContentManager, UserContentManagerExt, UserScript,
    SettingsExt, UserScriptInjectionTime, WebView, WebViewExt,
};

/// The `window.webkit.messageHandlers.<CHANNEL>` name the page posts to.
pub const CHANNEL: &str = "pet";

/// JavaScript injected before the page's own scripts: defines `window.pet`.
pub const PRELOAD: &str = include_str!("preload.js");

pub struct Page {
    pub view: WebView,
    pub manager: UserContentManager,
}

/// Build a WebView with the bridge installed and the given page loaded.
pub fn new_page(url: &str, transparent: bool) -> Page {
    let manager = UserContentManager::new();
    manager.register_script_message_handler(CHANNEL);
    let script = UserScript::new(
        PRELOAD,
        UserContentInjectedFrames::AllFrames,
        UserScriptInjectionTime::Start,
        &[],
        &[],
    );
    manager.add_script(&script);

    let view = WebView::with_user_content_manager(&manager);
    if transparent {
        view.set_background_color(&gtk::gdk::RGBA::new(0.0, 0.0, 0.0, 0.0));
    }
    if let Some(settings) = WebViewExt::settings(&view) {
        settings.set_media_playback_requires_user_gesture(false);
        settings.set_enable_media(true);
        settings.set_enable_webaudio(false);
        settings.set_javascript_can_open_windows_automatically(false);
    }
    view.set_vexpand(true);
    view.set_hexpand(true);
    view.load_uri(url);
    Page { view, manager }
}

/// Route every `window.pet` message through `handler` as parsed JSON.
pub fn on_message<F: Fn(&WebView, Value) + 'static>(page: &Page, handler: F) {
    let view = page.view.clone();
    page.manager.connect_script_message_received(Some(CHANNEL), move |_manager, result| {
        let Some(value) = result.js_value() else { return };
        let Some(text) = value.to_json(0) else { return };
        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            handler(&view, parsed);
        }
    });
}

/// Escape a JSON payload so it can be inlined into an evaluation string.
fn inline_json(payload: &Value) -> String {
    serde_json::to_string(payload)
        .unwrap_or_else(|_| "null".to_string())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Escape a JavaScript string literal.
fn js_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other if (other as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", other as u32)),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Deliver one event to the page's `window.pet` listeners.
pub fn emit(view: &WebView, channel: &str, payload: &Value) {
    let script = format!(
        "window.__petBridge && window.__petBridge.emit({}, {});",
        js_literal(channel),
        inline_json(payload)
    );
    view.evaluate_javascript(&script, None, None, None::<&gtk::gio::Cancellable>, |_result| {});
}

/// Run a fire-and-forget snippet in the page (used for diagnostics).
pub fn run(view: &WebView, script: &str) {
    view.evaluate_javascript(script, None, None, None::<&gtk::gio::Cancellable>, |_result| {});
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_payloads_are_inlined_verbatim() {
        assert_eq!(inline_json(&json!({ "a": 1, "b": "文本" })), "{\"a\":1,\"b\":\"文本\"}");
        assert_eq!(inline_json(&json!(["x", null, true])), "[\"x\",null,true]");
    }

    #[test]
    fn line_separators_never_break_the_script() {
        let payload = json!({ "text": "a\u{2028}b\u{2029}c" });
        let inlined = inline_json(&payload);
        assert!(!inlined.contains('\u{2028}'));
        assert!(inlined.contains("\\u2028"));
    }

    #[test]
    fn literals_escape_quotes_and_newlines() {
        assert_eq!(js_literal("a\"b"), "\"a\\\"b\"");
        assert_eq!(js_literal("a\nb"), "\"a\\nb\"");
        assert_eq!(js_literal("C:\\x"), "\"C:\\\\x\"");
    }
}
