//! Native "Workshop" row and Settings pages injected into Android Phoenix's UI-op stream.
use crate::bridge::{self, Action};
use memchr::memmem;
use phoenix_ui_mobile::{
    ChildEdit, Node, Op, Prop, Props, ViewKind, decode, encode,
    motion::{self, Spring, Worklet},
    set_prop, templates,
};
use phoenix_wire::{DispatchEvent, Value, decode_dispatch, without_frames};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        LazyLock, Mutex, MutexGuard, OnceLock, PoisonError,
        mpsc::{self, Sender},
    },
    thread,
};

const FIRST_ID: i32 = 0x5000_0000;
const SLOT_END: i32 = 1 << 16;
const TITLE: &str = "Workshop";
const LOGOUT_ROW: &str = "settings.row.logout";
const ICON_PLUGIN: &str = "res://ic_mana_puzzle_piece_plus";

const PAGE_HEADER_SPACER: u32 = 0x4E1;
const PAGE_CONTENT: u32 = 0x4E4;
const PAGE_HEADER: u32 = 0x562;
const PAGE_BACK: u32 = 0x565;
const PAGE_TITLE: u32 = 0x56A;

const RADII: [Prop; 5] = [
    Prop::RADIUS,
    Prop::RADIUS_TOP_LEFT,
    Prop::RADIUS_TOP_RIGHT,
    Prop::RADIUS_BOTTOM_LEFT,
    Prop::RADIUS_BOTTOM_RIGHT,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    OpenMain,
    OpenPlugin(usize),
    TogglePluginsEnabled,
    TogglePluginLogging,
    TogglePlugin(usize),
    TogglePluginSetting(usize),
    Back,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageKind {
    Main,
    Plugin(usize),
}

enum Job {
    Press(Press),
    NavigateTo(usize),
}

struct Animate {
    worklet: &'static Worklet,
    other: Props,
    flipped: bool,
}

struct Tree {
    id: i32,
    kind: ViewKind,
    props: Props,
    kids: Vec<Self>,
    src: Option<u32>,
    press: Option<Press>,
    animate: Option<Animate>,
}

impl Tree {
    fn from_template(node: &Node) -> Self {
        Self {
            id: 0,
            kind: node.kind.clone(),
            props: node.props.clone(),
            kids: node.kids.iter().map(Self::from_template).collect(),
            src: node.src,
            press: None,
            animate: None,
        }
    }

    fn set(&mut self, key: Prop, value: Option<Value>) {
        set_prop(&mut self.props, key, value);
    }

    fn find(&mut self, src: u32) -> Option<&mut Self> {
        if self.src == Some(src) {
            return Some(self);
        }
        self.kids.iter_mut().find_map(|kid| kid.find(src))
    }

    fn flip(&mut self, press: Press, inside: bool) {
        let inside = inside || (self.press == Some(press) && self.animate.is_some());
        if inside && let Some(animate) = &mut self.animate {
            animate.flipped = true;
        }
        for kid in &mut self.kids {
            kid.flip(press, inside);
        }
    }

    fn ids(&self) -> Vec<i32> {
        let mut ids = vec![self.id];
        ids.extend(self.kids.iter().flat_map(Self::ids));
        ids
    }
}

fn same_shape(old: &Tree, new: &Tree) -> bool {
    old.kind == new.kind
        && old.press == new.press
        && match (&old.animate, &new.animate) {
            (None, None) => old
                .props
                .iter()
                .all(|(key, _)| new.props.iter().any(|(k, _)| k == key)),
            (Some(a), Some(b)) => std::ptr::eq(a.worklet, b.worklet),
            _ => false,
        }
        && old.kids.len() == new.kids.len()
        && old
            .kids
            .iter()
            .zip(&new.kids)
            .all(|(a, b)| same_shape(a, b))
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

struct SlotPool {
    next: i32,
    free: Vec<(i32, i32)>,
    owned: HashMap<i32, (i32, i32)>,
}

impl SlotPool {
    fn take(&mut self, node: i32, count: i32) -> (i32, bool) {
        let (first, reused) =
            if let Some(at) = self.free.iter().position(|&(_, size)| size == count) {
                (self.free.swap_remove(at).0, true)
            } else {
                self.next -= count;
                (self.next, false)
            };
        self.owned.insert(node, (first, count));
        (first, reused)
    }

    fn release(&mut self, node: i32) {
        if let Some(slot) = self.owned.remove(&node) {
            self.free.push(slot);
        }
    }
}

struct Entry {
    root: i32,
    ids: Vec<i32>,
}

struct Page {
    root: i32,
    ids: Vec<i32>,
    kind: PageKind,
    content: i32,
    sections: Vec<i32>,
    trees: Vec<Tree>,
}

struct Screen {
    list: i32,
    rust_rows: Option<Vec<i32>>,
    search: Option<i32>,
    navigator: Option<i32>,
    rust_pages: Option<Vec<i32>>,
    header: Option<Props>,
    entry: Option<Entry>,
    stack: Vec<Page>,
}

struct Settings {
    next_id: i32,
    slots: SlotPool,
    motion: Vec<i32>,
    navigators: HashSet<i32>,
    screen: Option<Screen>,
    handlers: HashMap<i32, Press>,
}

static SETTINGS: LazyLock<Mutex<Settings>> = LazyLock::new(|| {
    Mutex::new(Settings {
        next_id: FIRST_ID,
        slots: SlotPool {
            next: SLOT_END,
            free: Vec::new(),
            owned: HashMap::new(),
        },
        motion: Vec::new(),
        navigators: HashSet::new(),
        screen: None,
        handlers: HashMap::new(),
    })
});

static WORKER: OnceLock<Sender<Job>> = OnceLock::new();

fn settings() -> MutexGuard<'static, Settings> {
    SETTINGS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn start() {
    let (sender, receiver) = mpsc::channel::<Job>();
    if WORKER.set(sender).is_err() {
        return;
    }
    thread::Builder::new()
        .name("workshop-settings".into())
        .spawn(move || {
            for job in receiver {
                apply_action(&job);
                let ops = {
                    let mut state = settings();
                    let mut ops = state.run(job);
                    if !state.motion.is_empty() {
                        ops.push(Op::Motion {
                            words: std::mem::take(&mut state.motion),
                        });
                    }
                    ops
                };
                if !ops.is_empty() && !bridge::apply_ops(&encode(&ops)) {
                    crate::loader::log_error("settings: failed to apply UI update");
                }
            }
        })
        .ok();
    crate::loader::log_info("settings: Android Workshop Settings ready");
}

fn apply_action(job: &Job) {
    let Job::Press(press) = job else {
        return;
    };
    let config = crate::settings::config::get();
    let result = match *press {
        Press::TogglePluginsEnabled => crate::settings::config::set(0, !config.plugins_enabled),
        Press::TogglePluginLogging => crate::settings::config::set(1, !config.plugin_logging),
        Press::TogglePlugin(index) => {
            if let Some(plugin) = crate::plugins::list().get(index) {
                let on = config
                    .plugin_enabled
                    .get(&plugin.id)
                    .copied()
                    .unwrap_or(true);
                crate::settings::config::set(100 + index as u64, !on)
            } else {
                Ok(())
            }
        }
        Press::TogglePluginSetting(schema_index) => {
            if let Some(schema) = crate::plugin_events::schemas().get(schema_index) {
                let on = config
                    .plugin_settings
                    .get(&schema.plugin_id)
                    .and_then(|map| map.get(&schema.key))
                    .copied()
                    .unwrap_or(schema.default);
                crate::settings::config::set(1000 + schema_index as u64, !on)
            } else {
                Ok(())
            }
        }
        Press::OpenMain | Press::OpenPlugin(_) | Press::Back => Ok(()),
    };
    if let Err(error) = result {
        crate::loader::log_error(&format!("settings: save failed: {error:#}"));
    }
}

fn rewrite_image_uris(ops: &mut [Op]) -> bool {
    let mut changed = false;
    for op in ops {
        let props = match op {
            Op::Create { props, .. } | Op::Update { props, .. } => props,
            _ => continue,
        };
        for (key, value) in props.iter_mut() {
            if *key == Prop::URI
                && let Value::Str(url) = value
                && url.contains("workshop_global_")
                && let Some(replacement) = crate::plugin_events::image(url)
            {
                crate::loader::log_info(&format!("badge image: -> {replacement}"));
                *url = replacement;
                changed = true;
            }
        }
    }
    changed
}

pub fn rewrite_ops(batch: &[u8]) -> Action {
    let has_badge = memmem::find(batch, b"workshop_global_").is_some();
    let relevant = has_badge
        || settings().screen.is_some()
        || memmem::find(batch, LOGOUT_ROW.as_bytes()).is_some()
        || memmem::find(batch, ViewKind::Navigator.as_str().as_bytes()).is_some();
    if !relevant {
        return Action::Pass;
    }
    let Ok(mut ops) = decode(batch) else {
        return Action::Pass;
    };
    let mut changed = false;
    if has_badge {
        changed |= rewrite_image_uris(&mut ops);
    }
    if let Some(rewritten) = settings().rewrite(ops.clone()) {
        ops = rewritten;
        changed = true;
    }
    if changed {
        Action::Replace(encode(&ops))
    } else {
        Action::Pass
    }
}

pub fn filter_dispatch(frame: &[u8]) -> Action {
    let Ok(items) = decode_dispatch(frame) else {
        return Action::Pass;
    };
    let mut taken = Vec::new();
    let mut jobs = Vec::new();
    {
        let state = settings();
        let Some(screen) = &state.screen else {
            return Action::Pass;
        };
        for item in &items {
            let DispatchEvent::View {
                node,
                event,
                payload,
            } = &item.event
            else {
                continue;
            };
            let job = if *event == Prop::NAVIGATE.key()
                && !screen.stack.is_empty()
                && Some(*node) == screen.navigator
            {
                let index = payload
                    .field(Prop::INDEX.key())
                    .and_then(Value::as_i32)
                    .and_then(|i| usize::try_from(i).ok());
                Some(Job::NavigateTo(
                    index.unwrap_or_else(|| state.page_index().saturating_sub(1)),
                ))
            } else if let Some(press) = state.handlers.get(node) {
                (*event == Prop::PRESS.key()).then_some(Job::Press(*press))
            } else {
                continue;
            };
            taken.push(item.offset);
            jobs.extend(job);
        }
    }
    if let Some(worker) = WORKER.get() {
        for job in jobs {
            let _ = worker.send(job);
        }
    }
    match (taken.len(), frame.first()) {
        (0, _) => Action::Pass,
        (count, _) if count == items.len() => Action::Drop,
        (_, Some(4)) => Action::Replace(without_frames(frame, &taken)),
        _ => Action::Drop,
    }
}

fn section(title: &str, rows: Vec<Tree>) -> Tree {
    let layouts = templates();
    let mut section = Tree::from_template(&layouts.section);
    let mut group = Tree::from_template(&layouts.group);
    group.kids = rows
        .into_iter()
        .enumerate()
        .flat_map(|(index, row)| {
            let divider = (index > 0).then(|| Tree::from_template(&layouts.divider));
            divider.into_iter().chain([row])
        })
        .collect();
    if !title.is_empty() {
        let mut header = Tree::from_template(&layouts.header);
        header.set(Prop::TEXT, Some(text(title)));
        section.kids.push(header);
    }
    section.kids.push(group);
    section
}

fn button_row(title: &str, icon: &str, press: Option<Press>, chevron: bool) -> Tree {
    let mut root = Tree::from_template(&templates().button_row);
    root.props.retain(|(key, _)| !RADII.contains(key));
    root.set(Prop::ACCESSIBILITY_LABEL, Some(text(title)));
    root.set(
        Prop::ACCESSIBILITY_ID,
        Some(text(&format!("workshop-{title}"))),
    );
    if let Some(row) = root.kids.first_mut() {
        if let Some(icon_node) = row.kids.get_mut(0) {
            icon_node.set(Prop::URI, Some(text(icon)));
        }
        if let Some(label) = row.kids.get_mut(1) {
            label.set(Prop::TEXT, Some(text(title)));
        }
        if !chevron {
            row.kids.truncate(2);
        }
    }
    if press.is_none() {
        root.set(Prop::ON, None);
        root.set(Prop::ROLE, None);
    }
    root.press = press;
    root
}

fn value_row(label: &str, value: &str) -> Tree {
    let mut root = Tree::from_template(&templates().value_row);
    root.props.retain(|(key, _)| !RADII.contains(key));
    root.set(Prop::ON, None);
    root.set(Prop::ROLE, None);
    root.set(
        Prop::ACCESSIBILITY_LABEL,
        Some(text(&format!("{label}, {value}"))),
    );
    if let Some(row) = root.kids.first_mut() {
        if let Some(label_node) = row.kids.get_mut(0) {
            label_node.set(Prop::TEXT, Some(text(label)));
        }
        if let Some(value_node) = row
            .kids
            .get_mut(1)
            .and_then(|wrap| wrap.kids.get_mut(0))
            .and_then(|inner| inner.kids.get_mut(0))
        {
            value_node.set(Prop::TEXT, Some(text(value)));
        }
        row.kids.truncate(2);
    }
    root
}

fn animate(node: &mut Tree, worklet: &'static Worklet, off: &Props, on: bool) {
    let other = if on {
        off.clone()
    } else {
        std::mem::replace(&mut node.props, off.clone())
    };
    node.animate = Some(Animate {
        worklet,
        other,
        flipped: false,
    });
}

fn switch_row(
    icon: Option<&str>,
    title: &str,
    subtitle: Option<&str>,
    on: bool,
    press: Press,
    toggle: Press,
) -> Tree {
    let layouts = templates();
    let mut root = Tree::from_template(&layouts.switch_row);
    root.props.retain(|(key, _)| !RADII.contains(key));
    let label = subtitle.map_or_else(
        || title.to_owned(),
        |subtitle| format!("{title}, {subtitle}"),
    );
    root.set(Prop::ACCESSIBILITY_LABEL, Some(text(&label)));
    root.set(Prop::ACCESSIBILITY_CHECKED, Some(Value::Bool(on)));
    root.set(
        Prop::ACCESSIBILITY_ID,
        Some(text(&format!("workshop-{title}"))),
    );
    root.press = Some(press);
    let Some(row) = root.kids.first_mut() else {
        return root;
    };
    if let Some(icon_node) = row.kids.get_mut(0) {
        icon_node.set(Prop::URI, icon.map(text));
    }
    if let Some(column) = row.kids.get_mut(1) {
        if let Some(title_node) = column.kids.get_mut(0) {
            title_node.set(Prop::TEXT, Some(text(title)));
        }
        match subtitle {
            Some(subtitle) => {
                if let Some(subtitle_node) = column.kids.get_mut(1) {
                    subtitle_node.set(Prop::TEXT, Some(text(subtitle)));
                }
            }
            None => column.kids.truncate(1),
        }
    }
    if let Some(track) = row.kids.get_mut(2).and_then(|wrap| wrap.kids.get_mut(0)) {
        track.press = Some(toggle);
        animate(track, &layouts.track_worklet, &layouts.track_off, on);
        if let Some(knob) = track.kids.get_mut(0) {
            animate(knob, &layouts.knob_worklet, &layouts.knob_off, on);
        }
    }
    if icon.is_none() {
        row.kids.remove(0);
    }
    root
}

fn main_sections() -> Vec<Tree> {
    let config = crate::settings::config::get();
    let plugins = crate::plugins::list();
    let plugin_rows = plugins
        .iter()
        .enumerate()
        .map(|(index, plugin)| {
            let on = config
                .plugin_enabled
                .get(&plugin.id)
                .copied()
                .unwrap_or(true);
            switch_row(
                Some(ICON_PLUGIN),
                &plugin.name,
                Some(&plugin.description),
                on,
                Press::OpenPlugin(index),
                Press::TogglePlugin(index),
            )
        })
        .collect::<Vec<_>>();
    let enabled_count = plugins
        .iter()
        .filter(|plugin| crate::plugins::enabled(plugin, &config))
        .count();

    vec![
        section("Plugins", plugin_rows),
        section(
            "General",
            vec![
                switch_row(
                    None,
                    "Enable Plugins",
                    Some("Run bundled WebAssembly plugins inside Workshop Client"),
                    config.plugins_enabled,
                    Press::TogglePluginsEnabled,
                    Press::TogglePluginsEnabled,
                ),
                switch_row(
                    None,
                    "Plugin Logging",
                    Some("Write plugin diagnostics to Android logcat"),
                    config.plugin_logging,
                    Press::TogglePluginLogging,
                    Press::TogglePluginLogging,
                ),
            ],
        ),
        section(
            "About",
            vec![
                value_row("Client", "Workshop Client"),
                value_row("Runtime", "wasmi (WASM)"),
                value_row("Enabled", &format!("{enabled_count} of {}", plugins.len())),
            ],
        ),
    ]
}

fn plugin_sections(index: usize) -> (String, Vec<Tree>) {
    let config = crate::settings::config::get();
    let Some(plugin) = crate::plugins::list().get(index) else {
        return ("Plugin".to_owned(), Vec::new());
    };
    let on = config
        .plugin_enabled
        .get(&plugin.id)
        .copied()
        .unwrap_or(true);
    let mut rows = vec![switch_row(
        None,
        "Enabled",
        Some(&plugin.description),
        on,
        Press::TogglePlugin(index),
        Press::TogglePlugin(index),
    )];

    for (schema_index, schema) in crate::plugin_events::schemas().iter().enumerate() {
        if schema.plugin_id != plugin.id {
            continue;
        }
        let checked = config
            .plugin_settings
            .get(&schema.plugin_id)
            .and_then(|map| map.get(&schema.key))
            .copied()
            .unwrap_or(schema.default);
        rows.push(switch_row(
            None,
            &schema.title,
            Some(&schema.description),
            checked,
            Press::TogglePluginSetting(schema_index),
            Press::TogglePluginSetting(schema_index),
        ));
    }

    let active_ver = plugin.active_version();
    let sections = vec![
        section("Settings", rows),
        section(
            "About",
            vec![
                value_row("Plugin ID", &plugin.id),
                value_row("Version", &format!("v{active_ver}")),
            ],
        ),
    ];
    (plugin.name.clone(), sections)
}

impl Settings {
    fn page_index(&self) -> usize {
        self.screen.as_ref().map_or(0, |screen| {
            (screen.rust_pages.as_ref().map_or(0, Vec::len) + screen.stack.len()).saturating_sub(1)
        })
    }

    fn build(&mut self, tree: &mut Tree, inherited: Option<Press>, ops: &mut Vec<Op>) -> i32 {
        let press = tree.press.or(inherited);
        let kids = tree
            .kids
            .iter_mut()
            .map(|kid| self.build(kid, press, ops))
            .collect::<Vec<i32>>();
        tree.id = self.next_id;
        self.next_id += 1;
        if let Some(press) = press {
            self.handlers.insert(tree.id, press);
        }
        let mut props = tree.props.clone();
        let motion = tree.animate.as_ref().map(|animate| {
            let (first, reused) = self.slots.take(tree.id, animate.worklet.slot_count());
            let bound = animate.worklet.bind(first);
            props.push(bound.prop());
            let start = if animate.flipped {
                &animate.other
            } else {
                &tree.props
            };
            let mut commands = bound.rest(start);
            if reused {
                commands.extend(bound.pin(start, Spring::SWITCH));
            }
            if animate.flipped {
                commands.extend(bound.spring(start, &tree.props, Spring::SWITCH));
            }
            commands
        });
        ops.push(Op::Create {
            id: tree.id,
            kind: tree.kind.clone(),
            props,
        });
        if let Some(commands) = motion {
            self.motion.extend(motion::words(&commands));
        }
        if !kids.is_empty() {
            ops.push(Op::Children {
                id: tree.id,
                ids: kids,
            });
        }
        tree.id
    }

    fn forget(&mut self, ids: &[i32]) {
        for id in ids {
            self.handlers.remove(id);
            self.slots.release(*id);
        }
    }

    fn navigator_ops(&self) -> Vec<Op> {
        let Some(screen) = &self.screen else {
            return Vec::new();
        };
        let Some(navigator) = screen.navigator else {
            return Vec::new();
        };
        let mut ids = screen.rust_pages.clone().unwrap_or_default();
        ids.extend(screen.stack.iter().map(|page| page.root));
        vec![
            Op::Children { id: navigator, ids },
            Op::Update {
                id: navigator,
                props: vec![(
                    Prop::INDEX,
                    Value::I32(i32::try_from(self.page_index()).unwrap_or(i32::MAX)),
                )],
            },
        ]
    }

    fn entry_ops(&mut self) -> (Entry, Vec<Op>) {
        let row = button_row(TITLE, ICON_PLUGIN, Some(Press::OpenMain), true);
        let mut section = section("", vec![row]);
        let mut ops = Vec::new();
        let root = self.build(&mut section, None, &mut ops);
        (
            Entry {
                root,
                ids: section.ids(),
            },
            ops,
        )
    }

    fn rewrite(&mut self, ops: Vec<Op>) -> Option<Vec<Op>> {
        let mut creates = HashMap::new();
        let mut parents = HashMap::new();
        for op in &ops {
            match op {
                Op::Create { id, kind, props } => {
                    if *kind == ViewKind::Navigator {
                        self.navigators.insert(*id);
                    }
                    creates.insert(*id, (kind, props));
                }
                Op::Children { id, ids } => {
                    for kid in ids {
                        parents.insert(*kid, *id);
                    }
                }
                _ => {}
            }
        }
        self.find_screen(&creates, &parents);
        self.screen.as_ref()?;
        let stacks = creates
            .iter()
            .filter(|(_, (kind, _))| **kind == ViewKind::Stack)
            .map(|(id, _)| *id)
            .collect::<HashSet<i32>>();
        drop(creates);

        let mut changed = false;
        let mut out = Vec::with_capacity(ops.len());
        let mut rest = ops.into_iter();
        while let Some(op) = rest.next() {
            let screen = self.screen.as_ref().expect("checked above");
            let (list, navigator) = (screen.list, screen.navigator);
            match op {
                Op::Children { id, ids } if id == list => {
                    let search = ids.first().copied().filter(|first| stacks.contains(first));
                    self.list_changed(ids, search, &mut out);
                    changed = true;
                }
                Op::ChildEdits { id, edits } if id == list && screen.rust_rows.is_some() => {
                    let ids = apply_edits(screen.rust_rows.as_deref().unwrap_or_default(), &edits);
                    let search = screen.search;
                    self.list_changed(ids, search, &mut out);
                    changed = true;
                }
                Op::Children { id, ids } if Some(id) == navigator => {
                    let original = Op::Children {
                        id,
                        ids: ids.clone(),
                    };
                    changed |= self.navigator_changed(original, ids, &mut out);
                }
                Op::ChildEdits { id, edits }
                    if Some(id) == navigator && screen.rust_pages.is_some() =>
                {
                    let ids = apply_edits(screen.rust_pages.as_deref().unwrap_or_default(), &edits);
                    changed |= self.navigator_changed(Op::ChildEdits { id, edits }, ids, &mut out);
                }
                Op::Delete { mut ids }
                    if ids.contains(&list)
                        || navigator.is_some_and(|navigator| ids.contains(&navigator)) =>
                {
                    let screen = self.screen.take().expect("checked above");
                    let ours = screen
                        .entry
                        .into_iter()
                        .flat_map(|entry| entry.ids)
                        .chain(screen.stack.into_iter().flat_map(|page| page.ids))
                        .collect::<Vec<i32>>();
                    self.forget(&ours);
                    ids.extend(ours);
                    out.push(Op::Delete { ids });
                    out.extend(rest.by_ref());
                    changed = true;
                }
                other => out.push(other),
            }
        }
        changed.then_some(out)
    }

    fn find_screen(
        &mut self,
        creates: &HashMap<i32, (&ViewKind, &Props)>,
        parents: &HashMap<i32, i32>,
    ) {
        for (id, (_, props)) in creates {
            let is_logout = props.iter().any(|(key, value)| {
                *key == Prop::ACCESSIBILITY_ID
                    && matches!(value, Value::Str(found) if found == LOGOUT_ROW)
            });
            if !is_logout {
                continue;
            }
            let Some(list) = parents
                .get(id)
                .and_then(|row| parents.get(row))
                .and_then(|group| parents.get(group))
                .copied()
            else {
                continue;
            };
            if self
                .screen
                .as_ref()
                .is_some_and(|screen| screen.list == list)
            {
                continue;
            }
            let presented = |node: &i32| {
                creates.get(node).is_some_and(|(_, props)| {
                    props
                        .iter()
                        .any(|(key, _)| *key == Prop::PRESENTATION || *key == Prop::UIKIT_PUSH)
                })
            };
            let mut navigator = None;
            let mut cursor = Some(list);
            while let Some(node) = cursor {
                if self.navigators.contains(&node) {
                    navigator = Some(node);
                    break;
                }
                if presented(&node) {
                    navigator = parents.get(&node).copied();
                    break;
                }
                cursor = parents.get(&node).copied();
            }
            let header = creates
                .values()
                .find(|(_, props)| props.iter().any(|(key, _)| *key == Prop::STACK_HEADER))
                .map(|(_, props)| (*props).clone());
            self.screen = Some(Screen {
                list,
                rust_rows: None,
                search: None,
                navigator,
                rust_pages: None,
                header,
                entry: None,
                stack: Vec::new(),
            });
            crate::loader::log_info("settings: detected Discord Settings screen");
        }
    }

    fn list_changed(&mut self, ids: Vec<i32>, search: Option<i32>, out: &mut Vec<Op>) {
        if self
            .screen
            .as_ref()
            .is_some_and(|screen| screen.entry.is_none())
        {
            let (entry, ops) = self.entry_ops();
            out.extend(ops);
            if let Some(screen) = &mut self.screen {
                screen.entry = Some(entry);
            }
        }
        let Some(screen) = &mut self.screen else {
            return;
        };
        if screen.search.is_none() {
            screen.search = search;
        }
        let at = usize::from(screen.search.is_some() && ids.first() == screen.search.as_ref());
        let mut with_entry = ids.clone();
        if let Some(entry) = &screen.entry {
            with_entry.insert(at, entry.root);
        }
        screen.rust_rows = Some(ids);
        out.push(Op::Children {
            id: screen.list,
            ids: with_entry,
        });
    }

    fn navigator_changed(&mut self, original: Op, ids: Vec<i32>, out: &mut Vec<Op>) -> bool {
        let Some(screen) = &mut self.screen else {
            out.push(original);
            return false;
        };
        let (Some(navigator), false) = (screen.navigator, screen.stack.is_empty()) else {
            screen.rust_pages = Some(ids);
            out.push(original);
            return false;
        };
        let mut all = ids.clone();
        all.extend(screen.stack.iter().map(|page| page.root));
        screen.rust_pages = Some(ids);
        out.push(Op::Children {
            id: navigator,
            ids: all,
        });
        true
    }

    fn render(&self, kind: PageKind) -> (String, Vec<Tree>) {
        match kind {
            PageKind::Main => (TITLE.to_owned(), main_sections()),
            PageKind::Plugin(index) => plugin_sections(index),
        }
    }

    fn run(&mut self, job: Job) -> Vec<Op> {
        match job {
            Job::Press(Press::OpenMain) => self.open_page(PageKind::Main),
            Job::Press(Press::OpenPlugin(index)) => self.open_page(PageKind::Plugin(index)),
            Job::Press(
                press @ (Press::TogglePluginsEnabled
                | Press::TogglePluginLogging
                | Press::TogglePlugin(_)
                | Press::TogglePluginSetting(_)),
            ) => self.rerender_all(Some(press)),
            Job::Press(Press::Back) => self.close_top(),
            Job::NavigateTo(index) => {
                let mut ops = Vec::new();
                while self
                    .screen
                    .as_ref()
                    .is_some_and(|screen| !screen.stack.is_empty())
                    && self.page_index() > index
                {
                    ops.extend(self.close_top());
                }
                ops
            }
        }
    }

    fn build_sections(&mut self, sections: &mut [Tree], ops: &mut Vec<Op>) -> (Vec<i32>, Vec<i32>) {
        let roots = sections
            .iter_mut()
            .map(|section| self.build(section, None, ops))
            .collect();
        let ids = sections.iter().flat_map(Tree::ids).collect();
        (roots, ids)
    }

    fn rerender_all(&mut self, flipped: Option<Press>) -> Vec<Op> {
        let kinds = self.screen.as_ref().map_or_default(|screen| {
            screen
                .stack
                .iter()
                .map(|page| page.kind)
                .collect::<Vec<_>>()
        });
        let mut ops = Vec::new();
        for (position, kind) in kinds.into_iter().enumerate() {
            let (_, mut sections) = self.render(kind);
            let old = self
                .screen
                .as_mut()
                .and_then(|screen| screen.stack.get_mut(position))
                .map_or_default(|page| std::mem::take(&mut page.trees));
            if old.len() == sections.len()
                && old.iter().zip(&sections).all(|(a, b)| same_shape(a, b))
            {
                for (old, new) in old.iter().zip(&mut sections) {
                    self.patch(old, new, &mut ops);
                }
                if let Some(page) = self
                    .screen
                    .as_mut()
                    .and_then(|screen| screen.stack.get_mut(position))
                {
                    page.trees = sections;
                }
                continue;
            }
            if let Some(press) = flipped {
                for section in &mut sections {
                    section.flip(press, false);
                }
            }
            let (roots, ids) = self.build_sections(&mut sections, &mut ops);
            let Some(page) = self
                .screen
                .as_mut()
                .and_then(|screen| screen.stack.get_mut(position))
            else {
                continue;
            };
            page.trees = sections;
            let old = std::mem::replace(&mut page.sections, ids.clone());
            page.ids.retain(|id| !old.contains(id));
            page.ids.extend(ids);
            ops.push(Op::Children {
                id: page.content,
                ids: roots,
            });
            ops.push(Op::Delete { ids: old.clone() });
            self.forget(&old);
        }
        ops
    }

    fn patch(&mut self, old: &Tree, new: &mut Tree, ops: &mut Vec<Op>) {
        new.id = old.id;
        if let Some(animate) = &new.animate {
            if old.props != new.props
                && let Some(&(first, _)) = self.slots.owned.get(&old.id)
            {
                let commands =
                    animate
                        .worklet
                        .bind(first)
                        .spring(&old.props, &new.props, Spring::SWITCH);
                self.motion.extend(motion::words(&commands));
            }
        } else {
            let changed = new
                .props
                .iter()
                .filter(|(key, value)| !old.props.iter().any(|(k, v)| k == key && v == value))
                .cloned()
                .collect::<Props>();
            if !changed.is_empty() {
                ops.push(Op::Update {
                    id: old.id,
                    props: changed,
                });
            }
        }
        for (old, new) in old.kids.iter().zip(&mut new.kids) {
            self.patch(old, new, ops);
        }
    }

    fn open_page(&mut self, kind: PageKind) -> Vec<Op> {
        let Some(screen) = &self.screen else {
            return Vec::new();
        };
        if screen.rust_pages.is_none() {
            return Vec::new();
        }
        let header = screen.header.clone();
        let (title, sections) = self.render(kind);
        let title = title.as_str();

        let mut page = Tree::from_template(&templates().page);
        page.set(Prop::PANE_TITLE, Some(text(title)));
        if let Some(title_node) = page.find(PAGE_TITLE) {
            title_node.set(Prop::TEXT, Some(text(title)));
        }
        if let Some(header) = header {
            let value = |key: Prop| {
                header
                    .iter()
                    .find(|(existing, _)| *existing == key)
                    .map(|(_, value)| value.clone())
            };
            let height = value(Prop::HEIGHT);
            if let Some(node) = page.find(PAGE_HEADER) {
                for key in [Prop::PADDING, Prop::HEIGHT] {
                    if let Some(found) = value(key) {
                        node.set(key, Some(found));
                    }
                }
            }
            if let (Some(node), Some(height)) = (page.find(PAGE_HEADER_SPACER), height) {
                node.set(Prop::HEIGHT, Some(height));
            }
        }
        if let Some(back) = page.find(PAGE_BACK) {
            back.set(Prop::ACCESSIBILITY_LABEL, Some(text("Back")));
            back.press = Some(Press::Back);
        }
        if let Some(content) = page.find(PAGE_CONTENT) {
            content.kids = sections;
        }

        let mut ops = Vec::new();
        let root = self.build(&mut page, None, &mut ops);
        let ids = page.ids();
        let Some(content) = page.find(PAGE_CONTENT) else {
            return Vec::new();
        };
        let sections = content.kids.iter().flat_map(Tree::ids).collect();
        let trees = std::mem::take(&mut content.kids);
        let content = content.id;
        if let Some(screen) = &mut self.screen {
            screen.stack.push(Page {
                root,
                ids,
                kind,
                content,
                sections,
                trees,
            });
        }
        ops.extend(self.navigator_ops());
        ops
    }

    fn close_top(&mut self) -> Vec<Op> {
        let Some(page) = self.screen.as_mut().and_then(|screen| screen.stack.pop()) else {
            return Vec::new();
        };
        self.forget(&page.ids);
        let mut ops = self.navigator_ops();
        ops.push(Op::Delete { ids: page.ids });
        ops
    }
}

fn apply_edits(old: &[i32], edits: &[ChildEdit]) -> Vec<i32> {
    let mut out = Vec::new();
    let mut cursor = 0;
    for edit in edits {
        let keep = usize::try_from(edit.keep).unwrap_or(0);
        let del = usize::try_from(edit.del).unwrap_or(0);
        out.extend(old.iter().skip(cursor).take(keep));
        cursor += keep + del;
        out.extend(&edit.ins);
    }
    out.extend(old.iter().skip(cursor));
    out
}
