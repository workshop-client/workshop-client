//! Client identity and cached user lookup context, excluding session credentials.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

#[derive(Clone)]
pub struct UserInfo {
    pub id: String,
    pub username: String,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    pub discriminator: Option<String>,
}

impl UserInfo {
    pub fn avatar_url(&self) -> String {
        if let Some(hash) = self.avatar.as_deref()
            && !hash.is_empty()
            && hash.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return format!(
                "https://cdn.discordapp.com/avatars/{}/{hash}.png?size=256",
                self.id
            );
        }
        default_avatar_url(&self.id, self.discriminator.as_deref())
    }

    pub fn to_json(&self, guild_avatar_url: Option<String>) -> Value {
        json!({
            "id": self.id,
            "username": self.username,
            "global_name": self.global_name,
            "avatar": self.avatar,
            "avatar_url": self.avatar_url(),
            "guild_avatar_url": guild_avatar_url,
        })
    }
}

static USER: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(Value::Null));
static USERS: LazyLock<Mutex<HashMap<String, UserInfo>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static GUILD_AVATARS: LazyLock<Mutex<HashMap<(String, String), String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CHANNEL_GUILDS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn valid_snowflake(id: &str) -> bool {
    !id.is_empty() && id.len() <= 22 && id.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn default_avatar_url(user_id: &str, discriminator: Option<&str>) -> String {
    if let Some(disc) = discriminator
        && let Ok(num) = disc.parse::<u64>()
        && num > 0
    {
        return format!("https://cdn.discordapp.com/embed/avatars/{}.png", num % 5);
    }
    let idx = user_id.parse::<u64>().map(|id| (id >> 22) % 6).unwrap_or(0);
    format!("https://cdn.discordapp.com/embed/avatars/{idx}.png")
}

fn phoenix_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    {
        Some(crate::settings::config::app_dir())
    }
    #[cfg(target_os = "windows")]
    {
        None
    }
    #[cfg(not(any(target_os = "android", target_os = "windows")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .map(|root| root.join("discord-phoenix"))
    }
}

fn stored_user(files: &Path) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Preferences {
        #[serde(rename = "desktop.main_account")]
        account: Option<String>,
    }
    if let Some(id) = std::fs::read(files.join("device_prefs.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Preferences>(&bytes).ok())
        .and_then(|prefs| prefs.account)
        .filter(|id| valid_snowflake(id))
    {
        return Some(id);
    }
    let mut accounts = std::fs::read_dir(files.join("store"))
        .ok()?
        .flatten()
        .filter(|entry| entry.path().join("cache.sqlite").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|id| valid_snowflake(id));
    let first = accounts.next()?;
    accounts.next().is_none().then_some(first)
}

pub fn current_user() -> Value {
    if let Some(id) = phoenix_data_dir().and_then(|files| stored_user(&files)) {
        return json!({"id": id});
    }
    USER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn observe(user: &Value) {
    if let Some(id) = user["id"].as_str().filter(|id| valid_snowflake(id)) {
        *USER.lock().unwrap_or_else(|e| e.into_inner()) = json!({"id": id});
        observe_user(user);
    }
}

pub fn observe_user(user: &Value) {
    let Some(id) = user["id"].as_str().filter(|id| valid_snowflake(id)) else {
        return;
    };
    let Some(username) = user["username"].as_str() else {
        return;
    };
    let info = UserInfo {
        id: id.to_owned(),
        username: username.to_owned(),
        global_name: user["global_name"].as_str().map(str::to_owned),
        avatar: user["avatar"].as_str().map(str::to_owned),
        discriminator: user["discriminator"].as_str().map(str::to_owned),
    };
    let mut map = USERS.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= 8192 && !map.contains_key(id) {
        map.clear();
    }
    map.insert(id.to_owned(), info);
}

/// Opportunistically cache user objects, guild member avatars, and channel->guild mappings.
pub fn observe_users_in_value(value: &Value) {
    match value {
        Value::Object(obj) => {
            if obj.contains_key("username") && obj.contains_key("id") {
                observe_user(value);
            }
            if let (Some(ch_id), Some(guild_id)) = (
                obj.get("channel_id").and_then(Value::as_str),
                obj.get("guild_id").and_then(Value::as_str),
            ) && valid_snowflake(ch_id)
                && valid_snowflake(guild_id)
            {
                let mut map = CHANNEL_GUILDS.lock().unwrap_or_else(|e| e.into_inner());
                if map.len() >= 4096 && !map.contains_key(ch_id) {
                    map.clear();
                }
                map.insert(ch_id.to_owned(), guild_id.to_owned());
            }
            if let Some(guild_id) = obj.get("guild_id").and_then(Value::as_str)
                && valid_snowflake(guild_id)
                && let Some(member) = obj.get("member")
                && let Some(avatar) = member["avatar"].as_str()
                && !avatar.is_empty()
                && avatar
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                let uid = obj["author"]["id"]
                    .as_str()
                    .or_else(|| member["user"]["id"].as_str())
                    .or_else(|| obj["user"]["id"].as_str());
                if let Some(uid) = uid
                    && valid_snowflake(uid)
                {
                    let mut map = GUILD_AVATARS.lock().unwrap_or_else(|e| e.into_inner());
                    if map.len() >= 8192 {
                        map.clear();
                    }
                    map.insert((guild_id.to_owned(), uid.to_owned()), avatar.to_owned());
                }
            }
            for key in [
                "author",
                "user",
                "mentions",
                "users",
                "members",
                "recipients",
            ] {
                if let Some(child) = obj.get(key) {
                    observe_users_in_value(child);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter().take(256) {
                observe_users_in_value(item);
            }
        }
        _ => {}
    }
}

fn cache_sqlite_bytes() -> Option<Vec<u8>> {
    let dir = phoenix_data_dir()?;
    let account = stored_user(&dir)?;
    let path = dir.join("store").join(account).join("cache.sqlite");
    std::fs::read(path).ok()
}

fn parse_json_object_at(bytes: &[u8], start: usize) -> Option<Value> {
    let max_end = (start + 4096).min(bytes.len());
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (offset, &b) in bytes[start..max_end].iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return serde_json::from_slice::<Value>(&bytes[start..=start + offset])
                            .ok();
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn find_user_in_cache_sqlite(user_id: &str) -> Option<UserInfo> {
    let bytes = cache_sqlite_bytes()?;
    let needle = format!("{{\"id\":\"{user_id}\",\"username\":");
    let needle_bytes = needle.as_bytes();
    let mut search_from = 0;
    while search_from + needle_bytes.len() <= bytes.len() {
        let pos = bytes[search_from..]
            .windows(needle_bytes.len())
            .position(|w| w == needle_bytes)?;
        let start = search_from + pos;
        if let Some(val) = parse_json_object_at(&bytes, start)
            && val["id"].as_str() == Some(user_id)
            && let Some(username) = val["username"].as_str()
        {
            let info = UserInfo {
                id: user_id.to_owned(),
                username: username.to_owned(),
                global_name: val["global_name"].as_str().map(str::to_owned),
                avatar: val["avatar"].as_str().map(str::to_owned),
                discriminator: val["discriminator"].as_str().map(str::to_owned),
            };
            observe_user(&val);
            return Some(info);
        }
        search_from = start + needle_bytes.len();
    }
    None
}

/// Resolve the currently selected channel_id from Phoenix's cache.sqlite as a fallback.
#[cfg(target_os = "android")]
pub fn selected_channel_id() -> Option<String> {
    let bytes = cache_sqlite_bytes()?;
    let needle = b"\"channel_id\":\"";
    let mut pos = 0;
    let mut found = None;
    while pos + needle.len() < bytes.len() {
        let off = bytes[pos..]
            .windows(needle.len())
            .position(|w| w == needle)?;
        let start = pos + off + needle.len();
        let end = bytes[start..bytes.len().min(start + 24)]
            .iter()
            .position(|&b| b == b'"');
        if let Some(len) = end
            && let Ok(id) = std::str::from_utf8(&bytes[start..start + len])
            && valid_snowflake(id)
        {
            // Prefer a record containing `"guild_id"` or near `"selected"`.
            let ctx_start = (pos + off).saturating_sub(64);
            if bytes[ctx_start..pos + off]
                .windows(8)
                .any(|w| w == b"selected")
            {
                return Some(id.to_owned());
            }
            found = Some(id.to_owned());
        }
        pos = start;
    }
    found
}

/// Resolve the guild_id for a channel from observed events or Phoenix's cache.sqlite.
pub fn channel_guild_id(channel_id: &str) -> Option<String> {
    if !valid_snowflake(channel_id) {
        return None;
    }
    if let Some(gid) = CHANNEL_GUILDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(channel_id)
        .cloned()
    {
        return Some(gid);
    }
    let ch_num: u64 = channel_id.parse().ok()?;
    let needle = format!(":{ch_num:020}");
    let needle_bytes = needle.as_bytes();
    let bytes = cache_sqlite_bytes()?;
    let mut search_from = 20;
    while search_from + needle_bytes.len() <= bytes.len() {
        let pos = bytes[search_from..]
            .windows(needle_bytes.len())
            .position(|w| w == needle_bytes)?;
        let idx = search_from + pos;
        let prefix = &bytes[idx - 20..idx];
        if prefix.iter().all(|b| b.is_ascii_digit())
            && let Ok(s) = std::str::from_utf8(prefix)
            && let Ok(gid_num) = s.parse::<u64>()
            && gid_num > 0
        {
            let gid = gid_num.to_string();
            CHANNEL_GUILDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(channel_id.to_owned(), gid.clone());
            return Some(gid);
        }
        search_from = idx + needle_bytes.len();
    }
    None
}

fn find_guild_avatar_in_cache_sqlite(guild_id: &str, user_id: &str) -> Option<String> {
    let gid_num: u64 = guild_id.parse().ok()?;
    let uid_num: u64 = user_id.parse().ok()?;
    let key = format!("{gid_num:020}:{uid_num:020}");
    let key_bytes = key.as_bytes();
    let bytes = cache_sqlite_bytes()?;
    let mut search_from = 0;
    while search_from + key_bytes.len() <= bytes.len() {
        let pos = bytes[search_from..]
            .windows(key_bytes.len())
            .position(|w| w == key_bytes)?;
        let after = search_from + pos + key_bytes.len();
        let search_end = (after + 64).min(bytes.len());
        if let Some(brace_off) = bytes[after..search_end].iter().position(|&b| b == b'{')
            && let Some(val) = parse_json_object_at(&bytes, after + brace_off)
            && val["user_id"].as_str() == Some(user_id)
        {
            let hash = val["avatar"]
                .as_str()
                .filter(|h| {
                    !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
                .map(str::to_owned);
            if let Some(ref h) = hash {
                GUILD_AVATARS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert((guild_id.to_owned(), user_id.to_owned()), h.clone());
            }
            return hash;
        }
        search_from = after;
    }
    None
}

pub fn guild_avatar_url(guild_id: &str, user_id: &str) -> Option<String> {
    if !valid_snowflake(guild_id) || !valid_snowflake(user_id) {
        return None;
    }
    let cached = {
        GUILD_AVATARS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(guild_id.to_owned(), user_id.to_owned()))
            .cloned()
    };
    let hash = match cached {
        Some(h) => h,
        None => find_guild_avatar_in_cache_sqlite(guild_id, user_id)?,
    };
    Some(format!(
        "https://cdn.discordapp.com/guilds/{guild_id}/users/{user_id}/avatars/{hash}.png?size=256"
    ))
}

/// Look up a user by `@username`, `global_name`, or server `nick` from memory or `cache.sqlite`.
pub fn find_user_by_name(raw: &str, guild_id: Option<&str>) -> Option<Value> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // 1. Check in-memory observed users first.
    let cached_id = {
        let map = USERS.lock().unwrap_or_else(|e| e.into_inner());
        map.values()
            .find(|u| {
                u.username.eq_ignore_ascii_case(trimmed)
                    || u.global_name
                        .as_deref()
                        .is_some_and(|g| g.eq_ignore_ascii_case(trimmed))
            })
            .map(|u| u.id.clone())
    };
    if let Some(uid) = cached_id {
        return Some(user_info(&uid, guild_id));
    }

    // 2. Fall back to Phoenix's cache.sqlite (exact username / global_name / nick).
    let bytes = cache_sqlite_bytes()?;
    for pattern in [
        format!("\"username\":\"{lower}\""),
        format!("\"username\":\"{trimmed}\""),
        format!("\"global_name\":\"{trimmed}\""),
        format!("\"nick\":\"{trimmed}\""),
    ] {
        let needle = pattern.as_bytes();
        let mut search_from = 0;
        while search_from + needle.len() <= bytes.len() {
            let Some(pos) = bytes[search_from..]
                .windows(needle.len())
                .position(|w| w == needle)
            else {
                break;
            };
            let hit = search_from + pos;
            let back_start = hit.saturating_sub(256);
            // Walk backward to the enclosing JSON object start `{`.
            if let Some(rel_brace) = bytes[back_start..hit].iter().rposition(|&b| b == b'{')
                && let Some(val) = parse_json_object_at(&bytes, back_start + rel_brace)
            {
                let uid = val["id"]
                    .as_str()
                    .or_else(|| val["user_id"].as_str())
                    .filter(|id| valid_snowflake(id));
                if let Some(uid) = uid {
                    if val["username"].is_string() {
                        observe_user(&val);
                    }
                    return Some(user_info(uid, guild_id));
                }
            }
            search_from = hit + needle.len();
        }
    }
    None
}

/// Resolve a user's metadata + global and optional server-specific PNG avatar URLs.
pub fn user_info(user_id: &str, guild_id: Option<&str>) -> Value {
    if !valid_snowflake(user_id) {
        return json!({
            "id": user_id,
            "username": "",
            "avatar_url": default_avatar_url(user_id, None),
            "guild_avatar_url": null,
        });
    }
    let g_avatar = guild_id.and_then(|gid| guild_avatar_url(gid, user_id));
    if let Some(info) = USERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(user_id)
        .cloned()
    {
        return info.to_json(g_avatar);
    }
    if let Some(info) = find_user_in_cache_sqlite(user_id) {
        return info.to_json(g_avatar);
    }
    json!({
        "id": user_id,
        "username": "",
        "global_name": null,
        "avatar": null,
        "avatar_url": default_avatar_url(user_id, None),
        "guild_avatar_url": g_avatar,
    })
}
