//! Adds Workshop plugin pages to Phoenix's Android profile pager.
use crate::{
    phoenix::bridge::{self, Action},
    profiles::tabs::{self as profile_tabs, ProfileTabDef, ProfileTabView, TabEntry},
};
use phoenix_ui_mobile::{
    Op, Prop, Props, ViewKind, encode, get_prop, mirror::Mirror, prop, set_prop,
};
use phoenix_wire::{DispatchEvent, Value, decode_dispatch, without_frames};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex, OnceLock, PoisonError, mpsc},
    time::{Duration, Instant},
};

const REVIEWDB_AUTHORIZE: &str = concat!(
    "discord://action/oauth2/authorize?client_id=915703782174752809",
    "&redirect_uri=https%3A%2F%2Fmanti.vendicated.dev%2Fapi%2Freviewdb%2Fauth",
    "&response_type=code&scope=identify",
);

const PAGER: &str = "profile-tab-pages";
const PAGE: Prop = prop!("page");
const HEIGHT: Prop = Prop::HEIGHT;

#[derive(Clone, Copy, PartialEq, Eq)]
struct TabKey {
    pager: i32,
    index: usize,
    page: i32,
}

#[derive(Clone)]
enum Event {
    Open,
    Authorized,
    Layout,
    Input,
    Run(&'static str, serde_json::Value),
}

struct Tab {
    definition: ProfileTabDef,
    button: i32,
    label: i32,
    indicator: i32,
    page: i32,
    content: i32,
    body: Vec<i32>,
    height: Option<f64>,
    draft: String,
    loaded: bool,
    auth_required: bool,
}

struct Profile {
    row: i32,
    pages: i32,
    user: Option<String>,
    native_height: Option<Value>,
    selected: Option<usize>,
    tabs: Vec<Tab>,
    nodes: Vec<i32>,
    color: Value,
    inactive_color: Value,
    indicator_color: Value,
}

struct State {
    mirror: Mirror,
    pagers: HashSet<i32>,
    profiles: HashMap<i32, Profile>,
    events: HashMap<i32, (TabKey, Event)>,
    last_profile: Option<(String, Instant)>,
    next_id: i32,
    sequence: i32,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        mirror: Mirror::default(),
        pagers: HashSet::new(),
        profiles: HashMap::new(),
        events: HashMap::new(),
        last_profile: None,
        next_id: 0x6100_0000,
        sequence: 1 << 30,
    })
});

type Job = (TabKey, Event, Value);
static WORKER: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

struct ReviewDbConsent {
    tab: TabKey,
    expires: Instant,
    request: Option<i32>,
}

static REVIEWDB_CONSENT: Mutex<Option<ReviewDbConsent>> = Mutex::new(None);

fn open_reviewdb_consent(tab: TabKey) {
    let mut pending = REVIEWDB_CONSENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if pending
        .as_ref()
        .is_some_and(|consent| Instant::now() < consent.expires)
    {
        return;
    }
    *pending = Some(ReviewDbConsent {
        tab,
        expires: Instant::now() + Duration::from_secs(120),
        request: None,
    });
    drop(pending);
    if !bridge::open_discord_link(REVIEWDB_AUTHORIZE) {
        REVIEWDB_CONSENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        crate::phoenix::loader::log_error("profile tabs: could not open Discord authorization");
    }
}

pub fn track_reviewdb_consent(url: &str, path: &str, id: i32) -> bool {
    let Some((endpoint, query)) = path.split_once('?') else {
        return false;
    };
    if !url.starts_with("https://discord.com/api/")
        || endpoint != "/oauth2/authorize"
        || !query
            .split('&')
            .any(|part| part == "client_id=915703782174752809")
    {
        return false;
    }
    let mut pending = REVIEWDB_CONSENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(consent) = pending
        .as_mut()
        .filter(|consent| Instant::now() < consent.expires)
    else {
        return false;
    };
    consent.request = Some(id);
    crate::phoenix::loader::log_info("ReviewDB: Discord consent request received");
    true
}

pub fn complete_reviewdb_consent(id: i32, status: u16, body: &[u8]) -> Option<Vec<u8>> {
    let mut pending = REVIEWDB_CONSENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let consent = pending
        .as_ref()
        .filter(|consent| consent.request == Some(id))?;
    if Instant::now() >= consent.expires || !(200..300).contains(&status) {
        pending.take();
        return None;
    }
    let consent = pending.take()?;
    drop(pending);

    let reply: serde_json::Value = serde_json::from_slice(body).ok()?;
    let location = reply["location"].as_str()?;
    let query = location.strip_prefix("https://manti.vendicated.dev/api/reviewdb/auth?")?;
    let code = query
        .split('&')
        .find_map(|part| part.strip_prefix("code="))?;
    if code.is_empty()
        || code.len() > 512
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    WORKER
        .get()?
        .send((consent.tab, Event::Authorized, string(code)))
        .ok()?;
    Some(br#"{"location":"https://discord.com/oauth2/authorized"}"#.to_vec())
}

fn exchange_reviewdb_consent(code: &str) -> anyhow::Result<()> {
    let current_user = crate::plugins::context::current_user();
    let user = current_user["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Workshop could not identify your Discord account."))?;
    let url = format!(
        "https://manti.vendicated.dev/api/reviewdb/auth?code={code}&returnType=json&clientMod=fairecord"
    );
    let (status, body) =
        bridge::http_get(&url).map_err(|_| anyhow::anyhow!("Could not reach ReviewDB."))?;
    let reply: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| anyhow::anyhow!("ReviewDB returned an invalid sign-in response."))?;
    anyhow::ensure!(
        (200..300).contains(&status) && reply["success"] == true,
        "ReviewDB rejected sign-in."
    );
    let token = reply["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| anyhow::anyhow!("ReviewDB did not return a session."))?;
    let result = profile_tabs::run_action(
        "reviewdb",
        "reviews",
        user,
        "set_token",
        json!({"token": token}),
    )?;
    anyhow::ensure!(
        !result.auth_required,
        "Workshop could not verify the ReviewDB session."
    );
    Ok(())
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn start() {
    let (tx, rx) = mpsc::channel();
    if WORKER.set(tx).is_ok() {
        std::thread::spawn(move || {
            for (key, event, payload) in rx {
                handle(key, event, payload);
            }
        });
    }
}

pub fn observe_request(path: &str) {
    let Some(id) = path
        .split('?')
        .next()
        .and_then(|path| path.rsplit_once("/users/"))
        .and_then(|(_, rest)| rest.strip_suffix("/profile"))
        .filter(|id| valid_user(id))
    else {
        return;
    };
    state().last_profile = Some((id.to_owned(), Instant::now()));
}

fn valid_user(id: &str) -> bool {
    id.len() >= 15 && id.parse::<u64>().is_ok() && id.bytes().all(|b| b.is_ascii_digit())
}

fn string(s: &str) -> Value {
    Value::Str(s.to_owned())
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::F64(n) => Some(*n),
        Value::I32(n) => Some(f64::from(*n)),
        _ => None,
    }
}

fn column() -> Props {
    vec![
        (prop!("direction"), string("column")),
        (prop!("width"), string("fill")),
    ]
}

fn label(text: &str, size: f64, color: Value) -> Props {
    vec![
        (Prop::TEXT, string(text)),
        (Prop::FONT_SIZE, Value::F64(size)),
        (Prop::COLOR, color),
    ]
}

fn update(id: i32, prop: Prop, value: Value) -> Op {
    Op::Update {
        id,
        props: vec![(prop, value)],
    }
}

fn apply(ops: &[Op]) {
    if !ops.is_empty() && !bridge::apply_ops(&encode(ops)) {
        crate::phoenix::loader::log_error("profile tabs: failed to update Android UI");
    }
}

impl State {
    fn node(&mut self, ops: &mut Vec<Op>, kind: ViewKind, props: Props, kids: Vec<i32>) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        ops.push(Op::Create { id, kind, props });
        if !kids.is_empty() {
            ops.push(Op::Children { id, ids: kids });
        }
        id
    }

    fn button(&mut self, ops: &mut Vec<Op>, title: &str, color: Value, aid: Option<String>) -> i32 {
        let mut props = label(title, 14.0, color);
        props.extend([
            (Prop::ROLE, string("button")),
            (Prop::ON, Value::Arr(vec![string("press")])),
            (Prop::PADDING, Value::Rect([12.0, 12.0, 12.0, 12.0])),
        ]);
        if let Some(aid) = aid {
            props.push((Prop::ACCESSIBILITY_ID, Value::Str(aid)));
        }
        self.node(ops, ViewKind::Text, props, vec![])
    }

    fn rows(&self, pager: i32) -> Option<(i32, i32)> {
        // Sunbird's profile hierarchy: the tab strip precedes the frame that
        // contains the pager. Its last child is Phoenix's sliding indicator.
        let frame = self.mirror.parent(pager)?;
        let siblings = self.mirror.kids(self.mirror.parent(frame)?);
        let at = siblings.iter().position(|id| *id == frame)?;
        let mut row = *siblings.get(at.checked_sub(1)?)?;
        for _ in 0..4 {
            row = *self.mirror.kids(row).first()?;
        }
        let pages = *self.mirror.kids(pager).first()?;
        (self.mirror.kids(row).len() >= 2 && !self.mirror.kids(pages).is_empty())
            .then_some((row, pages))
    }

    fn user(&self, pager: i32) -> Option<String> {
        // Search only the header preceding the strip, outside the pages with
        // other users' avatars (mutual friends, for example).
        let frame = self.mirror.parent(pager)?;
        let mut branch = frame;
        for _ in 0..5 {
            let Some(parent) = self.mirror.parent(branch) else {
                break;
            };
            let siblings = self.mirror.kids(parent);
            for &sibling in siblings.iter().take_while(|&&id| id != branch) {
                if let Some(user) = self.avatar_user(sibling, false, 0) {
                    return Some(user);
                }
            }
            branch = parent;
        }
        self.last_profile
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(5))
            .map(|(user, _)| user.clone())
    }

    fn avatar_user(&self, node: i32, avatar: bool, depth: usize) -> Option<String> {
        if depth >= 12 {
            return None;
        }
        let avatar = avatar || self.mirror.accessibility_id(node) == Some("Avatar");
        if avatar
            && let Some(uri) = self
                .mirror
                .props(node)
                .and_then(|props| get_prop(props, Prop::URI))
                .and_then(Value::as_str)
            && let Some((_, rest)) = uri
                .split_once("/users/")
                .or_else(|| uri.split_once("/avatars/"))
            && let Some(id) = rest.split('/').next().filter(|id| valid_user(id))
        {
            return Some(id.to_owned());
        }
        self.mirror
            .kids(node)
            .iter()
            .find_map(|&kid| self.avatar_user(kid, avatar, depth + 1))
    }

    fn tab_label(&self, tab: i32) -> Option<i32> {
        let inner = *self.mirror.kids(tab).first()?;
        let label = *self.mirror.kids(inner).first()?;
        (self.mirror.kind(label) == Some(&ViewKind::Text)).then_some(label)
    }

    fn tab_props(&self, id: i32) -> Props {
        let mut props = self.mirror.props(id).cloned().unwrap_or_default();
        props.retain(|(key, _)| {
            ![
                prop!("viewMotion"),
                prop!("worklet"),
                prop!("portalSlot"),
                Prop::ON,
                Prop::ACCESSIBILITY_ID,
                Prop::ACCESSIBILITY_LABEL,
            ]
            .contains(key)
        });
        props
    }

    fn build_tab(
        &mut self,
        ops: &mut Vec<Op>,
        profile: &Profile,
        template: Option<i32>,
        definition: &ProfileTabDef,
    ) -> (i32, i32, i32) {
        let mut root = template.map(|id| self.tab_props(id)).unwrap_or_default();
        let inner = template.and_then(|id| self.mirror.kids(id).first().copied());
        let inner_props = inner
            .map(|id| self.tab_props(id))
            .unwrap_or_else(|| vec![(Prop::PADDING, Value::Rect([8.0, 8.0, 8.0, 8.0]))]);
        let mut text_props = template
            .and_then(|id| self.tab_label(id))
            .map(|id| self.tab_props(id))
            .unwrap_or_else(|| label(&definition.title, 14.0, profile.inactive_color.clone()));
        set_prop(&mut text_props, prop!("spans"), None);
        set_prop(&mut text_props, Prop::TEXT, Some(string(&definition.title)));
        set_prop(
            &mut text_props,
            Prop::COLOR,
            Some(profile.inactive_color.clone()),
        );

        set_prop(&mut root, Prop::PADDING, None);
        for (key, value) in [
            (prop!("direction"), string("column")),
            (prop!("align"), string("center")),
            (Prop::ON, Value::Arr(vec![string("press")])),
            (Prop::ROLE, string("tab")),
            (Prop::ACCESSIBILITY_LABEL, string(&definition.title)),
            (
                Prop::ACCESSIBILITY_ID,
                string(&format!(
                    "workshop.{}.{}",
                    definition.plugin_id, definition.id
                )),
            ),
            (prop!("accessibilitySelected"), Value::Bool(false)),
        ] {
            set_prop(&mut root, key, Some(value));
        }
        let label = self.node(ops, ViewKind::Text, text_props, vec![]);
        let inner = self.node(ops, ViewKind::View, inner_props, vec![label]);
        let indicator = self.node(
            ops,
            ViewKind::View,
            vec![
                (prop!("width"), string("fill")),
                (Prop::HEIGHT, Value::F64(2.0)),
                (Prop::MARGIN, Value::Rect([0.0, 12.0, 0.0, 0.0])),
                (Prop::RADIUS_TOP_LEFT, Value::F64(4.0)),
                (Prop::RADIUS_TOP_RIGHT, Value::F64(4.0)),
                (prop!("background"), Value::I64(0)),
            ],
            vec![],
        );
        let button = self.node(ops, ViewKind::View, root, vec![inner, indicator]);
        (button, label, indicator)
    }

    fn mount(&mut self, pager: i32, row: i32, pages: i32, ops: &mut Vec<Op>) {
        let definitions = profile_tabs::registered();
        if definitions.is_empty() {
            return;
        }
        let width = self
            .mirror
            .kids(pages)
            .first()
            .and_then(|id| self.mirror.props(*id))
            .and_then(|props| get_prop(props, prop!("width")))
            .cloned()
            .unwrap_or_else(|| string("fill"));
        let (indicator, tabs) = self.mirror.kids(row).split_last().unwrap();
        let selected = |id| {
            self.mirror
                .props(id)
                .and_then(|props| get_prop(props, prop!("accessibilitySelected")))
                == Some(&Value::Bool(true))
        };
        let template = tabs
            .iter()
            .copied()
            .find(|&id| !selected(id) && self.tab_label(id).is_some());
        let tab_color = |id| {
            self.tab_label(id)
                .and_then(|label| self.mirror.props(label))
                .and_then(|props| get_prop(props, Prop::COLOR))
                .cloned()
        };
        let color = tabs
            .iter()
            .copied()
            .find(|&id| selected(id))
            .or_else(|| tabs.first().copied())
            .and_then(tab_color)
            .unwrap_or(Value::I64(0xfff2f3f5));
        let inactive_color = template
            .and_then(tab_color)
            .unwrap_or(Value::I64(0xffb5bac1));
        let indicator_color = self
            .mirror
            .props(*indicator)
            .and_then(|props| get_prop(props, prop!("background")))
            .cloned()
            .unwrap_or_else(|| color.clone());
        let mut profile = Profile {
            row,
            pages,
            user: self.user(pager),
            native_height: self
                .mirror
                .props(pager)
                .and_then(|p| get_prop(p, HEIGHT))
                .cloned(),
            selected: None,
            tabs: vec![],
            nodes: vec![],
            color,
            inactive_color,
            indicator_color,
        };
        for (index, definition) in definitions.into_iter().enumerate() {
            let (button, label, indicator) = self.build_tab(ops, &profile, template, &definition);
            let mut props = column();
            props.extend([
                (Prop::PADDING, Value::Rect([16.0; 4])),
                (Prop::GAP, Value::F64(12.0)),
                (Prop::ON, Value::Arr(vec![string("layout")])),
            ]);
            let content = self.node(ops, ViewKind::View, props, vec![]);
            let scroll = self.node(
                ops,
                ViewKind::Scroll,
                vec![
                    (prop!("scrollLocked"), Value::Bool(true)),
                    (prop!("width"), string("fill")),
                    (prop!("align"), string("stretch")),
                    (prop!("maxHeight"), string("100%")),
                ],
                vec![content],
            );
            let page = self.node(
                ops,
                ViewKind::View,
                vec![
                    (prop!("width"), width.clone()),
                    (prop!("align"), string("stretch")),
                    (HEIGHT, string("fill")),
                    (prop!("direction"), string("column")),
                ],
                vec![scroll],
            );
            let key = TabKey { pager, index, page };
            self.events.insert(button, (key, Event::Open));
            self.events.insert(content, (key, Event::Layout));
            profile
                .nodes
                .extend((label..=button).chain([content, scroll, page]));
            profile.tabs.push(Tab {
                definition,
                button,
                label,
                indicator,
                page,
                content,
                body: vec![],
                height: None,
                draft: String::new(),
                loaded: false,
                auth_required: false,
            });
        }
        self.profiles.insert(pager, profile);
    }

    fn unmount(&mut self, pager: i32, ops: &mut Vec<Op>) {
        if let Some(profile) = self.profiles.remove(&pager) {
            let mut ids = profile.nodes;
            ids.extend(profile.tabs.into_iter().flat_map(|tab| tab.body));
            for id in &ids {
                self.events.remove(id);
            }
            ops.push(Op::Delete { ids });
        }
    }

    fn show(&mut self, key: TabKey) -> Vec<Op> {
        let profile = self.profiles.get_mut(&key.pager).unwrap();
        profile.selected = Some(key.index);
        let index = self.mirror.kids(profile.pages).len() + key.index;
        let height = profile.tabs[key.index].height;
        let strip = self.mirror.parent(profile.row);
        let strip_index = self.mirror.kids(profile.row).len().saturating_sub(1) + key.index;
        let mut ops = vec![self.page_op(key.pager, index)];
        if let Some(id) = strip {
            ops.push(Op::ScrollTo {
                id,
                value: Value::Obj(vec![
                    (Prop::INDEX.key(), Value::I32(strip_index as i32)),
                    (prop!("align").key(), string("reveal")),
                    (prop!("offset").key(), Value::F64(16.0)),
                    (prop!("animated").key(), Value::Bool(true)),
                ]),
            });
        }
        if let Some(height) = height {
            ops.push(update(key.pager, HEIGHT, Value::F64(height)));
        }
        self.selection_ops(key.pager, &mut ops);
        ops
    }

    fn page_op(&mut self, pager: i32, index: usize) -> Op {
        self.sequence += 1;
        update(
            pager,
            PAGE,
            Value::Obj(vec![
                (prop!("seq").key(), Value::I32(self.sequence)),
                (Prop::INDEX.key(), Value::I32(index as i32)),
                (prop!("animated").key(), Value::Bool(true)),
            ]),
        )
    }

    fn selection_ops(&self, pager: i32, ops: &mut Vec<Op>) {
        let profile = &self.profiles[&pager];
        if let Some(&indicator) = self.mirror.kids(profile.row).last() {
            ops.push(update(
                indicator,
                prop!("hidden"),
                Value::Bool(profile.selected.is_some()),
            ));
        }
        for (index, tab) in profile.tabs.iter().enumerate() {
            let selected = profile.selected == Some(index);
            ops.push(update(
                tab.button,
                prop!("accessibilitySelected"),
                Value::Bool(selected),
            ));
            ops.push(update(
                tab.label,
                Prop::COLOR,
                if selected {
                    profile.color.clone()
                } else {
                    profile.inactive_color.clone()
                },
            ));
            ops.push(update(
                tab.indicator,
                prop!("background"),
                if selected {
                    profile.indicator_color.clone()
                } else {
                    Value::I64(0)
                },
            ));
        }
    }
}

pub fn rewrite(ops: &[Op]) -> Option<Vec<Op>> {
    let mut state = state();
    let (_, deleted) = state.mirror.apply(ops, true);
    for op in ops {
        if let Op::Create { id, props, .. } | Op::Update { id, props } = op
            && get_prop(props, Prop::ACCESSIBILITY_ID).and_then(Value::as_str) == Some(PAGER)
        {
            state.pagers.insert(*id);
        }
    }
    let mut out = vec![];
    let mut touched = HashSet::new();
    for &id in &deleted {
        state.pagers.remove(&id);
    }
    let candidates: Vec<_> = state
        .pagers
        .iter()
        .copied()
        .chain(
            state
                .profiles
                .keys()
                .filter(|id| !state.pagers.contains(id))
                .copied(),
        )
        .collect();
    for pager in candidates {
        let anchors = state
            .pagers
            .contains(&pager)
            .then(|| state.rows(pager))
            .flatten();
        if let Some(profile) = state.profiles.get(&pager)
            && anchors != Some((profile.row, profile.pages))
        {
            state.unmount(pager, &mut out);
        }
        if let Some((row, pages)) = anchors
            && !state.profiles.contains_key(&pager)
        {
            state.mount(pager, row, pages, &mut out);
            touched.extend([row, pages]);
        }
    }
    let mut profiles = std::mem::take(&mut state.profiles);
    for (&pager, profile) in &mut profiles {
        for op in ops {
            match op {
                Op::Children { id, .. } | Op::ChildEdits { id, .. }
                    if *id == profile.row || *id == profile.pages =>
                {
                    touched.insert(*id);
                }
                Op::Update { id, props } if *id == pager => {
                    if let Some(height) = get_prop(props, HEIGHT) {
                        profile.native_height = Some(height.clone());
                        if let Some(height) = profile.selected.and_then(|i| profile.tabs[i].height)
                        {
                            out.push(update(pager, HEIGHT, Value::F64(height)));
                        }
                    }
                }
                _ => {}
            }
        }
        if touched.contains(&profile.row) {
            let mut ids = state.mirror.kids(profile.row).to_vec();
            let at = ids.len().saturating_sub(1);
            ids.splice(at..at, profile.tabs.iter().map(|tab| tab.button));
            out.push(Op::Children {
                id: profile.row,
                ids,
            });
        }
        if touched.contains(&profile.pages) {
            let mut ids = state.mirror.kids(profile.pages).to_vec();
            ids.extend(profile.tabs.iter().map(|tab| tab.page));
            out.push(Op::Children {
                id: profile.pages,
                ids,
            });
        }
    }
    state.profiles = profiles;
    if out.is_empty() {
        return None;
    }
    // Apply Rust's original child edits to its unmodified child list. A
    // preceding Workshop splice would otherwise shift indices in those edits.
    let mut rewritten: Vec<_> = ops.iter().filter(|op| {
        !matches!(op, Op::Children { id, .. } | Op::ChildEdits { id, .. } if touched.contains(id)
            && state.profiles.values().any(|p| p.row == *id || p.pages == *id))
    }).cloned().collect();
    rewritten.extend(out);
    Some(rewritten)
}

pub fn filter_dispatch(frame: &[u8]) -> Action {
    let Ok(items) = decode_dispatch(frame) else {
        return Action::Pass;
    };
    let Some(worker) = WORKER.get() else {
        return Action::Pass;
    };
    let mut taken = vec![];
    let mut updates = vec![];
    {
        let mut state = state();
        for item in &items {
            let DispatchEvent::View {
                node,
                event,
                payload,
            } = &item.event
            else {
                continue;
            };
            if let Some((key, handler)) = state.events.get(node).cloned() {
                let expected = match handler {
                    Event::Layout => prop!("layout"),
                    Event::Input => Prop::CHANGE_TEXT,
                    _ => Prop::PRESS,
                };
                if *event == expected.key() {
                    let _ = worker.send((key, handler, payload.clone()));
                }
                taken.push(item.offset);
                continue;
            }
            let page_event = [
                prop!("pageSelect"),
                prop!("pageSettle"),
                prop!("pageScroll"),
            ]
            .iter()
            .any(|prop| prop.key() == *event);
            if page_event && let Some(profile) = state.profiles.get(node) {
                let native_count = state.mirror.kids(profile.pages).len();
                let page = payload.field(PAGE.key()).and_then(number);
                let offset = payload.field(prop!("offset").key()).and_then(number);
                if page
                    .or(offset)
                    .is_some_and(|at| at > (native_count - 1) as f64 + 0.001)
                {
                    taken.push(item.offset);
                    if *event != prop!("pageScroll").key()
                        && let Some(index) =
                            page.map(|page| (page as usize).saturating_sub(native_count))
                        && let Some(tab) = profile.tabs.get(index)
                        && profile.selected != Some(index)
                    {
                        let _ = worker.send((
                            TabKey {
                                pager: *node,
                                index,
                                page: tab.page,
                            },
                            Event::Open,
                            Value::Null,
                        ));
                    }
                    continue;
                }
            }
            let destination = if *event == Prop::PRESS.key() {
                state.profiles.iter().find_map(|(&pager, profile)| {
                    let tabs = state.mirror.kids(profile.row);
                    profile.selected?;
                    let index = tabs[..tabs.len().saturating_sub(1)]
                        .iter()
                        .position(|id| id == node)?;
                    Some((pager, Some(index)))
                })
            } else if *event == prop!("pageSelect").key()
                && payload.field(PAGE.key()).and_then(number).is_some()
                && state
                    .profiles
                    .get(node)
                    .is_some_and(|p| p.selected.is_some())
            {
                Some((*node, None))
            } else {
                None
            };
            if let Some((pager, index)) = destination {
                if let Some(index) = index {
                    updates.push(state.page_op(pager, index));
                }
                let profile = state.profiles.get_mut(&pager).unwrap();
                profile.selected = None;
                if let Some(height) = profile.native_height.clone() {
                    updates.push(update(pager, HEIGHT, height));
                }
                state.selection_ops(pager, &mut updates);
            }
        }
    }
    apply(&updates);
    match (taken.len(), frame.first()) {
        (0, _) => Action::Pass,
        (count, _) if count == items.len() => Action::Drop,
        (_, Some(4)) => Action::Replace(without_frames(frame, &taken)),
        _ => Action::Drop,
    }
}

impl State {
    fn tab(&self, key: TabKey) -> Option<&Tab> {
        self.profiles
            .get(&key.pager)?
            .tabs
            .get(key.index)
            .filter(|tab| tab.page == key.page)
    }

    fn review_row(&mut self, ops: &mut Vec<Op>, key: TabKey, entry: &TabEntry) -> i32 {
        let profile = &self.profiles[&key.pager];
        let text = profile.inactive_color.clone();
        let muted = profile.inactive_color.clone();
        let avatar = if entry.avatar.starts_with("https://") {
            entry.avatar.clone()
        } else {
            crate::plugins::context::default_avatar_url(&entry.author_id, None)
        };
        let avatar = self.node(
            ops,
            ViewKind::Image,
            vec![
                (Prop::URI, string(&avatar)),
                (prop!("width"), Value::F64(40.0)),
                (HEIGHT, Value::F64(40.0)),
                (Prop::RADIUS, Value::F64(20.0)),
            ],
            vec![],
        );

        let mut name = label(&entry.author, 15.0, text.clone());
        name.extend([
            (prop!("fontWeight"), Value::I32(600)),
            (prop!("maxLines"), Value::I32(1)),
            (prop!("shrink"), Value::Bool(true)),
        ]);
        let mut header = vec![self.node(ops, ViewKind::Text, name, vec![])];
        if !entry.subtitle.is_empty() {
            header.push(self.node(
                ops,
                ViewKind::Text,
                label(&entry.subtitle, 12.0, muted.clone()),
                vec![],
            ));
        }
        let header = self.node(
            ops,
            ViewKind::View,
            vec![
                (prop!("direction"), string("row")),
                (prop!("align"), string("center")),
                (Prop::GAP, Value::F64(6.0)),
            ],
            header,
        );
        let comment = self.node(
            ops,
            ViewKind::Text,
            label(&entry.comment, 14.0, text),
            vec![],
        );
        let body = self.node(
            ops,
            ViewKind::View,
            vec![
                (prop!("direction"), string("column")),
                (prop!("flex"), Value::F64(1.0)),
                (prop!("align"), string("stretch")),
                (Prop::GAP, Value::F64(4.0)),
            ],
            vec![header, comment],
        );

        let mut row = vec![avatar, body];
        if entry.votable {
            let up = self.vote_icon(ops, key, entry, true, muted.clone());
            let mut score = label(&entry.score.to_string(), 14.0, muted.clone());
            score.push((prop!("fontWeight"), Value::I32(700)));
            let score = self.node(ops, ViewKind::Text, score, vec![]);
            let down = self.vote_icon(ops, key, entry, false, muted);
            row.push(self.node(
                ops,
                ViewKind::View,
                vec![
                    (prop!("direction"), string("column")),
                    (prop!("align"), string("center")),
                    (prop!("width"), Value::F64(32.0)),
                ],
                vec![up, score, down],
            ));
        }
        self.node(
            ops,
            ViewKind::View,
            vec![
                (prop!("direction"), string("row")),
                (prop!("align"), string("start")),
                (prop!("width"), string("fill")),
                (Prop::PADDING, Value::Rect([0.0, 4.0, 0.0, 4.0])),
                (Prop::GAP, Value::F64(12.0)),
            ],
            row,
        )
    }

    fn vote_icon(
        &mut self,
        ops: &mut Vec<Op>,
        key: TabKey,
        entry: &TabEntry,
        up: bool,
        muted: Value,
    ) -> i32 {
        let (icon, name, vote, active_color) = if up {
            ("▲", "Upvote", "up", 0xff3ba55c)
        } else {
            ("▼", "Downvote", "down", 0xffed4245)
        };
        let remove = entry.voted.as_deref() == Some(vote);
        let color = if remove {
            Value::I64(active_color)
        } else {
            muted
        };
        let mut props = label(icon, 14.0, color);
        props.extend([
            (Prop::ROLE, string("button")),
            (
                Prop::ACCESSIBILITY_LABEL,
                string(&if remove {
                    format!("Undo {name}")
                } else {
                    name.to_owned()
                }),
            ),
            (Prop::ON, Value::Arr(vec![string("press")])),
            (Prop::PADDING, Value::Rect([8.0, 6.0, 8.0, 6.0])),
        ]);
        let id = self.node(ops, ViewKind::Text, props, vec![]);
        self.events.insert(
            id,
            (
                key,
                Event::Run(
                    "vote",
                    json!({
                        "entry_id": entry.id, "up": up, "remove": remove,
                    }),
                ),
            ),
        );
        id
    }

    fn draw(&mut self, key: TabKey, result: Result<ProfileTabView, String>) -> Vec<Op> {
        let Some(tab) = self.tab(key) else {
            return vec![];
        };
        let content = tab.content;
        let old = tab.body.clone();
        let draft = tab.draft.clone();
        let color = self.profiles[&key.pager].inactive_color.clone();
        let first = self.next_id;
        let mut ops = vec![];
        let mut kids = vec![];
        match result {
            Ok(view) => {
                let has_error = view.notice.as_ref().is_some_and(|notice| notice.error);
                if let Some(notice) = view.notice {
                    let color = if notice.error {
                        Value::I64(0xfffa777c)
                    } else {
                        color.clone()
                    };
                    kids.push(self.node(
                        &mut ops,
                        ViewKind::Text,
                        label(&notice.text, 14.0, color),
                        vec![],
                    ));
                }
                if let Some(count) = view.review_count {
                    let count_label = if count == 1 { "review" } else { "reviews" };
                    let summary = match view.rating {
                        Some(rating) => format!("{count} {count_label} · rating {rating}"),
                        None => format!("{count} {count_label}"),
                    };
                    let mut heading = label("User reviews", 13.0, color.clone());
                    heading.push((prop!("fontWeight"), Value::I32(700)));
                    let heading = self.node(&mut ops, ViewKind::Text, heading, vec![]);
                    let summary = self.node(
                        &mut ops,
                        ViewKind::Text,
                        label(&summary, 14.0, color.clone()),
                        vec![],
                    );
                    let mut props = column();
                    props.push((Prop::GAP, Value::F64(4.0)));
                    kids.push(self.node(&mut ops, ViewKind::View, props, vec![heading, summary]));
                }
                if !view.auth_required
                    && let Some(compose) = view.compose
                {
                    kids.push(self.composer(
                        &mut ops,
                        key,
                        &compose.placeholder,
                        &draft,
                        &compose.button,
                        color.clone(),
                    ));
                }
                if has_error && view.entries.is_empty() {
                    kids.push(self.action(
                        &mut ops,
                        key,
                        "Retry",
                        "refresh",
                        json!({}),
                        color.clone(),
                    ));
                } else if view.entries.is_empty() {
                    kids.push(self.node(
                        &mut ops,
                        ViewKind::Text,
                        label("No reviews yet.", 14.0, color.clone()),
                        vec![],
                    ));
                }
                let divider_color = match color {
                    Value::I32(rgb) => i64::from(rgb),
                    Value::I64(rgb) => rgb,
                    _ => 0xff778091,
                };
                for (index, entry) in view.entries.into_iter().enumerate() {
                    if index > 0 {
                        kids.push(self.node(
                            &mut ops,
                            ViewKind::View,
                            vec![
                                (prop!("width"), string("fill")),
                                (HEIGHT, Value::F64(1.0)),
                                (
                                    prop!("background"),
                                    Value::I64((divider_color & 0x00ff_ffff) | 0x2600_0000),
                                ),
                            ],
                            vec![],
                        ));
                    }
                    kids.push(self.review_row(&mut ops, key, &entry));
                }
                for (show, title, delta) in [
                    (view.has_prev, "Previous page", -1),
                    (view.has_next, "Next page", 1),
                ] {
                    if show {
                        kids.push(self.action(
                            &mut ops,
                            key,
                            title,
                            "page",
                            json!({"delta": delta}),
                            color.clone(),
                        ));
                    }
                }
            }
            Err(error) => {
                kids.push(self.node(
                    &mut ops,
                    ViewKind::Text,
                    label(&error, 14.0, color.clone()),
                    vec![],
                ));
                kids.push(self.action(&mut ops, key, "Retry", "refresh", json!({}), color));
            }
        }
        ops.push(Op::Children {
            id: content,
            ids: kids,
        });
        for id in &old {
            self.events.remove(id);
        }
        if !old.is_empty() {
            ops.push(Op::Delete { ids: old });
        }
        self.profiles.get_mut(&key.pager).unwrap().tabs[key.index].body =
            (first..self.next_id).collect();
        ops
    }

    fn composer(
        &mut self,
        ops: &mut Vec<Op>,
        key: TabKey,
        placeholder: &str,
        draft: &str,
        send_label: &str,
        color: Value,
    ) -> i32 {
        let rgb = match color {
            Value::I32(value) => i64::from(value),
            Value::I64(value) => value,
            _ => 0xff778091,
        } & 0x00ff_ffff;
        let input = self.node(
            ops,
            ViewKind::Input,
            vec![
                (prop!("flex"), Value::F64(1.0)),
                (Prop::HEIGHT, Value::F64(40.0)),
                (Prop::COLOR, color.clone()),
                (prop!("placeholderColor"), Value::I64(rgb | 0xc000_0000)),
                (Prop::FONT_SIZE, Value::F64(15.0)),
                (Prop::PADDING, Value::Rect([6.0, 12.0, 6.0, 12.0])),
                (Prop::PLACEHOLDER, string(placeholder)),
                (Prop::VALUE, string(draft)),
                (Prop::ON, Value::Arr(vec![string("changeText")])),
            ],
            vec![],
        );
        self.events.insert(input, (key, Event::Input));
        let icon = self.node(
            ops,
            ViewKind::Image,
            vec![
                (Prop::URI, string("res://ic_mana_send_message")),
                (prop!("width"), Value::F64(21.0)),
                (HEIGHT, Value::F64(21.0)),
                (Prop::TINT, color),
            ],
            vec![],
        );
        let send = self.node(
            ops,
            ViewKind::View,
            vec![
                (HEIGHT, Value::F64(40.0)),
                (prop!("width"), Value::F64(44.0)),
                (prop!("align"), string("center")),
                (prop!("justify"), string("center")),
                (Prop::ROLE, string("button")),
                (Prop::ACCESSIBILITY_LABEL, string(send_label)),
                (Prop::ON, Value::Arr(vec![string("press")])),
            ],
            vec![icon],
        );
        self.events
            .insert(send, (key, Event::Run("submit", json!({}))));
        self.node(
            ops,
            ViewKind::View,
            vec![
                (prop!("width"), string("fill")),
                (prop!("direction"), string("row")),
                (prop!("align"), string("center")),
                (Prop::RADIUS, Value::F64(9.0)),
                (prop!("borderWidth"), Value::F64(1.0)),
                (prop!("borderColor"), Value::I64(rgb | 0x3300_0000)),
                (prop!("background"), Value::I64(rgb | 0x0800_0000)),
            ],
            vec![input, send],
        )
    }

    fn action(
        &mut self,
        ops: &mut Vec<Op>,
        key: TabKey,
        title: &str,
        name: &'static str,
        data: serde_json::Value,
        color: Value,
    ) -> i32 {
        let id = self.button(ops, title, color, None);
        self.events.insert(id, (key, Event::Run(name, data)));
        id
    }
}

fn finish_reviewdb_consent(key: TabKey, code: &str) {
    let result = exchange_reviewdb_consent(code);
    if result.is_ok() {
        crate::phoenix::loader::log_info("ReviewDB: verified session saved");
        for profile in state().profiles.values_mut() {
            for tab in &mut profile.tabs {
                if tab.definition.plugin_id == "reviewdb" {
                    tab.auth_required = false;
                    tab.loaded = false;
                }
            }
        }
    } else {
        crate::phoenix::loader::log_error("ReviewDB: sign-in did not save a session");
    }

    let user = {
        let state = state();
        if state.tab(key).is_none() {
            return;
        }
        state.profiles[&key.pager]
            .user
            .clone()
            .or_else(|| state.user(key.pager))
    };
    let view = result
        .and_then(|()| {
            let user = user.ok_or_else(|| anyhow::anyhow!("Could not identify this profile."))?;
            profile_tabs::render_tab("reviewdb", "reviews", &user)
        })
        .map_err(|error| error.to_string());
    let ops = {
        let mut state = state();
        if state.tab(key).is_none() {
            return;
        }
        let tab = &mut state.profiles.get_mut(&key.pager).unwrap().tabs[key.index];
        tab.loaded = view.is_ok();
        if let Ok(view) = &view {
            tab.auth_required = view.auth_required;
        }
        state.draw(key, view)
    };
    apply(&ops);
}

fn handle(key: TabKey, event: Event, payload: Value) {
    if matches!(event, Event::Authorized) {
        if let Some(code) = payload.as_str() {
            finish_reviewdb_consent(key, code);
        }
        return;
    }
    let (definition, user, action) = {
        let mut state = state();
        let Some(tab) = state.tab(key) else { return };
        match event {
            Event::Layout => {
                let Some(height) = payload
                    .field(HEIGHT.key())
                    .and_then(number)
                    .filter(|h| h.is_finite() && *h >= 1.0)
                else {
                    return;
                };
                let profile = state.profiles.get_mut(&key.pager).unwrap();
                let tab = &mut profile.tabs[key.index];
                if tab.height.is_some_and(|old| (old - height).abs() < 1.0) {
                    return;
                }
                tab.height = Some(height);
                let selected = profile.selected == Some(key.index);
                drop(state);
                if selected {
                    apply(&[update(key.pager, HEIGHT, Value::F64(height))]);
                }
                return;
            }
            Event::Input => {
                if let Some(value) = payload
                    .field(Prop::TEXT.key())
                    .and_then(Value::as_str)
                    .or_else(|| payload.field(Prop::VALUE.key()).and_then(Value::as_str))
                    .or_else(|| payload.as_str())
                {
                    state.profiles.get_mut(&key.pager).unwrap().tabs[key.index].draft =
                        value.chars().take(2048).collect();
                }
                return;
            }
            Event::Open => {
                let loaded = tab.loaded;
                let definition = tab.definition.clone();
                let user = state.profiles[&key.pager]
                    .user
                    .clone()
                    .or_else(|| state.user(key.pager));
                let mut ops = state.show(key);
                if !loaded {
                    let content = state.tab(key).unwrap().content;
                    let color = state.profiles[&key.pager].color.clone();
                    let title = state.node(
                        &mut ops,
                        ViewKind::Text,
                        label("Loading reviews…", 14.0, color),
                        vec![],
                    );
                    ops.push(Op::Children {
                        id: content,
                        ids: vec![title],
                    });
                    let profile = state.profiles.get_mut(&key.pager).unwrap();
                    profile.user = user.clone();
                    profile.tabs[key.index].body.push(title);
                }
                drop(state);
                apply(&ops);
                if loaded {
                    return;
                }
                (definition, user, None)
            }
            Event::Authorized => unreachable!(),
            Event::Run(action, mut data) => {
                if tab.definition.plugin_id == "reviewdb"
                    && tab.auth_required
                    && matches!(action, "vote" | "submit" | "delete" | "report" | "block")
                {
                    drop(state);
                    open_reviewdb_consent(key);
                    return;
                }
                if action == "submit" {
                    data["text"] = json!(tab.draft);
                }
                let profile = &state.profiles[&key.pager];
                (
                    tab.definition.clone(),
                    profile.user.clone().or_else(|| state.user(key.pager)),
                    Some((action, data)),
                )
            }
        }
    };

    let submitted = action.as_ref().is_some_and(|(name, _)| *name == "submit");
    let result = match user {
        Some(user) => match action {
            Some((action, data)) => {
                profile_tabs::run_action(&definition.plugin_id, &definition.id, &user, action, data)
            }
            None => profile_tabs::render_tab(&definition.plugin_id, &definition.id, &user),
        }
        .map_err(|error| format!("Could not load reviews. {error}")),
        None => Err("Could not identify this profile. Close it and open it again.".to_owned()),
    };
    let ops = {
        let mut state = state();
        if state.tab(key).is_none() {
            return;
        }
        let tab = &mut state.profiles.get_mut(&key.pager).unwrap().tabs[key.index];
        tab.loaded = result.is_ok();
        if let Ok(view) = &result {
            tab.auth_required = view.auth_required;
        }
        if submitted
            && result
                .as_ref()
                .is_ok_and(|view| view.notice.as_ref().is_none_or(|notice| !notice.error))
        {
            tab.draft.clear();
        }
        state.draw(key, result)
    };
    apply(&ops);
}
