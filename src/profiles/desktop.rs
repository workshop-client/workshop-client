//! Native GPUI Profile Tabs injection for Desktop Phoenix (`ShellProfileModal`).
//!
//! Patches plugin-registered profile tabs (e.g. ReviewDB's "Reviews" tab) directly into
//! Discord's native `profile-tab-list` alongside Activity, Mutual Friends, and Mutual Servers,
//! and renders the active plugin tab's UI inside Phoenix's native `profile-tab-body`.
use crate::{
    profiles::tabs::{self as profile_tabs, CacheState, ProfileTabDef, ProfileTabView},
    settings::widgets::{self, Any, BtnSize, BtnVariant, Div, Text},
};
use anyhow::{Context, Result, bail};
use phoenix_hook::{image::Image, pattern::Pattern};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::c_void,
    sync::{LazyLock, Mutex, OnceLock, PoisonError},
};

const AVAILABLE_TABS_OFF: usize = 0x0a01_30b6;
const RENDER_PROFILE_TABS_OFF: usize = 0x0a01_35a3;
const ACTIVE_TAB_OFF: usize = 0x0a01_8567;
const TAB_TO_ITEM_OFF: usize = 0x0a15_f614;
const TAB_CLICK_UPDATE_OFF: usize = 0x09f6_9f97;
const TAB_BAR_NEW_OFF: usize = 0x09e3_8480;
const STATEFUL_CHILD_ANY_OFF: usize = 0x1520_2300;
const VEC_PUSH_U8_OFF: usize = 0x09c7_5bc3;

const PROFILE_TAB_LIST_STR_OFF: usize = 0x026d_5e40;
const PROFILE_TAB_BODY_STR_OFF: usize = 0x0265_eb00;
const MODAL_USER_ID_OFF: usize = 0x2330;

/// Custom `ProfileTab` u8 discriminants start at 10 (native Discord tabs are 0..=5).
const PLUGIN_TAB_BASE: u8 = 10;

const AVAILABLE_TABS_PROLOGUE: &str = "55 41 57 41 56 41 54 53 48 83 EC 30 49 89 CF";
const RENDER_TABS_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 EC 00 10 00 00";
const ACTIVE_TAB_PROLOGUE: &str = "55 41 57 41 56 53 48 83 EC 28 49 89 F6 48 89 FB";
const TAB_TO_ITEM_PROLOGUE: &str = "55 53 48 83 EC 38 89 D5 48 89 FB 48 8B 06";
const TAB_CLICK_UPDATE_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 EC A8 00 00 00";
const TAB_BAR_NEW_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 EC B8 03 00 00";
const STATEFUL_CHILD_ANY_PROLOGUE: &str = "41 56 53 48 83 EC 48 48 89 F3 49 89 FE 48 8D 7C 24 28";

type AvailableTabsFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, u8, *mut c_void) -> *mut c_void;
type RenderProfileTabsFn = unsafe extern "C" fn(
    *mut Any,
    *mut c_void,
    *const c_void,
    *mut c_void,
    *mut c_void,
    f32,
) -> *mut Any;
type ActiveTabFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8;
type TabToItemFn = unsafe extern "C" fn(*mut TabBarItem, *const c_void, u8) -> *mut TabBarItem;
type TabClickUpdateFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *mut c_void);
type TabBarNewFn = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    usize,
    u32,
    *mut c_void,
    u8,
    usize,
    usize,
    usize,
) -> *mut c_void;
type StatefulChildAnyFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut Any) -> *mut c_void;
type VecPushU8Fn = unsafe extern "C" fn(*mut c_void, u8);

#[repr(C)]
struct TabBarItem {
    id: u8,
    _pad: [u8; 7],
    label: Text,
}

const _: () = assert!(size_of::<TabBarItem>() == 32);

struct Hooks {
    available_tabs: AvailableTabsFn,
    render_tabs: RenderProfileTabsFn,
    active_tab: ActiveTabFn,
    tab_to_item: TabToItemFn,
    tab_click_update: TabClickUpdateFn,
    tab_bar_new: TabBarNewFn,
    stateful_child_any: StatefulChildAnyFn,
    vec_push_u8: VecPushU8Fn,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

thread_local! {
    static IN_PROFILE_RENDER_TAB: Cell<Option<u8>> = const { Cell::new(None) };
    static PENDING_PROFILE_DIV: RefCell<Option<Div>> = const { RefCell::new(None) };
}

pub(crate) const INPUT_SLOT_COMMENT: u64 = 1;

#[derive(Clone)]
enum Action {
    Page {
        plugin_id: String,
        tab_id: String,
        delta: i64,
    },
    Vote {
        plugin_id: String,
        tab_id: String,
        entry_id: String,
        up: bool,
        remove: bool,
        auth_url: Option<String>,
    },
    Delete {
        plugin_id: String,
        tab_id: String,
        entry_id: String,
        auth_url: Option<String>,
    },
    Report {
        plugin_id: String,
        tab_id: String,
        entry_id: String,
        auth_url: Option<String>,
    },
    Block {
        plugin_id: String,
        tab_id: String,
        author_id: String,
        auth_url: Option<String>,
    },
}

struct UiState {
    user_id: String,
    active_plugin_tab: Option<u8>,
    composer: Option<ProfileTabDef>,
    next_action: u64,
    actions: HashMap<u64, Action>,
}

static UI: LazyLock<Mutex<UiState>> = LazyLock::new(|| {
    Mutex::new(UiState {
        user_id: String::new(),
        active_plugin_tab: None,
        composer: None,
        next_action: 1,
        actions: HashMap::new(),
    })
});

fn lock_ui() -> std::sync::MutexGuard<'static, UiState> {
    UI.lock().unwrap_or_else(PoisonError::into_inner)
}

fn register_action(state: &mut UiState, action: Action) -> u64 {
    if state.actions.len() > 2048 {
        state.actions.clear();
    }
    let id = state.next_action;
    state.next_action = state.next_action.wrapping_add(1).max(1);
    state.actions.insert(id, action);
    id
}

fn modal_user_id(modal: *mut c_void) -> Option<String> {
    if modal.is_null() {
        return None;
    }
    let id = unsafe {
        modal
            .cast::<u8>()
            .add(MODAL_USER_ID_OFF)
            .cast::<u64>()
            .read_unaligned()
    };
    (id != 0).then(|| id.to_string())
}

pub fn install() -> Result<()> {
    crate::phoenix::access::supported_build()?;
    let image = unsafe { Image::loaded() }
        .into_iter()
        .find(|i| i.file_name() == "discord-phoenix")
        .context("Phoenix image missing")?;
    let base = image
        .segments
        .iter()
        .map(|s| s.addr)
        .min()
        .context("no loadable segments")?;

    if image.read(base + PROFILE_TAB_LIST_STR_OFF, 16) != Some(b"profile-tab-list")
        || image.read(base + PROFILE_TAB_BODY_STR_OFF, 16) != Some(b"profile-tab-body")
    {
        bail!("profile tab anchors do not match this Phoenix build");
    }

    let hooks = unsafe {
        Hooks {
            available_tabs: std::mem::transmute::<usize, AvailableTabsFn>(image.hook_entry(
                base + AVAILABLE_TABS_OFF,
                Pattern::new(AVAILABLE_TABS_PROLOGUE),
                15,
                available_tabs_detour as *const () as usize,
            )?),
            render_tabs: std::mem::transmute::<usize, RenderProfileTabsFn>(image.hook_entry(
                base + RENDER_PROFILE_TABS_OFF,
                Pattern::new(RENDER_TABS_PROLOGUE),
                17,
                render_tabs_detour as *const () as usize,
            )?),
            active_tab: std::mem::transmute::<usize, ActiveTabFn>(image.hook_entry(
                base + ACTIVE_TAB_OFF,
                Pattern::new(ACTIVE_TAB_PROLOGUE),
                16,
                active_tab_detour as *const () as usize,
            )?),
            tab_to_item: std::mem::transmute::<usize, TabToItemFn>(image.hook_entry(
                base + TAB_TO_ITEM_OFF,
                Pattern::new(TAB_TO_ITEM_PROLOGUE),
                14,
                tab_to_item_detour as *const () as usize,
            )?),
            tab_click_update: std::mem::transmute::<usize, TabClickUpdateFn>(image.hook_entry(
                base + TAB_CLICK_UPDATE_OFF,
                Pattern::new(TAB_CLICK_UPDATE_PROLOGUE),
                17,
                tab_click_update_detour as *const () as usize,
            )?),
            tab_bar_new: std::mem::transmute::<usize, TabBarNewFn>(image.hook_entry(
                base + TAB_BAR_NEW_OFF,
                Pattern::new(TAB_BAR_NEW_PROLOGUE),
                17,
                tab_bar_new_detour as *const () as usize,
            )?),
            stateful_child_any: std::mem::transmute::<usize, StatefulChildAnyFn>(
                image.hook_entry(
                    base + STATEFUL_CHILD_ANY_OFF,
                    Pattern::new(STATEFUL_CHILD_ANY_PROLOGUE),
                    18,
                    stateful_child_any_detour as *const () as usize,
                )?,
            ),
            vec_push_u8: std::mem::transmute::<usize, VecPushU8Fn>(base + VEC_PUSH_U8_OFF),
        }
    };

    HOOKS
        .set(hooks)
        .map_err(|_| anyhow::anyhow!("profile tabs hooks already installed"))?;
    Ok(())
}

fn trigger_fetch(app: *mut c_void, plugin_id: String, tab_id: String, user_id: String) {
    if app.is_null() || user_id.is_empty() {
        return;
    }
    if !profile_tabs::mark_loading(&plugin_id, &tab_id, &user_id) {
        return;
    }
    crate::commands::desktop::spawn_background_and_notify_profile(app, move || {
        let state = match profile_tabs::render_tab(&plugin_id, &tab_id, &user_id) {
            Ok(view) => CacheState::Ready(view),
            Err(err) => CacheState::Error(format!("{err:#}")),
        };
        profile_tabs::set_view(&plugin_id, &tab_id, &user_id, state);
    });
}

fn trigger_action(
    app: *mut c_void,
    plugin_id: String,
    tab_id: String,
    user_id: String,
    action: &'static str,
    extra: serde_json::Value,
) {
    if app.is_null() || user_id.is_empty() {
        return;
    }
    crate::commands::desktop::spawn_background_and_notify_profile(app, move || {
        let state = match profile_tabs::run_action(&plugin_id, &tab_id, &user_id, action, extra) {
            Ok(view) => CacheState::Ready(view),
            Err(err) => CacheState::Error(format!("{err:#}")),
        };
        profile_tabs::set_view(&plugin_id, &tab_id, &user_id, state);
    });
}

fn open_auth_url(url: &str) {
    if url.starts_with("https://") {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

pub(crate) fn submit_review(app: *mut c_void) {
    let (tab, user_id) = {
        let state = lock_ui();
        let Some(tab) = state.composer.clone() else {
            return;
        };
        (tab, state.user_id.clone())
    };
    let draft = widgets::text_input_value(INPUT_SLOT_COMMENT, app);
    let comment = draft.trim();
    if comment.is_empty() {
        return;
    }
    let Some(CacheState::Ready(view)) =
        profile_tabs::cached_view(&tab.plugin_id, &tab.id, &user_id)
    else {
        return;
    };
    if view.auth_required {
        if let Some(url) = view.auth_url {
            open_auth_url(&url);
            return;
        }
        // The plugin can show its existing sign-in notice while keeping the draft.
    } else {
        widgets::clear_text_input(INPUT_SLOT_COMMENT);
    }
    trigger_action(
        app,
        tab.plugin_id,
        tab.id,
        user_id,
        "submit",
        json!({ "text": comment }),
    );
    widgets::notify_profile(app);
}

pub fn on_button(action_id: u64, app: *mut c_void) {
    let (action, user_id) = {
        let state = lock_ui();
        (
            state.actions.get(&action_id).cloned(),
            state.user_id.clone(),
        )
    };
    let Some(action) = action else {
        return;
    };

    match action {
        Action::Page {
            plugin_id,
            tab_id,
            delta,
        } => {
            profile_tabs::set_view(&plugin_id, &tab_id, &user_id, CacheState::Loading);
            trigger_action(
                app,
                plugin_id,
                tab_id,
                user_id,
                "page",
                json!({ "delta": delta }),
            );
        }
        Action::Vote {
            plugin_id,
            tab_id,
            entry_id,
            up,
            remove,
            auth_url,
        } => {
            if let Some(url) = auth_url {
                open_auth_url(&url);
                return;
            }
            trigger_action(
                app,
                plugin_id,
                tab_id,
                user_id,
                "vote",
                json!({ "entry_id": entry_id, "up": up, "remove": remove }),
            );
        }
        Action::Delete {
            plugin_id,
            tab_id,
            entry_id,
            auth_url,
        } => {
            if let Some(url) = auth_url {
                open_auth_url(&url);
                return;
            }
            trigger_action(
                app,
                plugin_id,
                tab_id,
                user_id,
                "delete",
                json!({ "entry_id": entry_id }),
            );
        }
        Action::Report {
            plugin_id,
            tab_id,
            entry_id,
            auth_url,
        } => {
            if let Some(url) = auth_url {
                open_auth_url(&url);
                return;
            }
            trigger_action(
                app,
                plugin_id,
                tab_id,
                user_id,
                "report",
                json!({ "entry_id": entry_id }),
            );
        }
        Action::Block {
            plugin_id,
            tab_id,
            author_id,
            auth_url,
        } => {
            if let Some(url) = auth_url {
                open_auth_url(&url);
                return;
            }
            trigger_action(
                app,
                plugin_id,
                tab_id,
                user_id,
                "block",
                json!({ "author_id": author_id }),
            );
        }
    }
}

unsafe extern "C" fn available_tabs_detour(
    sret: *mut c_void,
    modal: *mut c_void,
    is_self: u8,
    cx: *mut c_void,
) -> *mut c_void {
    let hooks = HOOKS.get().unwrap();
    let out = unsafe { (hooks.available_tabs)(sret, modal, is_self, cx) };
    let tabs = profile_tabs::registered();
    for i in 0..tabs.len().min(200) {
        unsafe {
            (hooks.vec_push_u8)(out, PLUGIN_TAB_BASE + i as u8);
        }
    }
    out
}

unsafe extern "C" fn tab_to_item_detour(
    sret: *mut TabBarItem,
    ctx: *const c_void,
    tab_id: u8,
) -> *mut TabBarItem {
    let hooks = HOOKS.get().unwrap();
    if tab_id >= PLUGIN_TAB_BASE {
        let idx = (tab_id - PLUGIN_TAB_BASE) as usize;
        let tabs = profile_tabs::registered();
        if let Some(tab) = tabs.get(idx) {
            unsafe {
                sret.write(TabBarItem {
                    id: tab_id,
                    _pad: [0; 7],
                    label: Text::new(&tab.title),
                });
            }
            return sret;
        }
        unsafe {
            sret.cast::<u8>().write(0xff);
        }
        return sret;
    }
    unsafe { (hooks.tab_to_item)(sret, ctx, tab_id) }
}

unsafe extern "C" fn tab_click_update_detour(
    closure: *mut c_void,
    modal: *mut c_void,
    type_vtable: *const c_void,
    app: *mut c_void,
) {
    let hooks = HOOKS.get().unwrap();
    if !closure.is_null() {
        let inner = unsafe { *closure.cast::<*const [*mut u8; 2]>() };
        if !inner.is_null() {
            let clicked_ptr = unsafe { (*inner)[1] };
            if !clicked_ptr.is_null() {
                let clicked = unsafe { *clicked_ptr };
                if clicked >= PLUGIN_TAB_BASE {
                    {
                        let mut state = lock_ui();
                        state.active_plugin_tab = Some(clicked);
                        state.composer = None;
                    }
                    if let Some(uid) = modal_user_id(modal) {
                        let tabs = profile_tabs::registered();
                        if let Some(tab) = tabs.get((clicked - PLUGIN_TAB_BASE) as usize) {
                            trigger_fetch(app, tab.plugin_id.clone(), tab.id.clone(), uid);
                        }
                    }
                    // Route through native variant 0 so Phoenix's analytics switch stays in-bounds
                    // and `modal.active_tab` + `cx.notify()` run normally.
                    unsafe { *clicked_ptr = 0 };
                } else {
                    let mut state = lock_ui();
                    state.active_plugin_tab = None;
                    state.composer = None;
                }
            }
        }
    }
    unsafe { (hooks.tab_click_update)(closure, modal, type_vtable, app) };
}

unsafe extern "C" fn active_tab_detour(modal: *mut c_void, cx: *mut c_void) -> u8 {
    let hooks = HOOKS.get().unwrap();
    let use_plugin = {
        let state = lock_ui();
        state.active_plugin_tab.is_some()
            && modal_user_id(modal).is_some_and(|uid| uid == state.user_id)
    };
    if use_plugin {
        return 0;
    }
    unsafe { (hooks.active_tab)(modal, cx) }
}

unsafe extern "C" fn tab_bar_new_detour(
    sret: *mut c_void,
    id_ptr: *const u8,
    id_len: usize,
    variant: u32,
    items: *mut c_void,
    active_tab: u8,
    a7: usize,
    a8: usize,
    a9: usize,
) -> *mut c_void {
    let hooks = HOOKS.get().unwrap();
    let effective_active = if active_tab == 0 {
        IN_PROFILE_RENDER_TAB.with(Cell::get).unwrap_or(0)
    } else {
        active_tab
    };
    unsafe {
        (hooks.tab_bar_new)(
            sret,
            id_ptr,
            id_len,
            variant,
            items,
            effective_active,
            a7,
            a8,
            a9,
        )
    }
}

unsafe extern "C" fn stateful_child_any_detour(
    sret: *mut c_void,
    this: *mut c_void,
    child: *mut Any,
) -> *mut c_void {
    let hooks = HOOKS.get().unwrap();
    if let Some(mut body_div) = PENDING_PROFILE_DIV.with(|c| c.borrow_mut().take()) {
        // Attach the replaced empty native `Any` so GPUI drops it with zero leak.
        body_div = widgets::push_any(body_div, unsafe { child.read() });
        let mut custom_any = Any::new();
        unsafe {
            widgets::finish(body_div, &mut custom_any);
            return (hooks.stateful_child_any)(sret, this, &mut custom_any);
        }
    }
    unsafe { (hooks.stateful_child_any)(sret, this, child) }
}

unsafe extern "C" fn render_tabs_detour(
    sret: *mut Any,
    modal: *mut c_void,
    view_data: *const c_void,
    window: *mut c_void,
    cx: *mut c_void,
    width: f32,
) -> *mut Any {
    let hooks = HOOKS.get().unwrap();
    let tabs = profile_tabs::registered();
    if tabs.is_empty() || modal.is_null() || cx.is_null() || sret.is_null() {
        return unsafe { (hooks.render_tabs)(sret, modal, view_data, window, cx, width) };
    }

    let prepared = std::panic::catch_unwind(|| {
        widgets::set_profile_entity(cx);
        let app = unsafe { *cx.cast::<*mut c_void>() };
        let user_id = modal_user_id(modal)?;

        let active_plugin_tab = {
            let mut state = lock_ui();
            if state.user_id != user_id {
                state.user_id = user_id.clone();
                state.active_plugin_tab = None;
                state.composer = None;
                widgets::clear_text_input(INPUT_SLOT_COMMENT);
            }
            state.active_plugin_tab
        };

        for tab in &tabs {
            trigger_fetch(app, tab.plugin_id.clone(), tab.id.clone(), user_id.clone());
        }

        let tab_id_u8 = active_plugin_tab?;
        let tab_def = tabs.get((tab_id_u8.saturating_sub(PLUGIN_TAB_BASE)) as usize)?;
        let body = build_active_tab_body(tab_def, &user_id, window, cx);
        Some((tab_id_u8, body))
    });

    if let Ok(Some((tab_id_u8, body))) = prepared {
        IN_PROFILE_RENDER_TAB.with(|c| c.set(Some(tab_id_u8)));
        PENDING_PROFILE_DIV.with(|c| *c.borrow_mut() = Some(body));
        let res = unsafe { (hooks.render_tabs)(sret, modal, view_data, window, cx, width) };
        IN_PROFILE_RENDER_TAB.with(|c| c.set(None));
        PENDING_PROFILE_DIV.with(|c| *c.borrow_mut() = None);
        return res;
    }

    unsafe { (hooks.render_tabs)(sret, modal, view_data, window, cx, width) }
}

fn build_active_tab_body(
    tab: &ProfileTabDef,
    user_id: &str,
    window: *mut c_void,
    cx: *mut c_void,
) -> Div {
    let cached = profile_tabs::cached_view(&tab.plugin_id, &tab.id, user_id);
    let mut state = lock_ui();

    state.composer = None;
    match &cached {
        None | Some(CacheState::Loading) => widgets::text("", "Loading reviews…"),
        Some(CacheState::Error(err)) => {
            let mut banner = widgets::error_banner();
            banner = widgets::push(banner, widgets::text("Failed to load reviews", err));
            banner
        }
        Some(CacheState::Ready(view)) => {
            let body = widgets::stack_gap(12.0);
            populate_review_body(body, tab, view, &mut state, window, cx)
        }
    }
}

fn populate_review_body(
    mut body: Div,
    tab: &ProfileTabDef,
    view: &ProfileTabView,
    state: &mut UiState,
    window: *mut c_void,
    cx: *mut c_void,
) -> Div {
    let auth_url = if view.auth_required {
        view.auth_url.clone()
    } else {
        None
    };

    if let Some(notice) = &view.notice {
        let mut banner = if notice.error {
            widgets::error_banner()
        } else {
            widgets::accent_banner()
        };
        banner = widgets::push(banner, widgets::text("", &notice.text));
        body = widgets::push(body, banner);
    }

    if let Some(count) = view.review_count {
        let count_label = if count == 1 { "review" } else { "reviews" };
        let summary = match view.rating {
            Some(rating) => format!("{count} {count_label} · rating {rating}"),
            None => format!("{count} {count_label}"),
        };
        body = widgets::push(body, widgets::text("User reviews", &summary));
    }

    if let Some(compose) = &view.compose {
        let (input, _) = widgets::text_input_slot(
            INPUT_SLOT_COMMENT,
            "workshop-rdb-comment-input",
            &compose.placeholder,
            window,
            cx,
        );
        state.composer = Some(tab.clone());
        body = widgets::push(body, widgets::push(widgets::composer_panel(), input));
    }

    if view.entries.is_empty() {
        body = widgets::push(body, widgets::text("", "No reviews yet."));
    } else {
        let mut list = widgets::stack_gap(2.0);
        for (idx, entry) in view.entries.iter().enumerate() {
            list = widgets::push(list, review_entry(tab, entry, idx, auth_url.clone(), state));
        }
        body = widgets::push(body, list);
    }

    if view.has_prev || view.has_next {
        let mut pager = widgets::row_between(8.0);
        if view.has_prev {
            let prev_act = register_action(
                state,
                Action::Page {
                    plugin_id: tab.plugin_id.clone(),
                    tab_id: tab.id.clone(),
                    delta: -1,
                },
            );
            pager = widgets::push_profile_button(
                pager,
                "workshop-rdb-prev",
                "Previous",
                BtnVariant::Secondary,
                BtnSize::Small,
                prev_act,
            );
        } else {
            pager = widgets::push(pager, widgets::text("", ""));
        }
        pager = widgets::push(pager, widgets::text("", &format!("Page {}", view.page)));
        if view.has_next {
            let next_act = register_action(
                state,
                Action::Page {
                    plugin_id: tab.plugin_id.clone(),
                    tab_id: tab.id.clone(),
                    delta: 1,
                },
            );
            pager = widgets::push_profile_button(
                pager,
                "workshop-rdb-next",
                "Next",
                BtnVariant::Secondary,
                BtnSize::Small,
                next_act,
            );
        }
        body = widgets::push(body, pager);
    }

    widgets::attach_review_hover_clear(&mut body);
    body
}

fn review_entry(
    tab: &ProfileTabDef,
    entry: &crate::profiles::tabs::TabEntry,
    idx: usize,
    auth_url: Option<String>,
    state: &mut UiState,
) -> Div {
    // Metadata reads as "date · badges · SYSTEM" instead of bracket soup.
    let mut meta = String::new();
    let sep = |meta: &mut String, part: &str| {
        if part.is_empty() {
            return;
        }
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(part);
    };
    sep(&mut meta, &entry.subtitle);
    for badge in &entry.badges {
        sep(&mut meta, badge);
    }
    if entry.is_system {
        sep(&mut meta, "SYSTEM");
    }

    let hover_key = widgets::review_hover_key(&entry.id);
    let hovered = widgets::review_hovered(hover_key);

    let mut row = widgets::review_entry_row();
    row = widgets::push(
        row,
        widgets::reviewer_avatar(
            &format!("review-avatar-{}", entry.id),
            &entry.author,
            &entry.author_id,
            &entry.avatar,
        ),
    );
    row = widgets::push(
        row,
        widgets::review_body(&entry.author, &meta, &entry.comment),
    );

    if entry.votable {
        let mut votes = widgets::review_vote_stack();

        let up_active = entry.voted.as_deref() == Some("up");
        let down_active = entry.voted.as_deref() == Some("down");
        let up_act = register_action(
            state,
            Action::Vote {
                plugin_id: tab.plugin_id.clone(),
                tab_id: tab.id.clone(),
                entry_id: entry.id.clone(),
                up: true,
                remove: up_active,
                auth_url: auth_url.clone(),
            },
        );
        let down_act = register_action(
            state,
            Action::Vote {
                plugin_id: tab.plugin_id.clone(),
                tab_id: tab.id.clone(),
                entry_id: entry.id.clone(),
                up: false,
                remove: down_active,
                auth_url: auth_url.clone(),
            },
        );

        // Score sits between the arrows, like Simple's review column.
        votes = widgets::push_profile_icon(
            votes,
            &format!("workshop-rdb-up-{idx}"),
            "▲",
            if up_active {
                BtnVariant::Primary
            } else {
                BtnVariant::Unfilled
            },
            up_act,
        );
        votes = widgets::push_review_score(
            votes,
            &format!("workshop-rdb-score-{idx}"),
            &entry.score.to_string(),
        );
        votes = widgets::push_profile_icon(
            votes,
            &format!("workshop-rdb-dn-{idx}"),
            "▼",
            if down_active {
                BtnVariant::Primary
            } else {
                BtnVariant::Unfilled
            },
            down_act,
        );
        row = widgets::push(row, votes);
    }

    if entry.votable {
        let mut actions = widgets::review_actions_row();
        if entry.can_delete {
            let action = register_action(
                state,
                Action::Delete {
                    plugin_id: tab.plugin_id.clone(),
                    tab_id: tab.id.clone(),
                    entry_id: entry.id.clone(),
                    auth_url: auth_url.clone(),
                },
            );
            actions = widgets::push_review_delete(
                actions,
                &format!("workshop-rdb-del-{idx}"),
                action,
                hover_key,
            );
        } else {
            let action = register_action(
                state,
                Action::Report {
                    plugin_id: tab.plugin_id.clone(),
                    tab_id: tab.id.clone(),
                    entry_id: entry.id.clone(),
                    auth_url: auth_url.clone(),
                },
            );
            actions = widgets::push_profile_icon(
                actions,
                &format!("workshop-rdb-rep-{idx}"),
                "⚑",
                BtnVariant::Unfilled,
                action,
            );
            if !entry.author_id.is_empty() {
                let action = register_action(
                    state,
                    Action::Block {
                        plugin_id: tab.plugin_id.clone(),
                        tab_id: tab.id.clone(),
                        author_id: entry.author_id.clone(),
                        auth_url: auth_url.clone(),
                    },
                );
                actions = widgets::push_profile_icon(
                    actions,
                    &format!("workshop-rdb-blk-{idx}"),
                    "⊘",
                    BtnVariant::Unfilled,
                    action,
                );
            }
        }
        if !hovered {
            widgets::set_hidden(&mut actions, true);
        }
        row = widgets::push(row, actions);
    }

    widgets::attach_review_hover(&mut row, hover_key);
    row
}
