//! Android slash command interception and native composer attachment staging.
//!
//! Tracks Phoenix's active composer `input` view and `"send"` button from the
//! UI-op stream, intercepts Workshop slash commands both pre-submit (composer
//! text) and at `POST /interactions` (structured slash-command picker), runs
//! the owning WASM plugin on a worker thread, registers output files in
//! Phoenix's `picked://` registry, and dispatches a native `"paste"` view event
//! onto the composer input so files attach cleanly to the draft.
use crate::{
    phoenix::bridge::{self, Action},
    commands::{self, CommandDef, StagedAttachment},
};
use memchr::memmem;
use phoenix_ui_mobile::{Op, Prop, Props, ViewKind, decode, encode};
use phoenix_wire::{DispatchEvent, Key, Value, decode_dispatch, encode_view_event, without_frames};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    thread,
};

const PASTE_EVENT: Key = Prop::named("paste").key();
const FILES_KEY: Key = Prop::named("files").key();
const HANDLE_KEY: Key = Prop::named("handle").key();
const NAME_KEY: Key = Prop::named("name").key();
const MIME_KEY: Key = Prop::named("mime").key();
const SIZE_KEY: Key = Prop::named("size").key();
const WIDTH_KEY: Key = Prop::named("width").key();
const HEIGHT_KEY: Key = Prop::named("height").key();
const FORCE_VALUE: Prop = Prop::named("forceValue");
const SEQ_KEY: Key = Prop::named("seq").key();
const START_KEY: Key = Prop::named("start").key();
const END_KEY: Key = Prop::named("end").key();

struct State {
    /// Live composer nodes `(node_id, current_text)`.
    composers: Vec<(i32, String)>,
    /// Most recent `input` node that registered the `"paste"` event handler.
    paste_input: Option<i32>,
    /// Live nodes with `accessibilityId == "send"`.
    send_buttons: HashSet<i32>,
    /// Live user autocomplete rows `node_id -> snowflake` (`composer.suggestion.user:<id>`).
    user_suggestions: HashMap<i32, String>,
    /// Most recently tapped user snowflake from autocomplete.
    last_suggested_user: Option<String>,
    /// Most recently active Discord channel ID observed in HTTP paths.
    last_channel_id: Option<String>,
    /// Most recently picked local files `(filename, path)` from `@picked` events.
    recent_picked: Vec<(String, PathBuf)>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        composers: Vec::new(),
        paste_input: None,
        send_buttons: HashSet::new(),
        user_suggestions: HashMap::new(),
        last_suggested_user: None,
        last_channel_id: None,
        recent_picked: Vec::new(),
    })
});

fn lock_state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn has_paste_handler(props: &Props) -> bool {
    props.iter().any(|(k, v)| {
        *k == Prop::ON
            && matches!(
                v,
                Value::Arr(items) if items.iter().any(|item| item.as_str() == Some("paste"))
            )
    })
}

fn prop_str<'a>(props: &'a Props, key: Prop) -> Option<&'a str> {
    props
        .iter()
        .find(|(k, _)| *k == key)
        .and_then(|(_, v)| v.as_str())
}

fn extract_text_prop(props: &Props) -> Option<&str> {
    for (k, v) in props {
        if *k == Prop::VALUE
            && let Some(text) = v.as_str()
        {
            return Some(text);
        }
        if *k == FORCE_VALUE
            && let Some(text) = v.field(Prop::TEXT.key()).and_then(Value::as_str)
        {
            return Some(text);
        }
    }
    None
}

fn upsert_composer(state: &mut State, id: i32, text: Option<&str>) {
    if let Some((_, existing)) = state.composers.iter_mut().find(|(cid, _)| *cid == id) {
        if let Some(text) = text {
            *existing = text.to_owned();
        }
    } else {
        state
            .composers
            .push((id, text.unwrap_or_default().to_owned()));
        if state.composers.len() > 8 {
            state.composers.remove(0);
        }
    }
}

/// Observe Android UI-op batches to track the live composer input and send button.
pub fn observe_ops(batch: &[u8]) {
    let quick_hit = memmem::find(batch, b"composer").is_some()
        || memmem::find(batch, b"paste").is_some()
        || memmem::find(batch, b"send").is_some();
    if !quick_hit {
        let tracked = {
            let state = lock_state();
            if state.composers.is_empty() && state.send_buttons.is_empty() {
                return;
            }
            let mut ids: Vec<i32> = state.composers.iter().map(|(id, _)| *id).collect();
            ids.extend(state.send_buttons.iter().copied());
            ids
        };
        if !tracked
            .iter()
            .any(|id| memmem::find(batch, &id.to_le_bytes()).is_some())
        {
            return;
        }
    }

    let Ok(ops) = decode(batch) else {
        return;
    };
    let mut state = lock_state();
    for op in &ops {
        match op {
            Op::Create { id, kind, props } => {
                let aid = prop_str(props, Prop::ACCESSIBILITY_ID);
                let paste = *kind == ViewKind::Input && has_paste_handler(props);
                if paste {
                    state.paste_input = Some(*id);
                }
                if aid == Some("composer") || paste {
                    upsert_composer(&mut state, *id, extract_text_prop(props));
                }
                if aid == Some("send") {
                    state.send_buttons.insert(*id);
                }
                if let Some(uid) = aid.and_then(|s| s.strip_prefix("composer.suggestion.user:"))
                    && !uid.is_empty()
                    && uid.bytes().all(|b| b.is_ascii_digit())
                {
                    state.user_suggestions.insert(*id, uid.to_owned());
                }
            }
            Op::Update { id, props } => {
                if let Some(aid) = prop_str(props, Prop::ACCESSIBILITY_ID) {
                    if aid == "composer" {
                        upsert_composer(&mut state, *id, extract_text_prop(props));
                    } else if aid == "send" {
                        state.send_buttons.insert(*id);
                    } else if let Some(uid) = aid.strip_prefix("composer.suggestion.user:")
                        && !uid.is_empty()
                        && uid.bytes().all(|b| b.is_ascii_digit())
                    {
                        state.user_suggestions.insert(*id, uid.to_owned());
                    }
                }
                if has_paste_handler(props) {
                    state.paste_input = Some(*id);
                    upsert_composer(&mut state, *id, extract_text_prop(props));
                }
                if let Some(text) = extract_text_prop(props)
                    && let Some((_, existing)) =
                        state.composers.iter_mut().find(|(cid, _)| *cid == *id)
                {
                    *existing = text.to_owned();
                }
            }
            Op::Delete { ids } => {
                for id in ids {
                    state.composers.retain(|(cid, _)| cid != id);
                    state.send_buttons.remove(id);
                    state.user_suggestions.remove(id);
                    if state.paste_input == Some(*id) {
                        state.paste_input = state.composers.last().map(|(cid, _)| *cid);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Record the active channel ID whenever Phoenix hits `/channels/<id>/...`.
pub fn observe_channel_from_path(path: &str) {
    let base = path.split(['?', '#']).next().unwrap_or(path);
    let Some(rest) = base.strip_prefix("/channels/") else {
        return;
    };
    let channel_id = rest.split('/').next().unwrap_or("");
    if !channel_id.is_empty()
        && channel_id.len() <= 22
        && channel_id.bytes().all(|b| b.is_ascii_digit())
    {
        lock_state().last_channel_id = Some(channel_id.to_owned());
    }
}

fn collect_picked_handles(val: &Value, out: &mut Vec<(Option<String>, String)>) {
    match val {
        Value::Obj(entries) => {
            let mut handle = None;
            let mut name = None;
            for (_, v) in entries {
                if let Some(s) = v.as_str() {
                    if s.starts_with("picked://") {
                        handle = Some(s.to_owned());
                    } else if s.contains('.') && !s.contains('/') && s.len() <= 128 {
                        name = Some(s.to_owned());
                    }
                }
                collect_picked_handles(v, out);
            }
            if let Some(h) = handle {
                out.push((name, h));
            }
        }
        Value::Arr(items) => {
            for item in items {
                collect_picked_handles(item, out);
            }
        }
        Value::Map(entries) => {
            for (_, v) in entries {
                collect_picked_handles(v, out);
            }
        }
        _ => {}
    }
}

fn change_text_frame(input: i32, text: &str) -> Vec<u8> {
    encode_view_event(
        input,
        Prop::CHANGE_TEXT.key(),
        &Value::Obj(vec![(Prop::TEXT.key(), Value::Str(text.to_owned()))]),
    )
}

fn force_text_op(input: i32, text: &str) -> Op {
    static SEQUENCE: AtomicI64 = AtomicI64::new(1 << 40);
    let end = Value::I32(i32::try_from(text.encode_utf16().count()).unwrap_or(i32::MAX));
    Op::Update {
        id: input,
        props: vec![(
            FORCE_VALUE,
            Value::Obj(vec![
                (
                    SEQ_KEY,
                    Value::I64(SEQUENCE.fetch_add(1, Ordering::Relaxed)),
                ),
                (Prop::TEXT.key(), Value::Str(text.to_owned())),
                (START_KEY, end.clone()),
                (END_KEY, end),
            ]),
        )],
    }
}

/// Filter `WasmRuntime.nativeDispatch` frames to track composer text, picked files,
/// and intercept pre-submit slash commands before Phoenix sends `POST /interactions`.
pub fn filter_dispatch(bytes: &[u8]) -> Action {
    let has_picked = memmem::find(bytes, b"picked://").is_some();
    if !has_picked {
        let state = lock_state();
        if state.composers.is_empty() && state.send_buttons.is_empty() {
            return Action::Pass;
        }
    }

    let Ok(items) = decode_dispatch(bytes) else {
        return Action::Pass;
    };

    let mut drop_offsets = Vec::new();
    for item in &items {
        match &item.event {
            DispatchEvent::Host { args, .. } if has_picked => {
                let mut handles = Vec::new();
                collect_picked_handles(args, &mut handles);
                for (name, handle) in handles {
                    if let Some(path) = bridge::resolve_picked_file(&handle) {
                        let fname = name.unwrap_or_else(|| {
                            path.file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("image.png")
                                .to_owned()
                        });
                        let mut state = lock_state();
                        state.recent_picked.retain(|(_, p)| p != &path);
                        state.recent_picked.push((fname, path));
                        if state.recent_picked.len() > 16 {
                            state.recent_picked.remove(0);
                        }
                    }
                }
            }
            DispatchEvent::View {
                node,
                event,
                payload,
            } => {
                if *event == Prop::CHANGE_TEXT.key() {
                    let mut state = lock_state();
                    if let Some((_, text)) = state.composers.iter_mut().find(|(cid, _)| cid == node)
                    {
                        *text = payload
                            .field(Prop::TEXT.key())
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                    }
                    continue;
                }

                if *event == Prop::PRESS.key() {
                    let mut state = lock_state();
                    if let Some(uid) = state.user_suggestions.get(node).cloned() {
                        state.last_suggested_user = Some(uid);
                    }
                }

                let is_submit = {
                    let state = lock_state();
                    (*event == Prop::SUBMIT.key()
                        && state.composers.iter().any(|(cid, _)| cid == node))
                        || (*event == Prop::PRESS.key() && state.send_buttons.contains(node))
                };
                if !is_submit || !crate::settings::config::get().plugins_enabled {
                    continue;
                }

                let snapshot = {
                    let state = lock_state();
                    state.composers.last().cloned().map(|(input, text)| {
                        (
                            input,
                            text,
                            state.paste_input.unwrap_or(input),
                            state.last_channel_id.clone(),
                            state.recent_picked.clone(),
                            state.last_suggested_user.clone(),
                        )
                    })
                };
                let Some((input, text, target_input, channel_id, recent_picked, suggested_user)) =
                    snapshot
                else {
                    continue;
                };
                if !text.trim_start().starts_with('/') {
                    continue;
                }
                let Some((cmd, mut options)) = commands::parse_slash_input(&text) else {
                    continue;
                };

                if let Some(ref uid) = suggested_user {
                    for opt in &cmd.options {
                        if opt.kind == commands::OptionKind::User
                            && let Some(val) = options.get_mut(&opt.name)
                            && val["id"].is_null()
                        {
                            *val = serde_json::json!({"id": uid});
                        }
                    }
                }

                crate::phoenix::loader::log_info(&format!(
                    "cmd: intercepted Android composer /{} (input={input}, paste={target_input}, raw={text:?}, suggested={suggested_user:?})",
                    cmd.name
                ));
                drop_offsets.push(item.offset);

                // Clear composer text both in Rust state and in Android's EditText.
                {
                    let mut state = lock_state();
                    if let Some((_, existing)) =
                        state.composers.iter_mut().find(|(cid, _)| *cid == input)
                    {
                        existing.clear();
                    }
                    state.last_suggested_user = None;
                }
                let mut attachment_paths = BTreeMap::new();
                for opt in &cmd.options {
                    if opt.kind == commands::OptionKind::Attachment
                        && let Some(val) = options.get(&opt.name)
                    {
                        let wanted = val["filename"].as_str().unwrap_or("");
                        if let Some(path) = match_picked_file(&recent_picked, wanted) {
                            attachment_paths.insert(opt.name.clone(), path);
                        }
                    }
                }

                spawn_command(
                    cmd,
                    channel_id,
                    None,
                    options,
                    attachment_paths,
                    text,
                    Some(input),
                    target_input,
                );
            }
            _ => {}
        }
    }

    if drop_offsets.is_empty() {
        Action::Pass
    } else if drop_offsets.len() == items.len() {
        Action::Drop
    } else {
        Action::Replace(without_frames(bytes, &drop_offsets))
    }
}

/// Fallback interception for `POST /interactions` when Android Phoenix submits
/// a Workshop slash command from its native structured command pill UI.
pub fn try_intercept_interaction(req_id: Option<i32>, body: &[u8]) -> bool {
    if !crate::settings::config::get().plugins_enabled {
        return false;
    }
    let Some(parsed) = commands::parse_interaction_payload(body) else {
        return false;
    };

    let (target_input, clear_input, recent_picked) = {
        let mut state = lock_state();
        state.last_channel_id = Some(parsed.channel_id.clone());
        let composer = state.composers.last().map(|(id, _)| *id);
        let paste = state.paste_input.or(composer);
        (paste, composer, state.recent_picked.clone())
    };

    crate::phoenix::loader::log_info(&format!(
        "cmd: intercepted Android POST /interactions /{} (channel={}, paste={target_input:?})",
        parsed.cmd.name, parsed.channel_id
    ));

    let mut attachment_paths = BTreeMap::new();
    for (opt_name, filename) in &parsed.attachment_filenames {
        if let Some(path) = match_picked_file(&recent_picked, filename) {
            attachment_paths.insert(opt_name.clone(), path);
        }
    }

    // Complete the dropped HTTP request with a synthetic 204 so Phoenix does not hang.
    if let Some(id) = req_id
        && let Some(reply) = crate::phoenix::transport::synthetic_http_reply(id, 204)
    {
        bridge::dispatch_deferred(reply);
    }

    let Some(target_input) = target_input else {
        crate::phoenix::loader::log_error("cmd: no active Android composer node to stage attachment into");
        return true;
    };

    spawn_command(
        parsed.cmd,
        Some(parsed.channel_id),
        parsed.guild_id,
        parsed.options,
        attachment_paths,
        parsed.raw_text,
        clear_input,
        target_input,
    );
    true
}

fn match_picked_file(recent: &[(String, PathBuf)], wanted: &str) -> Option<PathBuf> {
    if !wanted.is_empty()
        && let Some((_, path)) = recent
            .iter()
            .rev()
            .find(|(name, _)| name == wanted || name.ends_with(wanted))
    {
        return Some(path.clone());
    }
    recent.last().map(|(_, path)| path.clone())
}

fn image_dimensions(path: &std::path::Path) -> Option<(i32, i32)> {
    let header = std::fs::read(path).ok()?;
    if header.len() >= 10 && (&header[..6] == b"GIF89a" || &header[..6] == b"GIF87a") {
        let w = i32::from(u16::from_le_bytes([header[6], header[7]]));
        let h = i32::from(u16::from_le_bytes([header[8], header[9]]));
        return (w > 0 && h > 0).then_some((w, h));
    }
    if header.len() >= 24 && &header[..8] == b"\x89PNG\r\n\x1a\n" {
        let w = i32::try_from(u32::from_be_bytes([
            header[16], header[17], header[18], header[19],
        ]))
        .ok()?;
        let h = i32::try_from(u32::from_be_bytes([
            header[20], header[21], header[22], header[23],
        ]))
        .ok()?;
        return (w > 0 && h > 0).then_some((w, h));
    }
    None
}

fn stage_attachments_in_composer(target_input: i32, attachments: &[StagedAttachment]) -> bool {
    let mut file_objs = Vec::with_capacity(attachments.len());
    for att in attachments {
        let Some(handle) = bridge::register_picked_file(&att.path, &att.mime_type) else {
            crate::phoenix::loader::log_error(&format!(
                "cmd: failed to register {} in Phoenix picked:// registry",
                att.path.display()
            ));
            continue;
        };
        let size = std::fs::metadata(&att.path).map(|m| m.len()).unwrap_or(0);
        let size_val = i32::try_from(size)
            .map(Value::I32)
            .unwrap_or_else(|_| Value::I64(size as i64));
        let (width_val, height_val) = match image_dimensions(&att.path) {
            Some((w, h)) => (Value::I32(w), Value::I32(h)),
            None => (Value::Null, Value::Null),
        };
        crate::phoenix::loader::log_info(&format!(
            "cmd: registered {} ({}, {} bytes) -> {handle}",
            att.filename, att.mime_type, size
        ));
        file_objs.push(Value::Obj(vec![
            (HANDLE_KEY, Value::Str(handle)),
            (NAME_KEY, Value::Str(att.filename.clone())),
            (MIME_KEY, Value::Str(att.mime_type.clone())),
            (SIZE_KEY, size_val),
            (WIDTH_KEY, width_val),
            (HEIGHT_KEY, height_val),
        ]));
    }
    if file_objs.is_empty() {
        return false;
    }

    let payload = Value::Obj(vec![(FILES_KEY, Value::Arr(file_objs))]);
    let frame = encode_view_event(target_input, PASTE_EVENT, &payload);
    let ok = bridge::inject_view_event(&frame);
    crate::phoenix::loader::log_info(&format!(
        "cmd: dispatched paste event for {} attachment(s) to composer node {target_input} (ok={ok})",
        attachments.len()
    ));
    ok
}

#[allow(clippy::too_many_arguments)]
fn spawn_command(
    cmd: CommandDef,
    channel_id: Option<String>,
    guild_id: Option<String>,
    options: BTreeMap<String, serde_json::Value>,
    attachment_paths: BTreeMap<String, PathBuf>,
    raw_text: String,
    clear_input: Option<i32>,
    target_input: i32,
) {
    let _ = thread::Builder::new()
        .name("workshop-cmd".into())
        .spawn(move || {
            if let Some(input) = clear_input {
                let _ = bridge::inject_view_event(&change_text_frame(input, ""));
                let _ = bridge::apply_ops(&encode(&[force_text_op(input, "")]));
            }
            let channel_id = channel_id
                .or_else(crate::plugins::context::selected_channel_id)
                .unwrap_or_default();
            match commands::execute_command(
                &cmd,
                &channel_id,
                guild_id.as_deref(),
                options,
                attachment_paths,
                &raw_text,
            ) {
                Ok(outcome) => {
                    if let Some(err) = outcome.error {
                        crate::phoenix::loader::log_error(&format!("cmd: /{} error: {err}", cmd.name));
                    }
                    if !outcome.attachments.is_empty() {
                        let current_target = {
                            let state = lock_state();
                            state
                                .paste_input
                                .or_else(|| state.composers.last().map(|(id, _)| *id))
                                .unwrap_or(target_input)
                        };
                        stage_attachments_in_composer(current_target, &outcome.attachments);
                    }
                }
                Err(err) => {
                    crate::phoenix::loader::log_error(&format!("cmd: /{} failed: {err:#}", cmd.name));
                }
            }
        });
}
