//! Rust port of `src/magpie.mjs` / `src/magpie.cjs`.
//!
//! Everything here is a straight port of the JavaScript implementation so the
//! native shell feeds exactly the same JSON shapes to `src/pet.mjs`. When in
//! doubt, the JS file is the specification.
//!
//! Only the local loopback HTTP API of Magpie is used
//! (`http://127.0.0.1:<port>/v1/magpie/...`), so no TLS support is needed.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

/// Default Magpie gateway port when `settings.json` has none (`resolvePort`).
pub const DEFAULT_PORT: u16 = 3425;
/// Default bearer token (`resolveKey`).
pub const DEFAULT_KEY: &str = "magpie-dafeiyu";
/// Read timeout used by `readLocal`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_MAX_BYTES: usize = 2_000_000;

/// Path of Magpie's own settings file: `$XDG_CONFIG_HOME/magpie/settings.json`,
/// defaulting to `~/.config/magpie/settings.json`.
pub fn magpie_settings_path() -> PathBuf {
    settings_path_from(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

fn settings_path_from(xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    let base = xdg
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| home.map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("magpie").join("settings.json")
}

/// `resolvePort()`: port from Magpie's settings.json, else [`DEFAULT_PORT`].
pub fn resolve_port() -> u16 {
    port_from_settings_file(&magpie_settings_path())
}

pub fn port_from_settings_file(path: &PathBuf) -> u16 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|body| parse_port(&body))
        .unwrap_or(DEFAULT_PORT)
}

/// Port parsed out of a settings.json body; `None` when absent or invalid.
pub fn parse_port(settings_json: &str) -> Option<u16> {
    let value: Value = serde_json::from_str(settings_json).ok()?;
    let port = value.get("port")?.as_u64()?;
    if (1..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// `resolveKey()`: `MAGPIE_API_KEY` when it is 8..=256 printable ASCII, else
/// [`DEFAULT_KEY`].
pub fn resolve_key(env_key: Option<&str>) -> String {
    match env_key {
        Some(key) => {
            let trimmed = key.trim();
            let usable = (8..=256).contains(&trimmed.chars().count())
                && trimmed.chars().all(|character| ('!'..='~').contains(&character));
            if usable {
                trimmed.to_string()
            } else {
                DEFAULT_KEY.to_string()
            }
        }
        None => DEFAULT_KEY.to_string(),
    }
}

/// `readLocal(route)`: GET `http://127.0.0.1:<port><route>` with the bearer
/// token and a byte cap, then parse the JSON body.
pub fn read_local(
    port: u16,
    route: &str,
    key: &str,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Value, String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let stream = TcpStream::connect_timeout(&address, timeout).map_err(|error| error.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|error| error.to_string())?;
    stream.set_write_timeout(Some(timeout)).map_err(|error| error.to_string())?;

    let request = format!(
        "GET {route} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n\
         Authorization: Bearer {key}\r\nConnection: close\r\nUser-Agent: DaFeiYu/0.1.5\r\n\r\n"
    );
    let mut writer = stream.try_clone().map_err(|error| error.to_string())?;
    writer.write_all(request.as_bytes()).map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|error| error.to_string())?;
    let status = line.trim().to_string();
    if !(status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200")) {
        return Err(format!("HTTP {status}"));
    }

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|error| error.to_string())?;
        if read == 0 || line.trim().is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name == "content-length" {
            content_length = value.parse::<usize>().ok();
        } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        }
    }

    let body = if chunked {
        read_chunked(&mut reader, max_bytes)?
    } else if let Some(length) = content_length {
        if length > max_bytes {
            return Err("Response too large".to_string());
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).map_err(|error| error.to_string())?;
        body
    } else {
        let mut body = Vec::new();
        reader
            .by_ref()
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|error| error.to_string())?;
        if body.len() > max_bytes {
            return Err("Response too large".to_string());
        }
        body
    };

    serde_json::from_slice(&body).map_err(|error| error.to_string())
}

fn read_chunked(reader: &mut BufReader<TcpStream>, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0").trim(), 16)
            .map_err(|error| error.to_string())?;
        if size == 0 {
            // Trailing headers end with an empty line; drain them.
            loop {
                line.clear();
                let read = reader.read_line(&mut line).map_err(|error| error.to_string())?;
                if read == 0 || line.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        if body.len() + size > max_bytes {
            return Err("Response too large".to_string());
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk).map_err(|error| error.to_string())?;
        body.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|error| error.to_string())?;
    }
    Ok(body)
}

/// `unknown()` fallback object.
pub fn unknown_activity(now_ms: i64) -> Value {
    json!({
        "state": "unknown",
        "label": "Magpie 未连接或状态暂不可读",
        "available": false,
        "activeCount": 0,
        "observedAt": now_ms,
    })
}

fn counter(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    if number.is_finite() && number >= 0.0 && number.fract() == 0.0 && number <= i64::MAX as f64 {
        Some(number as i64)
    } else {
        None
    }
}

/// `chooseActivity(data)`: maps `/v1/magpie/concurrency` to the activity object
/// `pet.mjs` consumes.
pub fn choose_activity(data: &Value, now_ms: i64) -> Value {
    if data.get("object").and_then(Value::as_str) != Some("concurrency") {
        return unknown_activity(now_ms);
    }
    let requests = counter(data.get("requests"));
    let waiting = counter(data.get("waiting"));
    let tools = counter(data.get("tools"));
    let (Some(requests), Some(waiting), Some(tools)) = (requests, waiting, tools) else {
        return unknown_activity(now_ms);
    };

    let (state, label) = if requests > waiting {
        ("thinking", "Magpie 正在处理模型请求")
    } else if waiting > 0 {
        ("waiting", "Magpie 请求排队中")
    } else if tools > 0 {
        ("working", "Magpie 正在等待客户端工具结果")
    } else {
        ("idle", "Magpie 当前没有进行中的请求")
    };

    json!({
        "state": state,
        "label": label,
        "available": true,
        "activeCount": requests,
        "waitingCount": waiting,
        "toolCount": tools,
        "observedAt": now_ms,
        "scope": "本机 Magpie 网关",
    })
}

fn salt_state() -> &'static std::collections::hash_map::RandomState {
    static STATE: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();
    STATE.get_or_init(std::collections::hash_map::RandomState::new)
}

/// Per-process opaque account id, the counterpart of `accountKey()`.
pub fn account_key(provider: &str, who: &str) -> String {
    let state = salt_state();
    let mut first = state.build_hasher();
    provider.hash(&mut first);
    who.hash(&mut first);
    0u8.hash(&mut first);
    let mut second = state.build_hasher();
    provider.hash(&mut second);
    who.hash(&mut second);
    1u8.hash(&mut second);
    format!("{:016x}{:016x}", first.finish(), second.finish())
}

fn account_ids_for_route(route: &Value) -> Vec<String> {
    if route.get("done").and_then(Value::as_bool) != Some(false) {
        return Vec::new();
    }
    let Some(tries) = route.get("tries").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut candidates: Vec<&Value> = Vec::new();
    for field in ["order", "left"] {
        if let Some(list) = route.get(field).and_then(Value::as_array) {
            candidates.extend(list.iter());
        }
    }
    let mut ids = Vec::new();
    for attempt in tries {
        if attempt.get("done").and_then(Value::as_bool) != Some(false) {
            continue;
        }
        let Some(attempt_id) = attempt.get("id") else { continue };
        let Some(account) = candidates.iter().find(|candidate| candidate.get("id") == Some(attempt_id)) else {
            continue;
        };
        let provider = account.get("provider").and_then(Value::as_str);
        let who = account.get("who").and_then(Value::as_str);
        if let (Some(provider), Some(who)) = (provider, who) {
            if !who.is_empty() {
                ids.push(account_key(provider, who));
            }
        }
    }
    ids
}

/// Stateful activity reader (`class ActivityReader` in `src/magpie.mjs`).
#[derive(Default)]
pub struct ActivityReader {
    sequence: i64,
    routes: HashMap<i64, Vec<String>>,
}

impl ActivityReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&mut self, port: u16, key: &str, now_ms: i64) -> Value {
        let concurrency = match read_local(port, "/v1/magpie/concurrency", key, DEFAULT_TIMEOUT, DEFAULT_MAX_BYTES) {
            Ok(value) => value,
            Err(_) => return unknown_activity(now_ms),
        };
        let activity = choose_activity(&concurrency, now_ms);
        let active_routes: Vec<i64> = concurrency
            .get("active")
            .and_then(Value::as_array)
            .map(|routes| {
                routes
                    .iter()
                    .filter(|request| request.get("phase").and_then(Value::as_str) == Some("upstream"))
                    .filter_map(|request| request.get("route"))
                    .filter_map(|route| route.as_i64())
                    .collect()
            })
            .unwrap_or_default();

        if activity.get("available").and_then(Value::as_bool) != Some(true) || active_routes.is_empty() {
            let mut activity = activity;
            activity["activeAccountIds"] = json!([]);
            return activity;
        }

        let trace_route = format!("/v1/magpie/trace?after={}", self.sequence);
        let trace = read_local(port, &trace_route, key, DEFAULT_TIMEOUT, 8_000_000)
            .ok()
            .filter(|trace| {
                trace.get("object").and_then(Value::as_str) == Some("trace")
                    && trace.get("routes").map(Value::is_array).unwrap_or(false)
                    && trace.get("ids").map(Value::is_array).unwrap_or(false)
                    && trace.get("seq").map(Value::is_i64).unwrap_or(false)
            });

        let Some(trace) = trace else {
            self.sequence = 0;
            self.routes.clear();
            let mut activity = activity;
            activity["activeAccountIds"] = json!([]);
            activity["accountStatusAvailable"] = json!(false);
            return activity;
        };

        let sequence = trace["seq"].as_i64().unwrap_or(0);
        if sequence < self.sequence {
            self.routes.clear();
        }
        self.sequence = sequence;

        if let Some(routes) = trace["routes"].as_array() {
            for route in routes {
                if let Some(id) = route.get("id").and_then(Value::as_i64) {
                    self.routes.insert(id, account_ids_for_route(route));
                }
            }
        }
        let retained: Vec<i64> = trace["ids"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        self.routes.retain(|id, _| retained.contains(id));

        let mut accounts: Vec<String> = Vec::new();
        for route in &active_routes {
            for account in self.routes.get(route).cloned().unwrap_or_default() {
                if !accounts.contains(&account) {
                    accounts.push(account);
                }
            }
        }
        let mut activity = activity;
        activity["activeAccountIds"] = json!(accounts);
        activity
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `Date.parse(value)` for the ISO-8601 shapes Magpie sends. `None` when the
/// value is missing or unparseable, matching JavaScript's `NaN`.
pub fn parse_iso_ms(value: &Value) -> Option<i64> {
    let text = value.as_str()?.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = text.get(range)?;
        if slice.is_empty() || !slice.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        slice.parse::<i64>().ok()
    };
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut hour = 0;
    let mut minute = 0;
    let mut second = 0;
    let mut millisecond = 0;
    let mut offset_minutes = 0;

    let mut rest = &text[10..];
    if rest.starts_with('T') || rest.starts_with('t') || rest.starts_with(' ') {
        rest = &rest[1..];
        let time_end = rest
            .find(|character: char| character == 'Z' || character == 'z' || character == '+' || character == '-')
            .unwrap_or(rest.len());
        let (time, zone) = rest.split_at(time_end);
        let mut parts = time.split(':');
        let hours = parts.next()?.parse::<i64>().ok()?;
        let minutes = parts.next().unwrap_or("0").parse::<i64>().ok()?;
        let seconds_text = parts.next().unwrap_or("0");
        let (seconds, fraction) = match seconds_text.split_once('.') {
            Some((whole, fraction)) => (whole.parse::<i64>().ok()?, fraction),
            None => (seconds_text.parse::<i64>().ok()?, ""),
        };
        hour = hours;
        minute = minutes;
        second = seconds;
        if !fraction.is_empty() {
            let mut digits: String = fraction.chars().take(3).collect();
            while digits.len() < 3 {
                digits.push('0');
            }
            millisecond = digits.parse::<i64>().ok()?;
        }
        if !zone.is_empty() && zone != "Z" && zone != "z" {
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let body = &zone[1..];
            let (zone_hour, zone_minute) = match body.split_once(':') {
                Some((hours, minutes)) => (hours.parse::<i64>().ok()?, minutes.parse::<i64>().ok()?),
                None if body.len() == 4 => (body[..2].parse::<i64>().ok()?, body[2..].parse::<i64>().ok()?),
                None => (body.parse::<i64>().ok()?, 0),
            };
            offset_minutes = sign * (zone_hour * 60 + zone_minute);
        }
    }

    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_minutes * 60;
    Some(seconds * 1_000 + millisecond)
}

fn balance_is_valid(balance: &str) -> bool {
    let text = balance.trim();
    if text.is_empty() {
        return false;
    }
    let symbols = ["¥", "￥", "$", "€", "£", "CNY", "USD", "EUR", "GBP"];
    let amount = |candidate: &str| -> bool {
        let candidate = candidate.trim();
        let candidate = candidate.strip_prefix('-').unwrap_or(candidate);
        let (whole, fraction) = match candidate.split_once('.') {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (candidate, None),
        };
        let digits_only = whole.bytes().all(|byte| byte.is_ascii_digit()) && !whole.is_empty();
        // Thousands separators are allowed in the whole part only.
        let grouped = whole.contains(',')
            && whole.split(',').enumerate().all(|(index, group)| {
                if index == 0 {
                    (1..=3).contains(&group.len()) && group.bytes().all(|byte| byte.is_ascii_digit())
                } else {
                    !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit())
                }
            })
            && whole.split(',').next().map(|group| group.len() <= 3).unwrap_or(false);
        let fraction_ok = fraction.map(|fraction| fraction.bytes().all(|byte| byte.is_ascii_digit())).unwrap_or(true);
        (digits_only || grouped) && fraction_ok
    };
    for symbol in symbols {
        if let Some(rest) = text.strip_prefix(symbol) {
            return amount(rest);
        }
        if let Some(rest) = text.strip_suffix(symbol) {
            return amount(rest);
        }
    }
    amount(text)
}

fn read_at(card: &Value) -> Option<i64> {
    parse_iso_ms(card.get("readAt").unwrap_or(&Value::Null))
}

/// `normalizeCards(data, now)`: `/v1/magpie/quotas/cards` → quota object.
pub fn normalize_cards(data: &Value, now_ms: i64) -> Value {
    let mut windows: Vec<Value> = Vec::new();
    let mut accounts: Vec<Value> = Vec::new();
    let empty = Vec::new();
    let cards = data.get("data").and_then(Value::as_array).unwrap_or(&empty);

    for (index, card) in cards.iter().enumerate() {
        if !card.is_object() {
            continue;
        }
        let text = |field: &str| card.get(field).and_then(Value::as_str).map(str::to_string);
        let account_id = account_key(
            &text("provider").unwrap_or_default(),
            &text("user").unwrap_or_else(|| format!("unknown-{index}")),
        );
        let name = text("name").unwrap_or_else(|| "订阅".to_string());
        let plan = text("plan").unwrap_or_else(|| "账户".to_string());
        let provider = text("provider").unwrap_or_default();
        let icon = text("icon").unwrap_or_default();
        let stable_key = format!("{provider}|{name}|{plan}|{}", index + 1);
        let kind = if card.get("kind").and_then(Value::as_str) == Some("balance") { "balance" } else { "subscription" };
        let balance = card
            .get("balance")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|balance| balance_is_valid(balance))
            .map(str::to_string);
        let read_at_value = read_at(card);
        let label = format!("{name} · {plan} #{}", index + 1);

        let mut account = json!({
            "accountId": account_id,
            "key": format!("{stable_key}|balance"),
            "provider": provider,
            "icon": icon,
            "name": name,
            "plan": plan,
            "label": label,
            "kind": kind,
        });
        if kind == "balance" {
            account["balance"] = balance.map(Value::String).unwrap_or(Value::Null);
            account["readAt"] = read_at_value.map(Value::from).unwrap_or(Value::Null);
        }
        accounts.push(account);

        if kind == "balance" {
            continue;
        }
        let empty_windows = Vec::new();
        let card_windows = card.get("windows").and_then(Value::as_array).unwrap_or(&empty_windows);
        for (window_index, window) in card_windows.iter().enumerate() {
            if !window.is_object() {
                continue;
            }
            let Some(used) = window.get("used").and_then(Value::as_f64) else { continue };
            if !used.is_finite() {
                continue;
            }
            let used = used.clamp(0.0, 100.0);
            let reset = parse_iso_ms(window.get("resetsAt").unwrap_or(&Value::Null));
            let window_name = window
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or("额度")
                .to_string();
            let stale = match read_at_value {
                Some(read_at) => now_ms - read_at > 600_000,
                None => true,
            };
            windows.push(json!({
                "accountId": account_id,
                "key": format!("{stable_key}|window|{window_index}|{window_name}"),
                "provider": provider,
                "icon": icon,
                "name": name,
                "plan": plan,
                "windowName": window_name,
                "label": format!("{name} · {plan} #{} · {window_name}", index + 1),
                "used": used,
                "remaining": 100.0 - used,
                "resetsAt": reset.map(|milliseconds| milliseconds as f64 / 1000.0).map(Value::from).unwrap_or(Value::Null),
                "readAt": read_at_value.map(Value::from).unwrap_or(Value::Null),
                "stale": stale,
            }));
        }
    }

    let ok = !windows.is_empty()
        || accounts
            .iter()
            .any(|account| account["kind"] == json!("balance") && !account["balance"].is_null());
    json!({
        "ok": ok,
        "windows": windows,
        "accounts": accounts,
        "observedAt": now_ms,
        "error": if ok { Value::Null } else { Value::String("Magpie 尚无可显示的额度或余额；请在 Magpie 中检查账户".to_string()) },
    })
}

/// `readQuota()`.
pub fn read_quota(port: u16, key: &str, now_ms: i64) -> Value {
    let Ok(cards) = read_local(port, "/v1/magpie/quotas/cards", key, DEFAULT_TIMEOUT, DEFAULT_MAX_BYTES) else {
        return json!({
            "ok": false,
            "windows": [],
            "observedAt": now_ms,
            "error": "无法读取 Magpie 额度，请确认本机 Magpie 已启动",
        });
    };
    let mut quota = normalize_cards(&cards, now_ms);
    if let Ok(usage) = read_local(port, "/v1/magpie/usage?period=today", key, DEFAULT_TIMEOUT, DEFAULT_MAX_BYTES) {
        let calls = counter(usage.get("calls"));
        let errors = counter(usage.get("errors"));
        if let (Some(calls), Some(errors)) = (calls, errors) {
            quota["usage"] = json!({ "calls": calls, "errors": errors });
        }
    }
    quota
}

/// `mergeCachedQuota(previous, fallback)`.
pub fn merge_cached_quota(previous: &Value, fallback: &Value) -> Value {
    if previous.get("ok").and_then(Value::as_bool) != Some(true) {
        return fallback.clone();
    }
    let fallback_accounts = fallback.get("accounts").and_then(Value::as_array).cloned().unwrap_or_default();
    let accounts: Vec<Value> = previous
        .get("accounts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|account| {
            let mut account = account.as_object().cloned().unwrap_or_default();
            account.insert("cached".to_string(), json!(true));
            if account.get("kind") == Some(&json!("balance")) {
                let has_balance = !account.get("balance").map(Value::is_null).unwrap_or(true);
                if !has_balance {
                    let account_id = account.get("accountId").cloned();
                    let replacement = fallback_accounts
                        .iter()
                        .find(|candidate| candidate.get("accountId") == account_id.as_ref())
                        .and_then(|candidate| candidate.get("balance").cloned())
                        .unwrap_or(Value::Null);
                    account.insert("balance".to_string(), replacement);
                }
            }
            Value::Object(account)
        })
        .collect();
    let windows: Vec<Value> = previous
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|window| {
            let mut window = window.as_object().cloned().unwrap_or_default();
            window.insert("cached".to_string(), json!(true));
            Value::Object(window)
        })
        .collect();

    let mut merged: Map<String, Value> = previous.as_object().cloned().unwrap_or_default();
    merged.insert("accounts".to_string(), Value::Array(accounts));
    merged.insert("windows".to_string(), Value::Array(windows));
    let usage = match fallback.get("usage") {
        Some(usage) if !usage.is_null() => usage.clone(),
        _ => previous.get("usage").cloned().unwrap_or(Value::Null),
    };
    merged.insert("usage".to_string(), usage);
    merged.insert("cachedAt".to_string(), previous.get("observedAt").cloned().unwrap_or(Value::Null));
    merged.insert("observedAt".to_string(), fallback.get("observedAt").cloned().unwrap_or(Value::Null));
    merged.insert("error".to_string(), fallback.get("error").cloned().unwrap_or(Value::Null));
    Value::Object(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn iso(milliseconds: i64) -> String {
        let seconds = milliseconds.div_euclid(1000);
        let millis = milliseconds.rem_euclid(1000);
        let days = seconds.div_euclid(86_400);
        let rest = seconds.rem_euclid(86_400);
        // Inverse of days_from_civil (Howard Hinnant's civil_from_days).
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let year = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = if month <= 2 { year + 1 } else { year };
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
            rest / 3600,
            (rest % 3600) / 60,
            rest % 60
        )
    }

    fn card() -> Value {
        json!({ "data": [{
            "name": "Provider", "plan": "plus", "user": "PRIVATE",
            "readAt": iso(NOW),
            "windows": [{ "name": "7 days", "used": 25, "resetsAt": iso(NOW + 60_000) }],
        }] })
    }

    #[test]
    fn port_resolution_matches_javascript() {
        assert_eq!(parse_port("{\"port\": 4567}"), Some(4567));
        assert_eq!(parse_port("{\"port\": 0}"), None);
        assert_eq!(parse_port("{\"port\": 65536}"), None);
        assert_eq!(parse_port("{\"port\": \"4567\"}"), None);
        assert_eq!(parse_port("not json"), None);
        assert_eq!(parse_port("{}").unwrap_or(DEFAULT_PORT), DEFAULT_PORT);
    }

    #[test]
    fn port_falls_back_to_default_when_file_missing() {
        let path = PathBuf::from("/tmp/definitely-not-a-magpie-settings-file.json");
        assert_eq!(port_from_settings_file(&path), DEFAULT_PORT);
    }

    #[test]
    fn settings_path_honours_xdg_then_home() {
        let with_xdg = settings_path_from(Some(PathBuf::from("/tmp/xdg")), Some(PathBuf::from("/home/user")));
        assert_eq!(with_xdg, PathBuf::from("/tmp/xdg/magpie/settings.json"));
        let without_xdg = settings_path_from(None, Some(PathBuf::from("/home/user")));
        assert_eq!(without_xdg, PathBuf::from("/home/user/.config/magpie/settings.json"));
    }

    #[test]
    fn gateway_key_validation_matches_javascript() {
        assert_eq!(resolve_key(Some(" my-gateway-key ")), "my-gateway-key");
        for value in [None, Some(""), Some("short"), Some("has space key")] {
            assert_eq!(resolve_key(value), DEFAULT_KEY);
        }
        let long = "x".repeat(257);
        assert_eq!(resolve_key(Some(&long)), DEFAULT_KEY);
        let longest = "x".repeat(256);
        assert_eq!(resolve_key(Some(&longest)), longest);
    }

    #[test]
    fn activity_states_follow_requests_waiting_tools() {
        let base = json!({ "object": "concurrency", "requests": 0, "waiting": 0, "tools": 0 });
        let state = |requests: i64, waiting: i64, tools: i64| {
            let mut data = base.clone();
            data["requests"] = json!(requests);
            data["waiting"] = json!(waiting);
            data["tools"] = json!(tools);
            choose_activity(&data, NOW)
        };
        assert_eq!(state(2, 1, 0)["state"], json!("thinking"));
        assert_eq!(state(2, 1, 0)["label"], json!("Magpie 正在处理模型请求"));
        assert_eq!(state(1, 1, 0)["state"], json!("waiting"));
        assert_eq!(state(0, 0, 1)["state"], json!("working"));
        assert_eq!(state(0, 0, 0)["state"], json!("idle"));
        assert_eq!(state(0, 0, 0)["activeCount"], json!(0));
        assert_eq!(state(0, 0, 0)["observedAt"], json!(NOW));
    }

    #[test]
    fn missing_or_incompatible_states_are_unknown() {
        for value in [json!({}), Value::Null, json!({ "object": "concurrency", "requests": null, "waiting": 0, "tools": 0 }),
            json!({ "object": "concurrency", "requests": -1, "waiting": 0, "tools": 0 })] {
            let activity = choose_activity(&value, NOW);
            assert_eq!(activity["available"], json!(false));
            assert_eq!(activity["state"], json!("unknown"));
            assert_eq!(activity["activeCount"], json!(0));
        }
    }

    #[test]
    fn balances_and_percentages_coexist() {
        let mut data = card();
        data["data"].as_array_mut().unwrap().extend([
            json!({ "provider": "deepseek", "kind": "balance", "balance": "¥12.34", "readAt": iso(NOW), "windows": [] }),
            json!({ "provider": "other", "kind": "balance", "balance": "$0.00", "readAt": iso(NOW), "windows": [{ "used": 20 }] }),
        ]);
        let quota = normalize_cards(&data, NOW);
        assert_eq!(quota["ok"], json!(true));
        assert_eq!(quota["windows"].as_array().unwrap().len(), 1);
        assert_eq!(quota["windows"][0]["remaining"], json!(75.0));
        assert_eq!(quota["accounts"].as_array().unwrap().len(), 3);
        assert_eq!(quota["accounts"][1]["balance"], json!("¥12.34"));
        assert_eq!(quota["accounts"][2]["kind"], json!("balance"));
        // Same provider/user pair repeated later must hash the same way.
        assert_eq!(quota["accounts"][0]["accountId"], normalize_cards(&card(), NOW)["accounts"][0]["accountId"]);
    }

    #[test]
    fn invalid_balances_never_become_percentages() {
        for balance in ["¥0.00", "USD 4.25", "¥-0.01", "12.5 CNY"] {
            let data = json!({ "data": [{ "kind": "balance", "balance": balance, "readAt": iso(NOW) }] });
            let quota = normalize_cards(&data, NOW);
            assert_eq!(quota["ok"], json!(true), "{balance} should be accepted");
        }
        for balance in [json!(null), json!(12), json!("PRIVATE sk-secret"), json!(""), json!("NaN")] {
            let data = json!({ "data": [{ "kind": "balance", "balance": balance, "readAt": iso(NOW) }] });
            let quota = normalize_cards(&data, NOW);
            assert_eq!(quota["ok"], json!(false));
            assert_eq!(quota["accounts"][0]["balance"], json!(null));
            assert!(!quota.to_string().contains("sk-secret"));
        }
        let undated = normalize_cards(&json!({ "data": [{ "kind": "balance", "balance": "¥5.00" }] }), NOW);
        assert_eq!(undated["accounts"][0]["readAt"], json!(null));
        assert_eq!(undated["ok"], json!(true));
    }

    #[test]
    fn malformed_cards_are_isolated() {
        let mut data = json!({ "data": [null, "invalid"] });
        let entries = card()["data"].as_array().unwrap().clone();
        data["data"].as_array_mut().unwrap().extend(entries);
        data["data"].as_array_mut().unwrap().push(json!({ "kind": "balance", "balance": "¥1.00", "readAt": iso(NOW + 10_000) }));
        data["data"].as_array_mut().unwrap().push(json!({ "windows": [null] }));
        let quota = normalize_cards(&data, NOW);
        assert_eq!(quota["ok"], json!(true));
        assert_eq!(quota["windows"].as_array().unwrap().len(), 1);
        // The subscription, the future-dated balance and the window-less card
        // all become accounts; only the object-less entries are dropped.
        assert_eq!(quota["accounts"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn stale_windows_and_reset_timestamps() {
        let quota = normalize_cards(&card(), NOW);
        assert_eq!(quota["windows"][0]["stale"], json!(false));
        assert_eq!(quota["windows"][0]["resetsAt"], json!((NOW + 60_000) as f64 / 1000.0));
        assert_eq!(quota["windows"][0]["readAt"], json!(NOW));
        let stale = normalize_cards(&card(), NOW + 700_000);
        assert_eq!(stale["windows"][0]["stale"], json!(true));
        assert_eq!(normalize_cards(&json!({ "data": [{ "windows": [{ "used": null }] }] }), NOW)["ok"], json!(false));
        assert_eq!(normalize_cards(&json!({}), NOW)["ok"], json!(false));
        assert_eq!(normalize_cards(&json!({}), NOW)["windows"], json!([]));
    }

    #[test]
    fn identifiers_never_leak() {
        assert!(!normalize_cards(&card(), NOW).to_string().contains("PRIVATE"));
    }

    #[test]
    fn used_is_clamped_to_percent_range() {
        let data = json!({ "data": [{ "readAt": iso(NOW),
            "windows": [{ "used": 140 }, { "used": -20 }, { "used": 33.5 }] }] });
        let quota = normalize_cards(&data, NOW);
        assert_eq!(quota["windows"][0]["used"], json!(100.0));
        assert_eq!(quota["windows"][1]["used"], json!(0.0));
        assert_eq!(quota["windows"][2]["remaining"], json!(66.5));
    }

    #[test]
    fn cached_quota_keeps_previous_values_and_marks_them() {
        let previous = normalize_cards(&card(), NOW);
        let fallback = json!({ "ok": false, "windows": [], "accounts": [], "observedAt": NOW + 30_000,
            "error": "无法读取 Magpie 额度，请确认本机 Magpie 已启动" });
        let merged = merge_cached_quota(&previous, &fallback);
        assert_eq!(merged["ok"], json!(true));
        assert_eq!(merged["cachedAt"], json!(NOW));
        assert_eq!(merged["observedAt"], json!(NOW + 30_000));
        assert_eq!(merged["windows"][0]["cached"], json!(true));
        assert_eq!(merged["windows"][0]["remaining"], json!(75.0));
        assert_eq!(merged["accounts"][0]["cached"], json!(true));

        // A previous failure simply passes the fallback through.
        let broken = json!({ "ok": false, "windows": [], "observedAt": NOW, "error": "x" });
        assert_eq!(merge_cached_quota(&broken, &fallback), fallback);
    }

    #[test]
    fn cached_balance_is_kept_only_when_missing() {
        let mut previous_data = card();
        previous_data["data"].as_array_mut().unwrap().push(json!({ "provider": "deepseek", "kind": "balance", "readAt": iso(NOW) }));
        let previous = normalize_cards(&previous_data, NOW);
        let mut fallback_data = card();
        fallback_data["data"].as_array_mut().unwrap().push(
            json!({ "provider": "deepseek", "kind": "balance", "balance": "¥9.99", "readAt": iso(NOW + 30_000) }),
        );
        let fallback = normalize_cards(&fallback_data, NOW + 30_000);
        let merged = merge_cached_quota(&previous, &fallback);
        assert_eq!(merged["accounts"][1]["balance"], json!("¥9.99"));
        assert_eq!(merged["accounts"][1]["cached"], json!(true));
    }

    #[test]
    fn trace_route_accounts_are_collected() {
        let route = json!({
            "id": 7, "done": false, "tries": [{ "id": 1, "done": false }, { "id": 2, "done": true }],
            "order": [{ "id": 1, "provider": "deepseek", "who": "someone" }],
            "left": [],
        });
        let ids = account_ids_for_route(&route);
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0], account_key("deepseek", "someone"));
        assert!(account_ids_for_route(&json!({ "done": true, "tries": [] })).is_empty());
        assert!(account_ids_for_route(&json!({ "done": false })).is_empty());
        assert!(account_ids_for_route(&json!({ "done": false, "tries": [{ "id": 3, "done": false }] })).is_empty());
    }

    #[test]
    fn iso_timestamps_parse_like_date_parse() {
        assert_eq!(parse_iso_ms(&json!("1970-01-01T00:00:00.000Z")), Some(0));
        assert_eq!(parse_iso_ms(&json!(iso(NOW))), Some(NOW));
        assert_eq!(parse_iso_ms(&json!("2027-01-15T08:00:00+02:00")), Some(1_800_000_000_000 - 7200 * 1000 + 0));
        assert_eq!(parse_iso_ms(&json!("not a date")), None);
        assert_eq!(parse_iso_ms(&json!(12)), None);
        assert_eq!(parse_iso_ms(&Value::Null), None);
    }

    #[test]
    fn unreadable_gateway_reports_unknown_and_empty_quota() {
        // Port 1 is reserved and cannot serve HTTP, so both reads must fail fast.
        let mut reader = ActivityReader::new();
        let activity = reader.read(1, DEFAULT_KEY, NOW);
        assert_eq!(activity["available"], json!(false));
        let quota = read_quota(1, DEFAULT_KEY, NOW);
        assert_eq!(quota["ok"], json!(false));
        assert_eq!(quota["windows"], json!([]));
        assert_eq!(quota["error"], json!("无法读取 Magpie 额度，请确认本机 Magpie 已启动"));
    }
}
