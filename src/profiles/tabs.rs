//! Generic cross-platform Profile Tabs API for Workshop WASM plugins (e.g. ReviewDB).
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex, PoisonError},
};

#[derive(Clone, Debug)]
pub struct ProfileTabDef {
    pub plugin_id: String,
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TabNotice {
    pub text: String,
    #[serde(default)]
    pub error: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TabCompose {
    pub placeholder: String,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub button: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TabEntry {
    pub id: String,
    pub author: String,
    #[serde(default)]
    pub author_id: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub badges: Vec<String>,
    pub comment: String,
    #[serde(default)]
    pub score: i64,
    #[serde(default)]
    pub voted: Option<String>,
    #[serde(default)]
    pub votable: bool,
    #[serde(default)]
    pub can_delete: bool,
    #[serde(default)]
    pub is_system: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProfileTabView {
    #[serde(default)]
    pub notice: Option<TabNotice>,
    #[serde(default)]
    pub auth_required: bool,
    #[serde(default)]
    pub auth_url: Option<String>,
    #[serde(default)]
    pub compose: Option<TabCompose>,
    #[serde(default)]
    pub entries: Vec<TabEntry>,
    #[serde(default)]
    pub review_count: Option<u64>,
    #[serde(default)]
    pub rating: Option<i64>,
    #[serde(default)]
    pub page: usize,
    #[serde(default)]
    pub has_prev: bool,
    #[serde(default)]
    pub has_next: bool,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Clone, Debug)]
pub enum CacheState {
    Loading,
    Ready(ProfileTabView),
    Error(String),
}

static TABS_CACHE: LazyLock<Mutex<BTreeMap<String, Vec<ProfileTabDef>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[cfg_attr(target_os = "android", allow(dead_code))]
type ViewKey = (String, String, String);

#[cfg_attr(target_os = "android", allow(dead_code))]
static VIEW_CACHE: LazyLock<Mutex<HashMap<ViewKey, CacheState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn query_plugin_tabs(plugin: &crate::plugins::catalog::Plugin) -> Vec<ProfileTabDef> {
    let Ok(Value::Array(items)) =
        crate::plugins::events::dispatch(plugin, json!({"type": "profile_tabs"}))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.into_iter().take(4) {
        let Some(id) = item["id"].as_str().filter(|s| valid_id(s)) else {
            continue;
        };
        let title = item["title"]
            .as_str()
            .unwrap_or("Tab")
            .trim()
            .chars()
            .take(32)
            .collect::<String>();
        if title.is_empty() {
            continue;
        }
        out.push(ProfileTabDef {
            plugin_id: plugin.id.clone(),
            id: id.to_owned(),
            title,
        });
    }
    out
}

pub fn invalidate_plugin(plugin_id: &str) {
    TABS_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(plugin_id);
    VIEW_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(pid, _, _), _| pid != plugin_id);
}

/// Return all profile tabs currently registered by enabled Workshop plugins.
pub fn registered() -> Vec<ProfileTabDef> {
    let config = crate::settings::config::get();
    if !config.plugins_enabled {
        return Vec::new();
    }
    let mut result = Vec::new();
    for plugin in crate::plugins::catalog::list()
        .iter()
        .filter(|p| crate::plugins::catalog::enabled(p, &config))
    {
        let cached = {
            TABS_CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&plugin.id)
                .cloned()
        };
        let tabs = match cached {
            Some(list) => list,
            None => {
                let discovered = query_plugin_tabs(plugin);
                TABS_CACHE
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(plugin.id.clone(), discovered.clone());
                discovered
            }
        };
        result.extend(tabs);
    }
    result
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn cached_view(plugin_id: &str, tab_id: &str, user_id: &str) -> Option<CacheState> {
    VIEW_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(plugin_id.to_owned(), tab_id.to_owned(), user_id.to_owned()))
        .cloned()
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn mark_loading(plugin_id: &str, tab_id: &str, user_id: &str) -> bool {
    let mut map = VIEW_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let key = (plugin_id.to_owned(), tab_id.to_owned(), user_id.to_owned());
    if map.contains_key(&key) {
        return false;
    }
    if map.len() > 64 {
        map.clear();
    }
    map.insert(key, CacheState::Loading);
    true
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn set_view(plugin_id: &str, tab_id: &str, user_id: &str, state: CacheState) {
    let mut map = VIEW_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if map.len() > 64 {
        map.clear();
    }
    map.insert(
        (plugin_id.to_owned(), tab_id.to_owned(), user_id.to_owned()),
        state,
    );
}

fn current_user_info() -> Value {
    let cur = crate::plugins::context::current_user();
    if let Some(uid) = cur["id"].as_str() {
        crate::plugins::context::user_info(uid, None)
    } else {
        cur
    }
}

/// Synchronously render one profile tab via its owning WASM plugin (call from a worker thread).
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn render_tab(plugin_id: &str, tab_id: &str, user_id: &str) -> Result<ProfileTabView> {
    let plugin = crate::plugins::catalog::list()
        .iter()
        .find(|p| p.id == plugin_id)
        .context("profile tab plugin not found")?;
    let event = json!({
        "type": "profile_tab_render",
        "tab_id": tab_id,
        "user_id": user_id,
        "user": crate::plugins::context::user_info(user_id, None),
        "current_user": current_user_info(),
    });
    let raw = crate::plugins::events::dispatch(plugin, event)?;
    let view: ProfileTabView =
        serde_json::from_value(raw).context("invalid profile tab view payload")?;
    Ok(view)
}

/// Synchronously execute one profile tab action and return the updated view (call from a worker thread).
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn run_action(
    plugin_id: &str,
    tab_id: &str,
    user_id: &str,
    action: &str,
    extra: Value,
) -> Result<ProfileTabView> {
    let plugin = crate::plugins::catalog::list()
        .iter()
        .find(|p| p.id == plugin_id)
        .context("profile tab plugin not found")?;
    let mut payload = match extra {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    payload.insert("type".into(), json!("profile_tab_action"));
    payload.insert("tab_id".into(), json!(tab_id));
    payload.insert("user_id".into(), json!(user_id));
    payload.insert("action".into(), json!(action));
    payload.insert(
        "user".into(),
        crate::plugins::context::user_info(user_id, None),
    );
    payload.insert("current_user".into(), current_user_info());
    let raw = crate::plugins::events::dispatch(plugin, Value::Object(payload))?;
    let view: ProfileTabView =
        serde_json::from_value(raw).context("invalid profile tab action response")?;
    Ok(view)
}
