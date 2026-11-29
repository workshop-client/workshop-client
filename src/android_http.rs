//! Android HTTP request/response interception over Phoenix's `Networking.request` / `@http` bridge.
use crate::android_bridge::Action;
use phoenix_wire::{DispatchEvent, HostCall, Key, Value, decode_dispatch, edit_frames};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, OnceLock, PoisonError},
};

#[derive(Clone, Copy)]
struct RequestKeys {
    module: u16,
    method_id: u16,
    id: Key,
    method: Key,
    url: Key,
    headers: Option<Key>,
}

#[derive(Clone, Copy)]
struct HttpEventKeys {
    event: u16,
    status: Option<Key>,
}

struct InFlight {
    method: String,
    path: String,
}

static REQ_KEYS: OnceLock<RequestKeys> = OnceLock::new();
static HTTP_KEYS: OnceLock<HttpEventKeys> = OnceLock::new();
static IN_FLIGHT: LazyLock<Mutex<HashMap<i32, InFlight>>> = LazyLock::new(Mutex::default);

fn api_path(url: &str) -> Option<&str> {
    let slash = url.strip_prefix("https://")?.find('/')? + "https://".len();
    let path = &url[slash..];
    // Strip `/api/v9`, `/api/v10`, or `/api` so paths match `/users/...`, `/channels/...`.
    if let Some(rest) = path.strip_prefix("/api/") {
        if let Some(after_ver) = rest.strip_prefix('v')
            && let Some((ver, tail)) = after_ver.split_once('/')
            && !ver.is_empty()
            && ver.bytes().all(|b| b.is_ascii_digit())
        {
            let tail_offset = path.len() - tail.len() - 1;
            return Some(&path[tail_offset..]);
        }
        let rest_offset = path.len() - rest.len() - 1;
        return Some(&path[rest_offset..]);
    }
    Some(path)
}

fn discover_request_keys(call: &HostCall) -> Option<RequestKeys> {
    let Value::Obj(fields) = &call.args else {
        return None;
    };
    let mut url_key = None;
    let mut method_key = None;
    let mut id_key = None;
    let mut headers_key = None;

    for (key, value) in fields {
        match value {
            Value::Str(s) if s.starts_with("https://") && s.contains("/api/") => {
                url_key = Some(*key);
            }
            Value::Str(s)
                if matches!(
                    s.as_str(),
                    "GET" | "POST" | "PATCH" | "PUT" | "DELETE" | "HEAD"
                ) =>
            {
                method_key = Some(*key);
            }
            Value::I32(_) if id_key.is_none() => {
                id_key = Some(*key);
            }
            Value::Arr(items)
                if headers_key.is_none()
                    && items.iter().any(|item| {
                        matches!(item, Value::Arr(pair) if pair.len() == 2
                            && matches!(pair[0], Value::Str(_))
                            && matches!(pair[1], Value::Str(_)))
                    }) =>
            {
                headers_key = Some(*key);
            }
            _ => {}
        }
    }

    let keys = RequestKeys {
        module: call.module,
        method_id: call.method,
        id: id_key?,
        method: method_key?,
        url: url_key?,
        headers: headers_key,
    };
    let _ = REQ_KEYS.set(keys);
    crate::android::log_info(&format!(
        "http: discovered Networking.request ({}.{})",
        keys.module, keys.method_id
    ));
    Some(keys)
}

fn is_message_send(method: &str, path: &str) -> bool {
    let base = path.split('?').next().unwrap_or(path);
    matches!(method, "POST" | "PATCH")
        && base.contains("/channels/")
        && (base.ends_with("/messages") || base.contains("/messages/"))
}

fn is_watched_response(method: &str, path: &str) -> bool {
    if method != "GET" {
        return false;
    }
    let base = path.split('?').next().unwrap_or(path);
    base.contains("badge")
        || base.contains("/users/") && (base.ends_with("/profile") || base.ends_with("/users/@me"))
        || base.contains("/channels/") && base.ends_with("/messages")
}

/// Intercepts non-UI `GuestHost.invoke` frames to rewrite outgoing Discord API requests.
pub fn intercept_call(head: &[u8], read_full: impl FnOnce() -> Vec<u8>) -> Action {
    if let Some(keys) = REQ_KEYS.get()
        && HostCall::target(head) != Some((keys.module, keys.method_id))
    {
        return Action::Pass;
    }
    let frame = read_full();
    let Ok(mut call) = HostCall::decode(&frame) else {
        return Action::Pass;
    };
    let Some(keys) = REQ_KEYS
        .get()
        .copied()
        .or_else(|| discover_request_keys(&call))
    else {
        return Action::Pass;
    };
    if call.module != keys.module || call.method != keys.method_id {
        return Action::Pass;
    }
    let (Some(method), Some(url)) = (
        call.args.field(keys.method).and_then(Value::as_str),
        call.args.field(keys.url).and_then(Value::as_str),
    ) else {
        return Action::Pass;
    };
    let method = method.to_owned();
    let Some(path) = api_path(url).map(str::to_owned) else {
        return Action::Pass;
    };

    if let Some(id) = call.args.field(keys.id).and_then(Value::as_i32)
        && (is_watched_response(&method, &path) || HTTP_KEYS.get().is_none())
    {
        let mut map = IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() > 256 {
            map.clear();
        }
        map.insert(
            id,
            InFlight {
                method: method.clone(),
                path: path.clone(),
            },
        );
    }

    if !crate::settings::config::get().plugins_enabled || call.body.is_empty() {
        return Action::Pass;
    }

    let rewritten = if is_message_send(&method, &path) {
        crate::messages::rewrite_json(crate::MessageEvent::Send, &call.body).map(String::into_bytes)
    } else if method == "PATCH" && path.contains("/users/@me") {
        crate::plugin_events::request_cleanup(&method, &path, &call.body)
    } else {
        None
    };

    let Some(body) = rewritten else {
        return Action::Pass;
    };
    call.body = body;
    if let (Some(headers_key), Value::Obj(fields)) = (keys.headers, &mut call.args) {
        for (key, value) in fields.iter_mut() {
            if *key == headers_key
                && let Value::Arr(pairs) = value
            {
                pairs.retain(|pair| {
                    !matches!(
                        pair,
                        Value::Arr(parts) if matches!(
                            parts.first(),
                            Some(Value::Str(name)) if name.eq_ignore_ascii_case("content-length")
                        )
                    )
                });
            }
        }
    }
    Action::Replace(call.encode())
}

fn rewrite_message_list(body: &[u8]) -> Option<Vec<u8>> {
    let mut list: serde_json::Value = serde_json::from_slice(body).ok()?;
    let items = list.as_array_mut()?;
    let mut changed = false;
    for msg in items {
        let Some(content) = msg.get("content").and_then(|v| v.as_str()) else {
            continue;
        };
        let cleaned = crate::plugins::transform(crate::MessageEvent::Receive, content);
        if cleaned != content {
            msg["content"] = cleaned.into();
            changed = true;
        }
    }
    changed.then(|| serde_json::to_vec(&list).ok()).flatten()
}

/// Intercepts `@http` response frames in `WasmRuntime.nativeDispatch`.
pub fn filter_dispatch(bytes: &[u8]) -> Action {
    let Some(req_keys) = REQ_KEYS.get().copied() else {
        return Action::Pass;
    };
    if IN_FLIGHT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty()
    {
        return Action::Pass;
    }
    let Ok(items) = decode_dispatch(bytes) else {
        return Action::Pass;
    };

    let mut edits = Vec::new();
    for item in items {
        let DispatchEvent::Host { event, args, body } = item.event else {
            continue;
        };
        if let Some(http_keys) = HTTP_KEYS.get() {
            if event != http_keys.event {
                continue;
            }
        } else {
            // Require both an HTTP status (100..=599) and a non-empty body so we never
            // misidentify @timer or @ws frames that reuse small numeric IDs.
            let has_status = matches!(&args, Value::Obj(fields) if fields.iter().any(|(k, v)| {
                *k != req_keys.id && v.as_i32().is_some_and(|code| (100..=599).contains(&code))
            }));
            if !has_status || body.is_empty() {
                continue;
            }
        }
        let Some(id) = args.field(req_keys.id).and_then(Value::as_i32) else {
            continue;
        };
        let in_flight = IN_FLIGHT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        let Some(in_flight) = in_flight else {
            continue;
        };

        let http_keys = *HTTP_KEYS.get_or_init(|| {
            let status = if let Value::Obj(fields) = &args {
                fields.iter().find_map(|(k, v)| {
                    (*k != req_keys.id)
                        .then_some(v.as_i32())
                        .flatten()
                        .filter(|&code| (100..=599).contains(&code))
                        .map(|_| *k)
                })
            } else {
                None
            };
            crate::android::log_info(&format!(
                "http: discovered @http event ({event}, status_key={status:?})"
            ));
            HttpEventKeys { event, status }
        });

        let status = http_keys
            .status
            .and_then(|k| args.field(k))
            .and_then(Value::as_i32)
            .unwrap_or(200) as u16;

        let base = in_flight.path.split('?').next().unwrap_or(&in_flight.path);
        if base.ends_with("/users/@me") {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
                crate::plugin_context::observe(&value);
            }
            continue;
        }

        if !crate::settings::config::get().plugins_enabled {
            continue;
        }

        let new_body = if base.contains("/channels/") && base.ends_with("/messages") {
            rewrite_message_list(body)
        } else if base.contains("badge") || (base.contains("/users/") && base.ends_with("/profile"))
        {
            if base.ends_with("/profile")
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
                && (val["user"]["email"].is_string() || val["user"]["mfa_enabled"].is_boolean())
            {
                crate::plugin_context::observe(&val["user"]);
            }
            let result = crate::plugin_events::http_response(
                &in_flight.method,
                &in_flight.path,
                status,
                body,
            )
            .map(|(_, body)| body);
            if base.contains("badge") || result.is_some() {
                crate::android::log_info(&format!(
                    "http: {} {} (status={status}, transformed={}, identity={})",
                    in_flight.method,
                    base,
                    result.is_some(),
                    !crate::plugin_context::current_user().is_null()
                ));
            }
            result
        } else {
            None
        };

        if let Some(new_body) = new_body {
            let frame = &bytes[item.offset..item.offset + item.len];
            let head_len = frame.len().saturating_sub(body.len());
            let mut replaced = Vec::with_capacity(head_len + new_body.len());
            replaced.extend_from_slice(&frame[..head_len]);
            replaced.extend_from_slice(&new_body);
            edits.push((item.offset, Some(replaced)));
        }
    }

    if edits.is_empty() {
        Action::Pass
    } else {
        Action::Replace(edit_frames(bytes, &edits))
    }
}
