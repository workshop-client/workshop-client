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
                "https://cdn.discordapp.com/avatars/{}/{hash}.png?size=128",
                self.id
            );
        }
        default_avatar_url(&self.id, self.discriminator.as_deref())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "username": self.username,
            "global_name": self.global_name,
            "avatar": self.avatar,
            "avatar_url": self.avatar_url(),
        })
    }
}

static USER: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(Value::Null));
static USERS: LazyLock<Mutex<HashMap<String, UserInfo>>> =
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
    #[cfg(not(target_os = "android"))]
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

/// Opportunistically cache user objects seen in gateway events and API responses.
pub fn observe_users_in_value(value: &Value) {
    match value {
        Value::Object(obj) => {
            if obj.contains_key("username") && obj.contains_key("id") {
                observe_user(value);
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

fn find_user_in_cache_sqlite(user_id: &str) -> Option<UserInfo> {
    let dir = phoenix_data_dir()?;
    let account = stored_user(&dir)?;
    let path = dir.join("store").join(account).join("cache.sqlite");
    let bytes = std::fs::read(path).ok()?;
    let needle = format!("{{\"id\":\"{user_id}\",\"username\":");
    let needle_bytes = needle.as_bytes();
    let mut search_from = 0;
    while search_from + needle_bytes.len() <= bytes.len() {
        let pos = bytes[search_from..]
            .windows(needle_bytes.len())
            .position(|w| w == needle_bytes)?;
        let start = search_from + pos;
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
                            let slice = &bytes[start..=start + offset];
                            if let Ok(val) = serde_json::from_slice::<Value>(slice)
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
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        search_from = start + needle_bytes.len();
    }
    None
}

/// Resolve a user's metadata + PNG avatar URL from memory, Phoenix's local
/// cache.sqlite, or Discord's deterministic default avatar fallback.
pub fn user_info(user_id: &str) -> Value {
    if !valid_snowflake(user_id) {
        return json!({
            "id": user_id,
            "username": "",
            "avatar_url": default_avatar_url(user_id, None),
        });
    }
    if let Some(info) = USERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(user_id)
        .cloned()
    {
        return info.to_json();
    }
    if let Some(info) = find_user_in_cache_sqlite(user_id) {
        return info.to_json();
    }
    json!({
        "id": user_id,
        "username": "",
        "global_name": null,
        "avatar": null,
        "avatar_url": default_avatar_url(user_id, None),
    })
}
