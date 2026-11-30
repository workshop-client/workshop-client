//! Phoenix HTTP request and response adapter for Linux desktop and Android.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod platform {
    use phoenix_hook::{image::Image, x86::Abi};
    use phoenix_sigs::{
        desktop,
        http::{DesktopHttpTransport, RequestLayout},
    };
    use std::{
        ffi::c_void,
        sync::{
            Arc, OnceLock,
            atomic::{AtomicPtr, Ordering},
        },
    };
    #[repr(C)]
    struct Future {
        data: *mut c_void,
        vtable: *const c_void,
    }
    #[repr(C)]
    struct PollResult {
        headers: [u64; 12],
        body: Vector,
        status: u16,
        padding: [u8; 6],
    }
    type Poll = unsafe fn(*mut c_void, *mut c_void) -> PollResult;
    type Dealloc = unsafe extern "C" fn(*mut u8, usize, usize);
    static REQUESTS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<usize, (String, String)>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    type Send = unsafe fn(*const c_void, *mut c_void) -> Future;
    type Alloc = unsafe extern "C" fn(usize, usize) -> *mut u8;
    struct Host {
        send: Send,
        layout: RequestLayout,
        alloc: Alloc,
        dealloc: Dealloc,
        poll: Poll,
    }
    static HOST: OnceLock<Host> = OnceLock::new();
    #[repr(C)]
    struct Vector {
        cap: usize,
        ptr: *mut u8,
        len: usize,
    }
    #[repr(C)]
    struct Bytes {
        vtable: *const Vtable,
        ptr: *const u8,
        len: usize,
        data: AtomicPtr<()>,
    }
    #[repr(C)]
    struct Vtable {
        clone: unsafe extern "C" fn(&AtomicPtr<()>, *const u8, usize) -> Bytes,
        vector: unsafe extern "C" fn(*mut (), *const u8, usize) -> Vector,
        mutable: unsafe extern "C" fn(*mut (), *const u8, usize) -> Bytes,
        unique: unsafe extern "C" fn(&AtomicPtr<()>) -> bool,
        drop: unsafe extern "C" fn(*mut (), *const u8, usize),
    }
    static TABLE: Vtable = Vtable {
        clone: clone_bytes,
        vector: vector_bytes,
        mutable: mutable_bytes,
        unique: unique_bytes,
        drop: drop_bytes,
    };
    fn owned(bytes: Vec<u8>) -> Bytes {
        let owner = Arc::new(bytes);
        let ptr = owner.as_ptr();
        let len = owner.len();
        Bytes {
            vtable: &TABLE,
            ptr,
            len,
            data: AtomicPtr::new(Arc::into_raw(owner).cast_mut().cast()),
        }
    }
    unsafe extern "C" fn clone_bytes(data: &AtomicPtr<()>, ptr: *const u8, len: usize) -> Bytes {
        let raw = data.load(Ordering::Relaxed);
        unsafe {
            Arc::increment_strong_count(raw.cast::<Vec<u8>>());
        }
        Bytes {
            vtable: &TABLE,
            ptr,
            len,
            data: AtomicPtr::new(raw),
        }
    }
    unsafe extern "C" fn drop_bytes(data: *mut (), _: *const u8, _: usize) {
        unsafe {
            drop(Arc::from_raw(data.cast::<Vec<u8>>()));
        }
    }
    unsafe extern "C" fn unique_bytes(_: &AtomicPtr<()>) -> bool {
        false
    }
    unsafe extern "C" fn mutable_bytes(data: *mut (), ptr: *const u8, len: usize) -> Bytes {
        Bytes {
            vtable: &TABLE,
            ptr,
            len,
            data: AtomicPtr::new(data),
        }
    }
    unsafe extern "C" fn vector_bytes(data: *mut (), ptr: *const u8, len: usize) -> Vector {
        let output = unsafe { (HOST.get().unwrap().alloc)(len.max(1), 1) };
        if output.is_null() {
            std::process::abort();
        }
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, output, len);
            drop_bytes(data, ptr, len);
        }
        Vector {
            cap: len.max(1),
            ptr: output,
            len,
        }
    }
    pub fn install() -> anyhow::Result<()> {
        crate::phoenix::access::supported_build()?;
        let image = unsafe { Image::loaded() }
            .into_iter()
            .find(|i| i.file_name() == "discord-phoenix")
            .ok_or_else(|| anyhow::anyhow!("Phoenix image missing"))?;
        let found = DesktopHttpTransport::locate(&image).map_err(anyhow::Error::msg)?;
        let alloc = found
            .host_alloc
            .ok_or_else(|| anyhow::anyhow!("host allocator missing"))?;
        let dealloc = found
            .host_dealloc
            .ok_or_else(|| anyhow::anyhow!("host deallocator missing"))?;
        // The extent scanner cannot follow this build's stack-spilled sret pointer.
        // In that case validate the observed 128-byte copy and status-at-0x78 stores.
        let stack_layout = image
            .function_bounds(found.poll_fn)
            .and_then(|(start, end)| image.read(start, end - start))
            .is_some_and(|code| {
                code.windows(10)
                    .any(|bytes| bytes == [0xb9, 0x80, 0, 0, 0, 0x48, 0x89, 0xc7, 0xf3, 0xa4])
                    && code
                        .windows(5)
                        .any(|bytes| bytes == [0x66, 0x44, 0x89, 0x42, 0x78])
            });
        if !(122..=size_of::<PollResult>()).contains(&found.poll_result)
            && !(found.poll_result == 0 && stack_layout)
        {
            anyhow::bail!("HTTP poll result layout is unverified");
        }
        let pro = desktop::Prologues::of(Abi::of(&image)).frame;
        let trampoline = unsafe {
            image.hook_entry(
                found.send_fn,
                pro.pattern,
                pro.len,
                send as *const () as usize,
            )?
        };
        HOST.set(Host {
            send: unsafe { std::mem::transmute::<usize, Send>(trampoline) },
            layout: found.request,
            alloc: unsafe { std::mem::transmute::<usize, Alloc>(alloc) },
            dealloc: unsafe { std::mem::transmute::<usize, Dealloc>(dealloc) },
            poll: unsafe { std::mem::transmute::<usize, Poll>(found.poll_fn) },
        })
        .map_err(|_| anyhow::anyhow!("send hook already installed"))?;
        let writes = found
            .poll_slots
            .iter()
            .map(|&slot| (slot, poll as *const () as usize))
            .collect::<Vec<_>>();
        unsafe {
            image.swap_words(&writes)?;
        }
        Ok(())
    }
    unsafe fn send(this: *const c_void, request: *mut c_void) -> Future {
        let host = HOST.get().unwrap();
        let _ = std::panic::catch_unwind(|| unsafe {
            if request.is_null() || !crate::settings::config::get().plugins_enabled {
                return;
            }
            if request.byte_add(host.layout.method).cast::<u8>().read() != 2 {
                return;
            }
            let url = &*request.byte_add(host.layout.url).cast::<Vector>();
            if url.len > 8192 || url.ptr.is_null() {
                return;
            }
            let Ok(url) = std::str::from_utf8(std::slice::from_raw_parts(url.ptr, url.len)) else {
                return;
            };
            // Only exact create-message endpoints, never auth, uploads, or other API calls.
            let path = url.split('?').next().unwrap_or(url);
            let Some((_, tail)) = path.rsplit_once("/channels/") else {
                return;
            };
            let Some(channel) = tail.strip_suffix("/messages") else {
                return;
            };
            if channel.is_empty() || !channel.bytes().all(|c| c.is_ascii_digit()) {
                return;
            }
            let body = request.byte_add(host.layout.body).cast::<u64>();
            if body.read() != 1 {
                return;
            }
            let bytes = &mut *body.add(1).cast::<Bytes>();
            if bytes.ptr.is_null() || bytes.len > 1024 * 1024 {
                return;
            }
            let raw = std::slice::from_raw_parts(bytes.ptr, bytes.len);
            let Some(rewritten) = crate::phoenix::messages::rewrite_json(crate::MessageEvent::Send, raw)
            else {
                return;
            };
            let replacement = owned(rewritten.into_bytes());
            let old = std::ptr::replace(bytes, replacement);
            ((*old.vtable).drop)(old.data.load(Ordering::Relaxed), old.ptr, old.len);
        });
        let observed = std::panic::catch_unwind(|| unsafe {
            if request.is_null() {
                return None;
            }
            let tag = request.byte_add(host.layout.method).cast::<u8>().read();
            let method = *[
                "OPTIONS", "GET", "POST", "PUT", "DELETE", "HEAD", "TRACE", "CONNECT", "PATCH",
                "QUERY",
            ]
            .get(tag as usize)?;
            let url = &*request.byte_add(host.layout.url).cast::<Vector>();
            if url.ptr.is_null() || url.len > 8192 {
                return None;
            }
            let url = std::str::from_utf8(std::slice::from_raw_parts(url.ptr, url.len)).ok()?;
            let path = if url.starts_with('/') {
                url
            } else {
                let rest = url.strip_prefix("https://")?;
                let (host, path) = rest.split_once('/')?;
                if !["discord.com", "canary.discord.com", "ptb.discord.com"].contains(&host) {
                    return None;
                }
                &url[url.len() - path.len() - 1..]
            };
            let path = if let Some(rest) = path.strip_prefix("/api/") {
                if rest.starts_with('v') {
                    rest.find('/').map(|at| &rest[at..]).unwrap_or(path)
                } else {
                    &path[4..]
                }
            } else {
                path
            };
            Some((method.to_owned(), path.to_owned()))
        })
        .ok()
        .flatten();
        if let Some((method, path)) = &observed {
            let _ = std::panic::catch_unwind(|| unsafe {
                if request.is_null() {
                    return;
                }
                let body = request.byte_add(host.layout.body).cast::<u64>();
                if body.read() != 1 {
                    return;
                }
                let bytes = &mut *body.add(1).cast::<Bytes>();
                if bytes.ptr.is_null() || bytes.len > 1024 * 1024 {
                    return;
                }
                let raw = std::slice::from_raw_parts(bytes.ptr, bytes.len);
                if let Some(rewritten) = crate::plugins::events::request_cleanup(method, path, raw) {
                    let old = std::ptr::replace(bytes, owned(rewritten));
                    ((*old.vtable).drop)(old.data.load(Ordering::Relaxed), old.ptr, old.len);
                }
            });
        }
        let future = unsafe { (host.send)(this, request) };
        if let Some(observed) = observed
            && !future.data.is_null()
        {
            let mut requests = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
            if requests.len() >= 4096 {
                requests.clear();
            }
            requests.insert(future.data as usize, observed);
        }
        future
    }

    unsafe fn poll(future: *mut c_void, cx: *mut c_void) -> PollResult {
        let host = HOST.get().unwrap();
        let mut result = unsafe { (host.poll)(future, cx) };
        if result.headers[0] == u64::MAX - 1 {
            return result;
        }
        let request = REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(future as usize));
        if result.headers[0] == u64::MAX {
            return result;
        }
        if let Some((method, path)) = request {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                if result.body.len > 8 * 1024 * 1024
                    || result.body.len > result.body.cap
                    || result.body.ptr.is_null()
                {
                    return;
                }
                let bytes = std::slice::from_raw_parts(result.body.ptr, result.body.len);
                let Some((status, body)) =
                    crate::plugins::events::http_response(&method, &path, result.status, bytes)
                else {
                    return;
                };
                if body.len() > 8 * 1024 * 1024 {
                    return;
                }
                if body.len() <= result.body.cap {
                    std::ptr::copy_nonoverlapping(body.as_ptr(), result.body.ptr, body.len());
                    result.body.len = body.len();
                } else {
                    let ptr = (host.alloc)(body.len(), 1);
                    if ptr.is_null() {
                        return;
                    }
                    std::ptr::copy_nonoverlapping(body.as_ptr(), ptr, body.len());
                    if result.body.cap > 0 {
                        (host.dealloc)(result.body.ptr, result.body.cap, 1);
                    }
                    result.body = Vector {
                        cap: body.len(),
                        ptr,
                        len: body.len(),
                    };
                }
                result.status = status;
            }));
        }
        result
    }
}
#[cfg(target_os = "android")]
mod platform {
    use crate::phoenix::bridge::Action;
    use phoenix_wire::{
        DispatchEvent, HostCall, Key, Value, decode_dispatch, edit_frames, put_i32_len, put_value,
    };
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
        crate::phoenix::loader::log_info(&format!(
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
            || crate::commands::is_command_index_path(base)
            || base.contains("/users/")
                && (base.ends_with("/profile") || base.ends_with("/users/@me"))
            || base.contains("/channels/") && base.ends_with("/messages")
    }

    /// Builds a synthetic `@http` dispatch frame (`kind = 3`) to finish a dropped request cleanly.
    pub fn synthetic_http_reply(id: i32, status: i32) -> Option<Vec<u8>> {
        let req_keys = REQ_KEYS.get().copied()?;
        let http_keys = HTTP_KEYS.get().copied()?;
        let mut fields = vec![(req_keys.id, Value::I32(id))];
        if let Some(status_key) = http_keys.status {
            fields.push((status_key, Value::I32(status)));
        }
        let mut args_bytes = Vec::new();
        put_value(&mut args_bytes, &Value::Obj(fields));
        let mut out = Vec::with_capacity(16 + args_bytes.len());
        out.extend_from_slice(&[3, 0]);
        out.extend_from_slice(&req_keys.module.to_le_bytes());
        out.extend_from_slice(&http_keys.event.to_le_bytes());
        out.extend_from_slice(&[0; 6]);
        put_i32_len(&mut out, args_bytes.len());
        out.extend_from_slice(&args_bytes);
        Some(out)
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
        crate::commands::android::observe_channel_from_path(&path);
        if method == "GET" {
            crate::profiles::android::observe_request(&path);
        }

        let req_id = call.args.field(keys.id).and_then(Value::as_i32);
        if method == "POST"
            && path.split('?').next() == Some("/interactions")
            && !call.body.is_empty()
            && crate::commands::android::try_intercept_interaction(req_id, &call.body)
        {
            return Action::Drop;
        }

        let reviewdb_consent = method == "POST"
            && req_id
                .is_some_and(|id| crate::profiles::android::track_reviewdb_consent(url, &path, id));

        if let Some(id) = req_id
            && (reviewdb_consent
                || is_watched_response(&method, &path)
                || HTTP_KEYS.get().is_none())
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
            crate::phoenix::messages::rewrite_json(crate::MessageEvent::Send, &call.body)
                .map(String::into_bytes)
        } else if method == "PATCH" && path.contains("/users/@me") {
            crate::plugins::events::request_cleanup(&method, &path, &call.body)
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
        crate::plugins::context::observe_users_in_value(&list);
        let items = list.as_array_mut()?;
        let mut changed = false;
        for msg in items {
            let Some(content) = msg.get("content").and_then(|v| v.as_str()) else {
                continue;
            };
            let cleaned = crate::plugins::catalog::transform(crate::MessageEvent::Receive, content);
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
                crate::phoenix::loader::log_info(&format!(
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
                    crate::plugins::context::observe(&value);
                }
                continue;
            }

            if !crate::settings::config::get().plugins_enabled {
                continue;
            }

            let new_body = if base == "/oauth2/authorize" {
                crate::profiles::android::complete_reviewdb_consent(id, status, body)
            } else if base.contains("/channels/") && base.ends_with("/messages") {
                rewrite_message_list(body)
            } else if base.contains("badge")
                || crate::commands::is_command_index_path(base)
                || (base.contains("/users/") && base.ends_with("/profile"))
            {
                if base.ends_with("/profile")
                    && let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
                    && (val["user"]["email"].is_string() || val["user"]["mfa_enabled"].is_boolean())
                {
                    crate::plugins::context::observe(&val["user"]);
                }
                let result = crate::plugins::events::http_response(
                    &in_flight.method,
                    &in_flight.path,
                    status,
                    body,
                )
                .map(|(_, body)| body);
                if base.contains("badge") || result.is_some() {
                    crate::phoenix::loader::log_info(&format!(
                        "http: {} {} (status={status}, transformed={}, identity={})",
                        in_flight.method,
                        base,
                        result.is_some(),
                        !crate::plugins::context::current_user().is_null()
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
}
pub use platform::*;
