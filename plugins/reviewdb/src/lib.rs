//! ReviewDB Workshop WASM plugin: adds a native "Reviews" tab to Discord user
//! profiles backed by https://manti.vendicated.dev/api/reviewdb.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

const LIMIT: usize = 4 * 1024 * 1024;
const API: &str = "https://manti.vendicated.dev/api/reviewdb";
const PAGE_SIZE: usize = 50;
const MAX_LENGTH: usize = 500;
const FLAG_NO_ADS: u32 = 1;
const FLAG_NO_WARNINGS: u32 = 2;

static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

#[derive(Default)]
struct PluginState {
    offsets: HashMap<String, usize>,
    notices: HashMap<String, (String, bool)>,
}

static STATE: LazyLock<Mutex<PluginState>> = LazyLock::new(|| Mutex::new(PluginState::default()));

#[link(wasm_import_module = "workshop")]
unsafe extern "C" {
    fn call(ptr: *const u8, len: i32, out: *mut u8, capacity: i32) -> i32;
}

fn host(request: Value) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap_or_default();
    let capacity = match request["op"].as_str() {
        Some("http_request" | "http_get" | "storage_get") => LIMIT,
        _ => 65_536,
    };
    let mut output = vec![0u8; capacity];
    let length = unsafe {
        call(
            bytes.as_ptr(),
            bytes.len() as i32,
            output.as_mut_ptr(),
            output.len() as i32,
        )
    };
    if length < 0 || length as usize > output.len() {
        return Value::Null;
    }
    serde_json::from_slice(&output[..length as usize]).unwrap_or(Value::Null)
}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_abi_version() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_start() {}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_buffer() -> *mut u8 {
    let mut input = INPUT.lock().unwrap();
    input.resize(LIMIT, 0);
    input.as_mut_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_event(length: i32) -> i32 {
    if length < 0 || length as usize > LIMIT {
        return -1;
    }
    let mut input = INPUT.lock().unwrap();
    let Ok(request) = serde_json::from_slice::<Value>(&input[..length as usize]) else {
        return -1;
    };
    let result = handle(request);
    let Ok(bytes) = serde_json::to_vec(&result) else {
        return -1;
    };
    if bytes.len() > LIMIT {
        return -1;
    }
    input[..bytes.len()].copy_from_slice(&bytes);
    bytes.len() as i32
}

fn handle(request: Value) -> Value {
    match request["type"].as_str().unwrap_or("") {
        "settings" => json!([
            {
                "key": "disable_ads",
                "title": "Hide ReviewDB ads",
                "description": "Filter promotional ReviewDB entries from user profiles.",
                "default": false
            },
            {
                "key": "disable_warnings",
                "title": "Hide ReviewDB warnings",
                "description": "Hide the default ReviewDB community guideline warning entry.",
                "default": false
            }
        ]),
        "profile_tabs" => json!([
            {
                "id": "reviews",
                "title": "Reviews"
            }
        ]),
        "profile_tab_render" if request["tab_id"].as_str() == Some("reviews") => {
            render_reviews(&request)
        }
        "profile_tab_action" if request["tab_id"].as_str() == Some("reviews") => {
            handle_action(&request)
        }
        _ => Value::Null,
    }
}

fn get_token() -> String {
    host(json!({"op": "storage_get", "key": "token"}))
        .as_str()
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

fn set_token(token: &str) -> bool {
    host(json!({"op": "storage_set", "key": "token", "value": token.trim()})) == Value::Bool(true)
}

fn validate_reviewdb_token(token: &str, current_user_id: &str) -> Result<(), &'static str> {
    if token.is_empty() || token.len() > 4096 || token.bytes().any(|byte| {
        !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'=' | b'+' | b'/'))
    }) {
        return Err("Enter a valid ReviewDB token.");
    }
    if current_user_id.is_empty() {
        return Err("Workshop could not identify the active Discord account.");
    }
    let response = host(json!({
        "op": "http_request",
        "method": "GET",
        "url": format!("{API}/users"),
        "headers": {"Accept": "application/json", "Authorization": token},
    }));
    let status = response["status"].as_u64().unwrap_or(0);
    if matches!(status, 401 | 403) {
        return Err("ReviewDB did not recognize this token. The old browser sign-in link could return an unusable token.");
    }
    if !(200..300).contains(&status) {
        return Err("Could not verify the token with ReviewDB.");
    }
    let account: Value = serde_json::from_str(response["body"].as_str().unwrap_or(""))
        .map_err(|_| "Could not verify the token with ReviewDB.")?;
    let id = account["discordID"].as_str().ok_or("ReviewDB rejected that token.")?;
    if id != current_user_id {
        return Err("This ReviewDB token belongs to a different Discord account.");
    }
    if !set_token(token) {
        return Err("Workshop could not save the ReviewDB connection.");
    }
    Ok(())
}

fn api_call(path: &str, method: &str, body: Option<Value>) -> Result<Value, String> {
    let url = if path.starts_with("https://") {
        path.to_owned()
    } else {
        format!("{API}{path}")
    };
    let token = get_token();
    let mut headers = serde_json::Map::new();
    headers.insert("Accept".into(), json!("application/json"));
    if !token.is_empty() {
        headers.insert("Authorization".into(), json!(token));
    }

    let req_body = match body {
        Some(Value::Object(mut map)) => {
            if !token.is_empty() && !map.contains_key("token") {
                map.insert("token".into(), json!(token));
            }
            Value::Object(map)
        }
        Some(other) => other,
        None => Value::Null,
    };

    let resp = host(json!({
        "op": "http_request",
        "method": method,
        "url": url,
        "headers": Value::Object(headers),
        "body": req_body,
    }));
    let status = resp["status"].as_u64().unwrap_or(0);
    let raw_body = resp["body"].as_str().unwrap_or("");
    let parsed: Value = serde_json::from_str(raw_body)
        .map_err(|_| format!("ReviewDB answered HTTP {status}"))?;

    if parsed["success"].as_bool() == Some(false)
        && parsed["message"].as_str() == Some("Invalid Token")
    {
        set_token("");
        return Err("Your ReviewDB login expired. Please log in again.".to_owned());
    }
    if parsed["success"].as_bool() == Some(false) || !(200..300).contains(&status) {
        let msg = parsed["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ReviewDB answered HTTP {status}"));
        return Err(msg);
    }
    Ok(parsed)
}

fn format_date(timestamp: i64) -> String {
    if timestamp <= 0 {
        return String::new();
    }
    let secs = if timestamp > 100_000_000_000 {
        timestamp / 1000
    } else {
        timestamp
    };
    // Civil date from Unix days (Howard Hinnant's algorithm).
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{m}/{d}/{year}")
}

fn set_notice(user_id: &str, text: impl Into<String>, error: bool) {
    let mut state = STATE.lock().unwrap();
    if state.notices.len() > 64 {
        state.notices.clear();
    }
    state
        .notices
        .insert(user_id.to_owned(), (text.into(), error));
}

fn clear_notice(user_id: &str) {
    STATE.lock().unwrap().notices.remove(user_id);
}

fn extract_pasted_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && let Some(tok) = val["token"].as_str()
    {
        return tok.trim().to_owned();
    }
    trimmed.trim_matches('"').to_owned()
}

fn handle_action(request: &Value) -> Value {
    let user_id = request["user_id"].as_str().unwrap_or("");
    let action = request["action"].as_str().unwrap_or("");

    match action {
        "refresh" => {
            clear_notice(user_id);
        }
        "page" => {
            let delta = request["delta"].as_i64().unwrap_or(0);
            let mut state = STATE.lock().unwrap();
            let cur = state.offsets.get(user_id).copied().unwrap_or(0);
            let next = if delta < 0 {
                cur.saturating_sub(PAGE_SIZE)
            } else if delta > 0 {
                cur.saturating_add(PAGE_SIZE)
            } else {
                cur
            };
            state.offsets.insert(user_id.to_owned(), next);
            state.notices.remove(user_id);
        }
        "set_token" => {
            let token = extract_pasted_token(request["token"].as_str().unwrap_or(""));
            let current_user_id = request["current_user"]["id"].as_str().unwrap_or("");
            return match validate_reviewdb_token(&token, current_user_id) {
                Ok(()) => json!({"auth_required": false, "notice": {
                    "text": "Connected to ReviewDB.", "error": false
                }}),
                Err(error) => json!({"auth_required": true, "notice": {"text": error, "error": true}}),
            };
        }
        "logout" => {
            set_token("");
            set_notice(user_id, "Logged out of ReviewDB.", false);
        }
        "submit" => {
            let text = request["text"].as_str().unwrap_or("").trim();
            if get_token().is_empty() {
                set_notice(user_id, "Log in under Workshop → Plugins → ReviewDB → Settings to post a review.", true);
            } else if text.is_empty() || text.chars().count() > MAX_LENGTH {
                set_notice(
                    user_id,
                    format!("Reviews must be 1 to {MAX_LENGTH} characters."),
                    true,
                );
            } else {
                match api_call(
                    &format!("/users/{user_id}/reviews"),
                    "PUT",
                    Some(json!({"comment": text})),
                ) {
                    Ok(reply) => {
                        STATE.lock().unwrap().offsets.insert(user_id.to_owned(), 0);
                        let msg = reply["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Review saved!");
                        set_notice(user_id, msg, false);
                    }
                    Err(err) => set_notice(user_id, err, true),
                }
            }
        }
        "vote" => {
            let entry_id = request["entry_id"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| request["entry_id"].as_i64())
                .unwrap_or(0);
            let up = request["up"].as_bool().unwrap_or(true);
            let remove = request["remove"].as_bool().unwrap_or(false);
            if get_token().is_empty() {
                set_notice(user_id, "Log in under ReviewDB Settings to vote on reviews.", true);
            } else if entry_id > 0 {
                let res = if remove {
                    api_call(
                        &format!("/reviews/{entry_id}/vote"),
                        "DELETE",
                        Some(json!({})),
                    )
                } else {
                    api_call(
                        &format!("/reviews/{entry_id}/vote"),
                        "POST",
                        Some(json!({"isUpvote": up})),
                    )
                };
                match res {
                    Ok(_) => clear_notice(user_id),
                    Err(err) => set_notice(user_id, err, true),
                }
            }
        }
        "delete" => {
            let entry_id = request["entry_id"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| request["entry_id"].as_i64())
                .unwrap_or(0);
            if get_token().is_empty() {
                set_notice(user_id, "Log in under ReviewDB Settings first.", true);
            } else if entry_id > 0 {
                match api_call(
                    "/users/0/reviews",
                    "DELETE",
                    Some(json!({"reviewid": entry_id})),
                ) {
                    Ok(reply) => {
                        let msg = reply["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Review deleted.");
                        set_notice(user_id, msg, false);
                    }
                    Err(err) => set_notice(user_id, err, true),
                }
            }
        }
        "report" => {
            let entry_id = request["entry_id"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| request["entry_id"].as_i64())
                .unwrap_or(0);
            if get_token().is_empty() {
                set_notice(user_id, "Log in under ReviewDB Settings to report reviews.", true);
            } else if entry_id > 0 {
                match api_call("/reports", "POST", Some(json!({"reviewid": entry_id}))) {
                    Ok(reply) => {
                        let msg = reply["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Review reported.");
                        set_notice(user_id, msg, false);
                    }
                    Err(err) => set_notice(user_id, err, true),
                }
            }
        }
        "block" => {
            let author_id = request["author_id"].as_str().unwrap_or("");
            if get_token().is_empty() {
                set_notice(user_id, "Log in under ReviewDB Settings to block users.", true);
            } else if !author_id.is_empty() {
                match api_call(
                    "/blocks",
                    "PATCH",
                    Some(json!({"action": "block", "discordId": author_id})),
                ) {
                    Ok(reply) => {
                        let msg = reply["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("User blocked on ReviewDB.");
                        set_notice(user_id, msg, false);
                    }
                    Err(err) => set_notice(user_id, err, true),
                }
            }
        }
        _ => {}
    }

    if user_id.is_empty() {
        return json!({ "title": "Reviews" });
    }
    render_reviews(request)
}

fn render_reviews(request: &Value) -> Value {
    let user_id = request["user_id"].as_str().unwrap_or("");
    if user_id.is_empty() {
        return json!({
            "title": "Reviews",
            "subtitle": "",
            "notice": { "text": "No user ID available for this profile.", "error": true },
            "entries": []
        });
    }

    let settings = host(json!({"op": "settings"}));
    let mut flags = 0u32;
    if settings["disable_ads"].as_bool().unwrap_or(false) {
        flags |= FLAG_NO_ADS;
    }
    if settings["disable_warnings"].as_bool().unwrap_or(false) {
        flags |= FLAG_NO_WARNINGS;
    }

    let offset = STATE
        .lock()
        .unwrap()
        .offsets
        .get(user_id)
        .copied()
        .unwrap_or(0);

    let reviews_res = api_call(
        &format!("/users/{user_id}/reviews?flags={flags}&offset={offset}"),
        "GET",
        None,
    );

    let review_count = reviews_res.as_ref().ok().and_then(|page| page["reviewCount"].as_u64());
    let rating = if review_count == Some(0) {
        Some(0)
    } else if review_count.is_some() {
        api_call(&format!("/users/{user_id}/rating"), "GET", None)
            .ok().and_then(|response| response["rating"].as_i64())
    } else {
        None
    };

    let logged_in = !get_token().is_empty();
    let mut votes_map: HashMap<i64, bool> = HashMap::new();
    if logged_in
        && let Ok(v_resp) = api_call(&format!("/users/{user_id}/reviews/votes"), "GET", None)
        && let Some(arr) = v_resp["votes"].as_array()
    {
        for vote in arr {
            let rid = vote["reviewID"]
                .as_i64()
                .or_else(|| vote["reviewId"].as_i64())
                .unwrap_or(0);
            if rid != 0
                && let Some(is_up) = vote["isUpvote"].as_bool()
            {
                votes_map.insert(rid, is_up);
            }
        }
    }

    let me_id = request["current_user"]["id"].as_str().unwrap_or("");
    let target_name = request["user"]["global_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| request["user"]["username"].as_str().filter(|s| !s.is_empty()));

    let mut notice = STATE
        .lock()
        .unwrap()
        .notices
        .get(user_id)
        .map(|(text, error)| json!({"text": text, "error": error}));

    let (entries, has_next) = match reviews_res {
        Ok(page) => {
            let items = page["reviews"].as_array().cloned().unwrap_or_default();
            let has_next = page["hasNextPage"].as_bool().unwrap_or(false);
            let entries: Vec<Value> = items
                .iter()
                .map(|rev| {
                    let id = rev["id"].as_i64().unwrap_or(0);
                    let rev_type = rev["type"].as_i64().unwrap_or(0);
                    let sender = &rev["sender"];
                    let author = sender["username"]
                        .as_str()
                        .unwrap_or("Unknown")
                        .to_owned();
                    let author_id = sender["discordID"].as_str().unwrap_or("").to_owned();
                    let avatar = sender["profilePhoto"].as_str().unwrap_or("").to_owned();
                    let badges: Vec<String> = sender["badges"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|b| b["name"].as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let comment = rev["comment"].as_str().unwrap_or("").to_owned();
                    let timestamp = rev["timestamp"].as_i64().unwrap_or(0);
                    let score = rev["score"].as_i64().unwrap_or(0);
                    let votable = id != 0 && rev_type == 0;
                    let is_system = id == 0 || rev_type != 0;
                    let can_delete = votable && !me_id.is_empty() && author_id == me_id;
                    let voted = votes_map.get(&id).map(|&up| if up { "up" } else { "down" });
                    json!({
                        "id": id.to_string(),
                        "author": author,
                        "author_id": author_id,
                        "avatar": avatar,
                        "subtitle": format_date(timestamp),
                        "badges": badges,
                        "comment": comment,
                        "score": score,
                        "voted": voted,
                        "votable": votable,
                        "can_delete": can_delete,
                        "is_system": is_system,
                    })
                })
                .collect();
            (entries, has_next)
        }
        Err(err) => {
            notice = Some(json!({"text": format!("Couldn't load reviews: {err}"), "error": true}));
            (Vec::new(), false)
        }
    };

    let compose = json!({
        "placeholder": target_name.map(|n| format!("Review @{n}")).unwrap_or_else(|| "Write a review...".to_owned()),
        "button": "Send"
    });

    json!({
        "title": "Reviews",
        "subtitle": "",
        "notice": notice,
        "auth_required": !logged_in,
        "compose": compose,
        "entries": entries,
        "review_count": review_count,
        "rating": rating,
        "page": (offset / PAGE_SIZE) + 1,
        "has_prev": offset > 0,
        "has_next": has_next,
    })
}
