//! Generic cross-platform slash command API for Workshop WASM plugins.
#[cfg(target_os = "android")]
pub(crate) mod android;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod desktop;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub const WORKSHOP_APP_ID: &str = "1000000000000000001";
const COMMAND_ID_BASE: u64 = 1_000_000_000_000_000_100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OptionKind {
    String = 3,
    Integer = 4,
    Boolean = 5,
    User = 6,
    Channel = 7,
    Role = 8,
    Number = 10,
    Attachment = 11,
}

impl OptionKind {
    fn from_value(v: &Value) -> Option<Self> {
        if let Some(s) = v.as_str() {
            return match s.to_ascii_lowercase().as_str() {
                "string" | "str" | "text" => Some(Self::String),
                "integer" | "int" => Some(Self::Integer),
                "boolean" | "bool" => Some(Self::Boolean),
                "user" => Some(Self::User),
                "channel" => Some(Self::Channel),
                "role" => Some(Self::Role),
                "number" | "float" => Some(Self::Number),
                "attachment" | "file" | "image" => Some(Self::Attachment),
                _ => None,
            };
        }
        match v.as_u64()? {
            3 => Some(Self::String),
            4 => Some(Self::Integer),
            5 => Some(Self::Boolean),
            6 => Some(Self::User),
            7 => Some(Self::Channel),
            8 => Some(Self::Role),
            10 => Some(Self::Number),
            11 => Some(Self::Attachment),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CommandOption {
    pub name: String,
    pub description: String,
    pub kind: OptionKind,
    pub required: bool,
}

#[derive(Clone, Debug)]
pub struct CommandDef {
    pub plugin_id: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub options: Vec<CommandOption>,
}

#[derive(Clone, Debug)]
pub struct StagedAttachment {
    pub path: PathBuf,
    pub filename: String,
    pub mime_type: String,
}

#[derive(Clone, Debug)]
pub struct CommandOutcome {
    pub attachments: Vec<StagedAttachment>,
    pub error: Option<String>,
}

static CACHE: LazyLock<Mutex<BTreeMap<String, Vec<CommandDef>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn query_plugin_commands(plugin: &crate::plugins::catalog::Plugin) -> Vec<CommandDef> {
    let Ok(Value::Array(items)) =
        crate::plugins::events::dispatch(plugin, json!({"type": "commands"}))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.into_iter().take(16) {
        let Some(name) = item["name"].as_str().filter(|s| valid_ident(s)) else {
            continue;
        };
        let description = item["description"]
            .as_str()
            .unwrap_or("Workshop plugin command")
            .trim()
            .chars()
            .take(100)
            .collect::<String>();
        let mut options = Vec::new();
        if let Some(opt_arr) = item["options"].as_array() {
            for opt in opt_arr.iter().take(12) {
                let Some(opt_name) = opt["name"].as_str().filter(|s| valid_ident(s)) else {
                    continue;
                };
                let Some(kind) = OptionKind::from_value(&opt["type"]) else {
                    continue;
                };
                let opt_desc = opt["description"]
                    .as_str()
                    .unwrap_or("Option")
                    .trim()
                    .chars()
                    .take(100)
                    .collect::<String>();
                let required = opt["required"].as_bool().unwrap_or(false);
                options.push(CommandOption {
                    name: opt_name.to_owned(),
                    description: opt_desc,
                    kind,
                    required,
                });
            }
        }
        out.push(CommandDef {
            plugin_id: plugin.id.clone(),
            id: String::new(),
            name: name.to_owned(),
            description,
            options,
        });
    }
    out
}

pub fn invalidate_plugin(plugin_id: &str) {
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(plugin_id);
}

/// Return all slash commands currently provided by enabled Workshop plugins.
pub fn registered() -> Vec<CommandDef> {
    let config = crate::settings::config::get();
    if !config.plugins_enabled {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut next_id = COMMAND_ID_BASE;
    for plugin in crate::plugins::catalog::list()
        .iter()
        .filter(|p| crate::plugins::catalog::enabled(p, &config))
    {
        let cached = {
            CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&plugin.id)
                .cloned()
        };
        let cmds = match cached {
            Some(list) => list,
            None => {
                let discovered = query_plugin_commands(plugin);
                CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(plugin.id.clone(), discovered.clone());
                discovered
            }
        };
        for mut cmd in cmds {
            cmd.id = next_id.to_string();
            next_id += 1;
            result.push(cmd);
        }
    }
    result
}

pub fn is_command_index_path(path: &str) -> bool {
    let base = path.split(['?', '#']).next().unwrap_or(path);
    base == "/users/@me/application-command-index"
        || (base.starts_with("/guilds/") && base.ends_with("/application-command-index"))
        || (base.starts_with("/channels/") && base.ends_with("/application-command-index"))
}

/// Inject all active Workshop slash commands into Discord's native
/// `/application-command-index` response so autocomplete and option pickers
/// work identically on Desktop Phoenix and Android Phoenix.
pub fn inject_command_index(path: &str, value: &mut Value) -> bool {
    if !is_command_index_path(path) {
        return false;
    }
    let commands = registered();
    if commands.is_empty() {
        return false;
    }
    let Some(obj) = value.as_object_mut() else {
        return false;
    };

    if !obj.contains_key("applications") {
        obj.insert("applications".into(), Value::Array(Vec::new()));
    }
    if !obj.contains_key("application_commands") {
        obj.insert("application_commands".into(), Value::Array(Vec::new()));
    }

    if let Some(apps) = obj.get_mut("applications").and_then(Value::as_array_mut) {
        apps.retain(|app| app["id"].as_str() != Some(WORKSHOP_APP_ID));
        apps.push(json!({
            "id": WORKSHOP_APP_ID,
            "name": "Workshop",
            "icon": null,
            "description": "Workshop Client local slash commands",
            "bot": {
                "id": WORKSHOP_APP_ID,
                "username": "Workshop",
                "global_name": "Workshop",
                "discriminator": "0",
                "avatar": null,
                "bot": true
            }
        }));
    }

    if let Some(list) = obj
        .get_mut("application_commands")
        .and_then(Value::as_array_mut)
    {
        list.retain(|cmd| cmd["application_id"].as_str() != Some(WORKSHOP_APP_ID));
        for cmd in &commands {
            let options: Vec<Value> = cmd
                .options
                .iter()
                .map(|opt| {
                    json!({
                        "type": opt.kind as u8,
                        "name": opt.name,
                        "description": opt.description,
                        "required": opt.required,
                    })
                })
                .collect();
            list.push(json!({
                "id": cmd.id,
                "type": 1,
                "application_id": WORKSHOP_APP_ID,
                "version": cmd.id,
                "name": cmd.name,
                "description": cmd.description,
                "dm_permission": true,
                "integration_types": [0, 1],
                "contexts": [0, 1, 2],
                "options": options,
            }));
        }
    }

    eprintln!(
        "[workshop] injected {} slash command(s) into {path}",
        commands.len()
    );
    true
}

fn extract_snowflake(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '<' | '>' | '@' | '!' | '#' | '&' | '"' | '\''));
    if !trimmed.is_empty() && trimmed.len() <= 22 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// Parse raw composer slash command text (e.g. `/petpet user:<@123456>`) against
/// the currently registered Workshop commands.
pub fn parse_slash_input(raw_text: &str) -> Option<(CommandDef, BTreeMap<String, Value>)> {
    let rest = raw_text.trim().strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts.next()?.trim().to_ascii_lowercase();
    let args_str = parts.next().unwrap_or("").trim();

    let cmd = registered().into_iter().find(|c| c.name == name)?;

    // Tokenize `key:value` pairs and positional tokens (respecting double quotes).
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    let mut positional: Vec<String> = Vec::new();
    let mut cursor = args_str;
    while !cursor.is_empty() {
        cursor = cursor.trim_start();
        if cursor.is_empty() {
            break;
        }
        // Check if this token starts with `<option_name>:`
        let mut matched_key: Option<(&str, &str)> = None;
        for opt in &cmd.options {
            if let Some(after_name) = cursor.strip_prefix(&opt.name)
                && let Some(after_colon) = after_name.strip_prefix(':')
            {
                matched_key = Some((&opt.name, after_colon));
                break;
            }
        }
        if let Some((key, after_colon)) = matched_key {
            let after_colon = after_colon.trim_start();
            // Value runs until the next ` <known_opt>:` or end of string (or single token for non-string).
            let opt_kind = cmd
                .options
                .iter()
                .find(|o| o.name == key)
                .map(|o| o.kind)
                .unwrap_or(OptionKind::String);
            if matches!(
                opt_kind,
                OptionKind::String | OptionKind::Attachment | OptionKind::User
            ) {
                // Find earliest next ` <opt>:` boundary
                let mut end = after_colon.len();
                for other in &cmd.options {
                    let marker = format!(" {}:", other.name);
                    if let Some(pos) = after_colon.find(&marker) {
                        end = end.min(pos);
                    }
                }
                let val = after_colon[..end].trim().to_owned();
                named.insert(key.to_owned(), val);
                cursor = &after_colon[end..];
            } else {
                let end = after_colon
                    .find(char::is_whitespace)
                    .unwrap_or(after_colon.len());
                let val = after_colon[..end].trim().to_owned();
                named.insert(key.to_owned(), val);
                cursor = &after_colon[end..];
            }
        } else {
            let end = cursor.find(char::is_whitespace).unwrap_or(cursor.len());
            positional.push(cursor[..end].to_owned());
            cursor = &cursor[end..];
        }
    }

    let mut pos_iter = positional.into_iter();
    let mut resolved = BTreeMap::new();
    for opt in &cmd.options {
        let raw_val = named.remove(&opt.name).or_else(|| pos_iter.next());
        let Some(raw_val) = raw_val else {
            continue;
        };
        let parsed = match opt.kind {
            OptionKind::User => {
                if let Some(uid) = extract_snowflake(&raw_val) {
                    json!({"id": uid})
                } else {
                    json!({"raw": raw_val})
                }
            }
            OptionKind::Channel | OptionKind::Role => {
                if let Some(id) = extract_snowflake(&raw_val) {
                    json!(id)
                } else {
                    json!(raw_val)
                }
            }
            OptionKind::Integer => raw_val
                .parse::<i64>()
                .map(Value::from)
                .unwrap_or_else(|_| Value::String(raw_val)),
            OptionKind::Number => raw_val
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(raw_val)),
            OptionKind::Boolean => match raw_val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Value::Bool(true),
                "false" | "0" | "no" => Value::Bool(false),
                _ => Value::String(raw_val),
            },
            OptionKind::String => Value::String(raw_val),
            OptionKind::Attachment => json!({"filename": raw_val}),
        };
        resolved.insert(opt.name.clone(), parsed);
    }

    Some((cmd, resolved))
}

/// Parsed fields of a Discord `POST /interactions` payload targeting Workshop.
#[cfg(target_os = "android")]
pub struct ParsedInteraction {
    pub cmd: CommandDef,
    pub channel_id: String,
    pub guild_id: Option<String>,
    pub options: BTreeMap<String, Value>,
    pub attachment_filenames: Vec<(String, String)>,
    pub raw_text: String,
}

/// Parse a Discord `POST /interactions` JSON payload when `application_id == WORKSHOP_APP_ID`.
#[cfg(target_os = "android")]
pub fn parse_interaction_payload(body: &[u8]) -> Option<ParsedInteraction> {
    let val: Value = serde_json::from_slice(body).ok()?;
    if val["application_id"].as_str() != Some(WORKSHOP_APP_ID) {
        return None;
    }
    let channel_id = val["channel_id"].as_str()?.to_owned();
    let guild_id = val["guild_id"].as_str().map(str::to_owned);
    let name = val["data"]["name"].as_str()?.to_ascii_lowercase();
    let cmd = registered().into_iter().find(|c| c.name == name)?;

    let mut att_by_id: BTreeMap<String, String> = BTreeMap::new();
    if let Some(atts) = val["data"]["attachments"].as_array() {
        for att in atts {
            let id = att["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| att["id"].as_u64().map(|n| n.to_string()));
            let filename = att["filename"].as_str().map(str::to_owned);
            if let (Some(id), Some(filename)) = (id, filename) {
                att_by_id.insert(id, filename);
            }
        }
    }

    let mut resolved = BTreeMap::new();
    let mut attachment_filenames = Vec::new();
    let mut raw_parts = vec![format!("/{}", cmd.name)];
    if let Some(opts) = val["data"]["options"].as_array() {
        for opt in opts {
            let Some(opt_name) = opt["name"].as_str() else {
                continue;
            };
            let Some(def) = cmd.options.iter().find(|o| o.name == opt_name) else {
                continue;
            };
            let v = &opt["value"];
            let parsed = match def.kind {
                OptionKind::User => {
                    if let Some(uid) = v.as_str().and_then(extract_snowflake) {
                        raw_parts.push(format!("{opt_name}:<@{uid}>"));
                        json!({"id": uid})
                    } else {
                        continue;
                    }
                }
                OptionKind::Channel | OptionKind::Role => {
                    if let Some(id) = v.as_str().and_then(extract_snowflake) {
                        raw_parts.push(format!("{opt_name}:{id}"));
                        json!(id)
                    } else {
                        continue;
                    }
                }
                OptionKind::Integer => {
                    if let Some(n) = v
                        .as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    {
                        raw_parts.push(format!("{opt_name}:{n}"));
                        Value::from(n)
                    } else {
                        continue;
                    }
                }
                OptionKind::Number => {
                    if let Some(n) = v
                        .as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                        .and_then(serde_json::Number::from_f64)
                    {
                        raw_parts.push(format!("{opt_name}:{n}"));
                        Value::Number(n)
                    } else {
                        continue;
                    }
                }
                OptionKind::Boolean => {
                    let b = v.as_bool().or_else(|| match v.as_str() {
                        Some("true" | "1") => Some(true),
                        Some("false" | "0") => Some(false),
                        _ => None,
                    });
                    if let Some(b) = b {
                        raw_parts.push(format!("{opt_name}:{b}"));
                        Value::Bool(b)
                    } else {
                        continue;
                    }
                }
                OptionKind::String => {
                    let Some(s) = v.as_str() else {
                        continue;
                    };
                    raw_parts.push(format!("{opt_name}:{s}"));
                    Value::String(s.to_owned())
                }
                OptionKind::Attachment => {
                    let key = v
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                        .unwrap_or_default();
                    let filename = att_by_id.get(&key).cloned().unwrap_or_else(|| key.clone());
                    raw_parts.push(format!("{opt_name}:{filename}"));
                    attachment_filenames.push((opt_name.to_owned(), filename.clone()));
                    json!({"filename": filename})
                }
            };
            resolved.insert(opt_name.to_owned(), parsed);
        }
    }

    Some(ParsedInteraction {
        cmd,
        channel_id,
        guild_id,
        options: resolved,
        attachment_filenames,
        raw_text: raw_parts.join(" "),
    })
}

fn sanitize_filename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("attachment.bin")
        .trim();
    let clean: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(64)
        .collect();
    if clean.is_empty() || clean.starts_with('.') {
        "attachment.bin".to_owned()
    } else {
        clean
    }
}

/// Dispatch a slash command to its owning WASM plugin on a worker thread and
/// materialize any returned attachments to disk so the host UI can stage them.
pub fn execute_command(
    cmd: &CommandDef,
    channel_id: &str,
    guild_id: Option<&str>,
    options: BTreeMap<String, Value>,
    attachment_paths: BTreeMap<String, PathBuf>,
    raw_text: &str,
) -> Result<CommandOutcome> {
    let plugin = crate::plugins::catalog::list()
        .iter()
        .find(|p| p.id == cmd.plugin_id)
        .context("slash command plugin not found")?;

    let resolved_guild = guild_id
        .map(str::to_owned)
        .or_else(|| crate::plugins::context::channel_guild_id(channel_id));
    let guild_ref = resolved_guild.as_deref();

    let mut opts_map = Map::new();
    for (k, v) in options {
        let is_user = cmd
            .options
            .iter()
            .any(|o| o.name == k && o.kind == OptionKind::User);
        if is_user {
            if let Some(uid) = v["id"].as_str() {
                opts_map.insert(k, crate::plugins::context::user_info(uid, guild_ref));
            } else if let Some(raw) = v["raw"].as_str()
                && let Some(resolved) = crate::plugins::context::find_user_by_name(raw, guild_ref)
            {
                opts_map.insert(k, resolved);
            } else {
                opts_map.insert(k, v);
            }
        } else {
            opts_map.insert(k, v);
        }
    }

    for (opt_name, path) in attachment_paths {
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() && bytes.len() <= 8 * 1024 * 1024 => {
                let filename = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image.png")
                    .to_owned();
                opts_map.insert(
                    opt_name,
                    json!({
                        "filename": filename,
                        "data_base64": crate::plugins::network::base64_encode(&bytes),
                    }),
                );
            }
            Ok(bytes) => {
                bail!(
                    "attachment option `{opt_name}` size {} exceeds 8 MiB limit",
                    bytes.len()
                );
            }
            Err(err) => {
                bail!("failed to read attachment `{opt_name}`: {err}");
            }
        }
    }

    let cur = crate::plugins::context::current_user();
    let current_user = if let Some(uid) = cur["id"].as_str() {
        crate::plugins::context::user_info(uid, guild_ref)
    } else {
        cur
    };

    let event = json!({
        "type": "command",
        "name": cmd.name,
        "channel_id": channel_id,
        "guild_id": guild_ref,
        "options": Value::Object(opts_map),
        "raw_text": raw_text,
        "current_user": current_user,
    });

    let response = crate::plugins::events::dispatch(plugin, event)?;
    let error = response["error"].as_str().map(str::to_owned);
    let mut attachments = Vec::new();

    if let Some(items) = response["attach"].as_array() {
        let dir = crate::settings::config::data_dir()
            .join("cache")
            .join("commands");
        std::fs::create_dir_all(&dir)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        for (idx, item) in items.iter().take(4).enumerate() {
            let filename = sanitize_filename(item["filename"].as_str().unwrap_or("attachment.bin"));
            let mime_type = item["mime_type"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .to_owned();
            let Some(b64) = item["data_base64"].as_str() else {
                continue;
            };
            let bytes = crate::plugins::network::base64_decode(b64)?;
            if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
                bail!("command attachment size out of bounds");
            }
            let unique_dir = dir.join(format!("{stamp}-{idx}"));
            std::fs::create_dir_all(&unique_dir)?;
            let file_path = unique_dir.join(&filename);
            std::fs::write(&file_path, &bytes)?;
            attachments.push(StagedAttachment {
                path: file_path,
                filename,
                mime_type,
            });
        }
    }

    Ok(CommandOutcome { attachments, error })
}
