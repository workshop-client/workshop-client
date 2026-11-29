//! Narrow bindings to the native GPUI widgets resolved by phoenix-sigs.
use phoenix_hook::image::Image;
use phoenix_sigs::desktop::{self, Gpui, GpuiLayout};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

#[repr(C, align(16))]
pub struct Buffer<const N: usize>([u8; N]);
impl<const N: usize> Buffer<N> {
    pub fn new() -> Self {
        Self([0; N])
    }
    pub fn put<T>(&mut self, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= N);
        unsafe {
            self.0
                .as_mut_ptr()
                .add(offset)
                .cast::<T>()
                .write_unaligned(value);
        }
    }
}
pub type Div = Buffer<256>;
pub type Any = Buffer<32>;
type Switch = Buffer<2048>;
type Button = Buffer<2048>;
type SearchBar = Buffer<0xe8>;
type Entity = Buffer<32>;

#[repr(C, align(8))]
struct Select([u8; 0x458]);
impl Select {
    fn new() -> Self {
        Self([0; 0x458])
    }
    fn put<T>(&mut self, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= 0x458);
        unsafe {
            self.0
                .as_mut_ptr()
                .add(offset)
                .cast::<T>()
                .write_unaligned(value);
        }
    }
}

#[repr(C)]
struct StrSlice {
    ptr: *const u8,
    len: usize,
}

#[repr(C, align(8))]
struct ElementId {
    tag: u8,
    _pad: [u8; 7],
    name: Text,
    _extra: [u8; 8],
}

#[repr(C, align(8))]
struct SelectOption([u8; 0x138]);

const _: () = assert!(size_of::<ElementId>() == 0x28);
const _: () = assert!(size_of::<Select>() == 0x458);
const _: () = assert!(size_of::<SelectOption>() == 0x138);

#[repr(C)]
struct EventListener {
    type_id: [u8; 16],
    cb_data: *mut c_void,
    cb_vtable: *const SubscribeCallback,
}

#[repr(C)]
struct Subscription {
    a: usize,
    b: usize,
}

struct NativeExtras {
    app_notify: usize,
    shared_string_as_str: usize,
    shared_string_drop: usize,
    div_child_any: usize,
    select_new: usize,
    select_option_new: usize,
    select_into_any: usize,
    select_vtable: usize,
    search_bar_new: usize,
    search_bar_id: usize,
    search_bar_placeholder: usize,
    div_child_searchbar: usize,
    field_state_new: usize,
    field_state_read: usize,
    field_state_value: usize,
    subscribe_internal: usize,
    subscription_detach: usize,
    field_event_type_id: [u8; 16],
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum BtnVariant {
    Primary = 0,
    Secondary = 1,
    Critical = 3,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum BtnSize {
    Small = 1,
}

static INTERN: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);

pub fn intern(s: &str) -> &'static str {
    let mut set = INTERN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&existing) = set.get(s) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

#[repr(C)]
pub struct Text {
    tag: usize,
    pointer: *const u8,
    length: usize,
}
impl Text {
    pub fn new(text: &str) -> Self {
        let s = intern(text);
        Self {
            tag: 24,
            pointer: s.as_ptr(),
            length: s.len(),
        }
    }
}

struct Widgets {
    functions: Gpui,
    layout: GpuiLayout,
    extras: NativeExtras,
}
static WIDGETS: OnceLock<Widgets> = OnceLock::new();
static SETTINGS_ENTITY: AtomicU64 = AtomicU64::new(0);
static SEARCH_ENTITY: Mutex<Option<Entity>> = Mutex::new(None);

pub fn locate(image: &Image<'static>, section_func: usize) -> anyhow::Result<()> {
    let functions = desktop::gpui(image).map_err(anyhow::Error::msg)?;
    let layout = desktop::gpui_layouts(image, &functions).map_err(anyhow::Error::msg)?;
    let base = section_func
        .checked_sub(0x0957_f6f0)
        .ok_or_else(|| anyhow::anyhow!("unexpected settings section address"))?;
    if image.read(base + 0x0291_c327, 15) != Some(b"account-loading")
        || image.read(base + 0x0291_c56d, 20) != Some(b"user-settings-search")
    {
        anyhow::bail!("native search/select anchor mismatch for this Phoenix build");
    }
    let type_id_slice = image
        .read(base + 0x0270_6d00, 16)
        .ok_or_else(|| anyhow::anyhow!("field event TypeId unmapped"))?;
    let mut field_event_type_id = [0u8; 16];
    field_event_type_id.copy_from_slice(type_id_slice);
    let extras = NativeExtras {
        app_notify: base + 0x153e_7cc0,
        shared_string_as_str: base + 0x095a_f0b0,
        shared_string_drop: base + 0x0945_29b4,
        div_child_any: base + 0x1520_2780,
        select_new: base + 0x132d_786a,
        select_option_new: base + 0x135b_b200,
        select_into_any: base + 0x13da_7850,
        select_vtable: base + 0x1936_aee8,
        search_bar_new: base + 0x1398_9df0,
        search_bar_id: base + 0x093c_e52b,
        search_bar_placeholder: base + 0x093c_e4b9,
        div_child_searchbar: base + 0x094c_ec21,
        field_state_new: base + 0x094a_9b79,
        field_state_read: base + 0x095b_3bc4,
        field_state_value: base + 0x1444_5580,
        subscribe_internal: base + 0x153d_df40,
        subscription_detach: base + 0x153a_33b0,
        field_event_type_id,
    };
    WIDGETS
        .set(Widgets {
            functions,
            layout,
            extras,
        })
        .map_err(|_| anyhow::anyhow!("widgets already initialized"))
}
fn w() -> &'static Widgets {
    WIDGETS
        .get()
        .expect("native widgets initialized before hooks")
}
macro_rules! function {
    ($field:ident,$ty:ty) => {
        unsafe { std::mem::transmute::<usize, $ty>(w().functions.$field) }
    };
}
macro_rules! extra_fn {
    ($field:ident,$ty:ty) => {
        unsafe { std::mem::transmute::<usize, $ty>(w().extras.$field) }
    };
}

/// Record the active SettingsModal `EntityId` from its `Context<SettingsModal>`
/// so callbacks (buttons, dropdowns, search bar edits) can trigger instant re-renders.
pub fn set_settings_entity(cx: *mut c_void) {
    if cx.is_null() {
        return;
    }
    unsafe {
        let idx = cx.cast::<u8>().add(8).cast::<u32>().read_unaligned();
        let generation = cx.cast::<u8>().add(12).cast::<u32>().read_unaligned();
        let packed = u64::from(idx) | (u64::from(generation) << 32);
        SETTINGS_ENTITY.store(packed, Ordering::Release);
    }
}

fn notify_settings(app: *mut c_void) {
    if app.is_null() {
        return;
    }
    let packed = SETTINGS_ENTITY.load(Ordering::Acquire);
    if packed == 0 {
        return;
    }
    let idx = packed as u32;
    let generation = (packed >> 32) as u32;
    extra_fn!(app_notify, extern "C" fn(*mut c_void, u32, u32))(app, idx, generation);
}

unsafe extern "C" fn drop_noop(_: *mut c_void) {}

fn new_flex(column: bool, gap_px: f32) -> Div {
    let mut div = Div::new();
    function!(div_new, extern "C" fn(*mut Div, *const c_void) -> *mut Div)(
        &mut div,
        w().functions.caller_loc as *const _,
    );
    let mut out = Div::new();
    function!(div_flex, extern "C" fn(*mut Div, *mut Div) -> *mut Div)(&mut out, &mut div);
    div = out;
    if column {
        let mut col = Div::new();
        function!(div_flex_col, extern "C" fn(*mut Div, *mut Div) -> *mut Div)(&mut col, &mut div);
        div = col;
    }
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    for offset in w().layout.style.gap {
        unsafe {
            style
                .add(offset)
                .cast::<u64>()
                .write_unaligned(u64::from(gap_px.to_bits()) << 32);
        }
    }
    div
}

pub fn stack() -> Div {
    new_flex(true, 16.0)
}

pub fn stack_gap(gap_px: f32) -> Div {
    new_flex(true, gap_px)
}

pub fn row(gap_px: f32) -> Div {
    row_styled(gap_px, true, false)
}

pub fn row_auto(gap_px: f32) -> Div {
    row_styled(gap_px, false, false)
}

pub fn row_between(gap_px: f32) -> Div {
    row_styled(gap_px, true, true)
}

fn row_styled(gap_px: f32, full_width: bool, space_between: bool) -> Div {
    const ALIGN_CENTER: u8 = 4;
    const JUSTIFY_SPACE_BETWEEN: u8 = 6;
    let mut div = new_flex(false, gap_px);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    let offsets = &w().layout.style;
    unsafe {
        style.add(offsets.align_items).write_unaligned(ALIGN_CENTER);
        if space_between {
            style
                .add(offsets.justify_content)
                .write_unaligned(JUSTIFY_SPACE_BETWEEN);
        }
        if full_width {
            style
                .add(offsets.size[0])
                .cast::<u64>()
                .write_unaligned(0x3f80_0000_0000_0002);
        }
    }
    div
}

pub fn text(title: &str, description: &str) -> Div {
    let mut div = Div::new();
    function!(
        text_block,
        extern "C" fn(*mut Div, *const Text, *const Text) -> *mut Div
    )(&mut div, &Text::new(title), &Text::new(description));
    div
}

pub fn push(mut parent: Div, mut child: Div) -> Div {
    let mut out = Div::new();
    function!(
        div_child_div,
        extern "C" fn(*mut Div, *mut Div, *mut Div) -> *mut Div
    )(&mut out, &mut parent, &mut child);
    out
}

pub unsafe fn finish(mut div: Div, out: *mut Any) {
    function!(div_into_any, extern "C" fn(*mut Any, *mut Div) -> *mut Any)(out, &mut div);
}

#[repr(C)]
struct SwitchCallback {
    drop: usize,
    size: usize,
    align: usize,
    once: unsafe fn(*const u64, u8, *mut c_void, *mut c_void),
    mutable: unsafe fn(*const u64, u8, *mut c_void, *mut c_void),
    call: unsafe fn(*const u64, u8, *mut c_void, *mut c_void),
    extra: usize,
}
static SWITCH_CALLBACK: SwitchCallback = SwitchCallback {
    drop: 0,
    size: 8,
    align: 8,
    once: switch_changed,
    mutable: switch_changed,
    call: switch_changed,
    extra: 0,
};
unsafe fn switch_changed(data: *const u64, on: u8, _window: *mut c_void, app: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        if let Err(error) = super::config::set(unsafe { *data }, on != 0) {
            eprintln!("[workshop] saving settings failed: {error:#}");
        }
        notify_settings(app);
    });
}

#[repr(C)]
struct ButtonCallback {
    drop: unsafe extern "C" fn(*mut c_void),
    size: usize,
    align: usize,
    once: unsafe extern "C" fn(*const u64, *const c_void, *mut c_void, *mut c_void),
    mutable: unsafe extern "C" fn(*const u64, *const c_void, *mut c_void, *mut c_void),
    call: unsafe extern "C" fn(*const u64, *const c_void, *mut c_void, *mut c_void),
    extra: usize,
}
static BUTTON_CALLBACK: ButtonCallback = ButtonCallback {
    drop: drop_noop,
    size: 8,
    align: 8,
    once: button_clicked,
    mutable: button_clicked,
    call: button_clicked,
    extra: 0,
};
unsafe extern "C" fn button_clicked(
    data: *const u64,
    _event: *const c_void,
    _window: *mut c_void,
    app: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        super::desktop::on_button(unsafe { *data });
        notify_settings(app);
    });
}

#[repr(C)]
struct SelectCallback {
    drop: unsafe extern "C" fn(*mut c_void),
    size: usize,
    align: usize,
    once: unsafe extern "C" fn(*const u64, *mut Text, *mut c_void, *mut c_void),
    mutable: unsafe extern "C" fn(*const u64, *mut Text, *mut c_void, *mut c_void),
    call: unsafe extern "C" fn(*const u64, *mut Text, *mut c_void, *mut c_void),
    extra: usize,
}
static SELECT_CALLBACK: SelectCallback = SelectCallback {
    drop: drop_noop,
    size: 8,
    align: 8,
    once: select_changed,
    mutable: select_changed,
    call: select_changed,
    extra: 0,
};
unsafe extern "C" fn select_changed(
    data: *const u64,
    value: *mut Text,
    _window: *mut c_void,
    app: *mut c_void,
) {
    let owned = if value.is_null() {
        String::new()
    } else {
        let slice = extra_fn!(shared_string_as_str, extern "C" fn(*const Text) -> StrSlice)(value);
        let s = if slice.ptr.is_null() || slice.len == 0 {
            String::new()
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(slice.ptr, slice.len) };
            String::from_utf8_lossy(bytes).into_owned()
        };
        extra_fn!(shared_string_drop, extern "C" fn(*mut Text))(value);
        s
    };
    if data.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        super::desktop::on_select(unsafe { *data }, &owned);
        notify_settings(app);
    });
}

#[repr(C)]
struct SubscribeCallback {
    drop: unsafe extern "C" fn(*mut c_void),
    size: usize,
    align: usize,
    once: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut c_void) -> u8,
    mutable: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut c_void) -> u8,
}
static SUBSCRIBE_CALLBACK: SubscribeCallback = SubscribeCallback {
    drop: drop_noop,
    size: 8,
    align: 8,
    once: on_input_event,
    mutable: on_input_event,
};
unsafe extern "C" fn on_input_event(
    _data: *mut c_void,
    _event_data: *const c_void,
    _event_vtable: *const c_void,
    app: *mut c_void,
) -> u8 {
    let _ = std::panic::catch_unwind(|| {
        notify_settings(app);
    });
    1
}

fn alloc_action(index: u64) -> *mut u64 {
    let allocate = function!(alloc_or_oom, extern "C" fn(usize, usize) -> *mut u64);
    let action = allocate(8, 24);
    unsafe {
        action.write(1);
        action.add(1).write(1);
        action.add(2).write(index);
    }
    action
}

pub fn toggle(id: &str, label: &str, description: &str, on: bool, index: u64) -> Div {
    let id = intern(id);
    let mut switch = Switch::new();
    function!(
        switch_new,
        extern "C" fn(*mut Switch, *const u8, usize, u8) -> *mut Switch
    )(&mut switch, id.as_ptr(), id.len(), u8::from(on));
    let at = w().layout.switch;
    switch.put(at.label, Text::new(label));
    switch.put(at.description, Text::new(description));
    switch.put(at.on_change, alloc_action(index));
    switch.put(at.on_change + 8, &SWITCH_CALLBACK as *const SwitchCallback);
    let mut div = Div::new();
    function!(
        switch_into_div,
        extern "C" fn(*mut Div, *mut Switch) -> *mut Div
    )(&mut div, &mut switch);
    div
}

fn build_button(
    id: &str,
    label: &str,
    variant: BtnVariant,
    size: BtnSize,
    action_id: u64,
) -> Button {
    let id = intern(id);
    let label_text = Text::new(label);
    let mut btn = Button::new();
    function!(
        button_new,
        extern "C" fn(*mut Button, *const u8, usize, *const Text) -> *mut Button
    )(&mut btn, id.as_ptr(), id.len(), &label_text);
    let at = w().layout.button;
    btn.put(at.variant, variant as u8);
    btn.put(at.scale, size as u8);
    btn.put(at.on_click, alloc_action(action_id));
    btn.put(at.on_click + 8, &BUTTON_CALLBACK as *const ButtonCallback);
    btn
}

pub fn push_button(
    mut parent: Div,
    id: &str,
    label: &str,
    variant: BtnVariant,
    size: BtnSize,
    action_id: u64,
) -> Div {
    let mut btn = build_button(id, label, variant, size, action_id);
    let mut out = Div::new();
    function!(
        div_child_button,
        extern "C" fn(*mut Div, *mut Div, *mut Button) -> *mut Div
    )(&mut out, &mut parent, &mut btn);
    out
}

pub fn action_row(
    id: &str,
    title: &str,
    subtitle: &str,
    button_label: &str,
    variant: BtnVariant,
    size: BtnSize,
    action_id: u64,
) -> Div {
    let title_t = Text::new(title);
    let sub_t = Text::new(subtitle);
    let mut btn = build_button(id, button_label, variant, size, action_id);
    let mut out = Div::new();
    function!(
        action_row,
        extern "C" fn(*mut Div, *const Text, *const Text, *mut Button) -> *mut Div
    )(&mut out, &title_t, &sub_t, &mut btn);
    out
}

/// Real native Discord Phoenix `ManaSelect` floating dropdown.
/// `options` is a slice of `(value, label)` pairs; `selected` is the active `value`.
pub fn select(
    id: &str,
    options: &[(&str, &str)],
    selected: &str,
    action_group: u64,
    width_px: Option<f32>,
) -> Div {
    let elem_id = ElementId {
        tag: 2,
        _pad: [0; 7],
        name: Text::new(id),
        _extra: [0; 8],
    };
    let mut sel = Select::new();
    extra_fn!(
        select_new,
        extern "C" fn(*mut Select, *const ElementId) -> *mut Select
    )(&mut sel, &elem_id);

    if !options.is_empty() {
        let allocate = function!(alloc_or_oom, extern "C" fn(usize, usize) -> *mut u8);
        let buf = allocate(8, options.len() * size_of::<SelectOption>()).cast::<SelectOption>();
        let opt_new = extra_fn!(
            select_option_new,
            extern "C" fn(*mut SelectOption, *const Text, *const Text) -> *mut SelectOption
        );
        for (i, &(value, label)) in options.iter().enumerate() {
            let val_text = Text::new(value);
            let lbl_text = Text::new(label);
            unsafe {
                opt_new(buf.add(i), &val_text, &lbl_text);
            }
        }
        sel.put(0x1e8, options.len());
        sel.put(0x1f0, buf as usize);
        sel.put(0x1f8, options.len());
    }

    if !selected.is_empty() {
        sel.put(0x288, Text::new(selected));
    }
    sel.put(0x380, alloc_action(action_group));
    sel.put(0x388, &SELECT_CALLBACK as *const SelectCallback);
    sel.put(0x446, 1u8);

    let mut any = Any::new();
    extra_fn!(
        select_into_any,
        extern "C" fn(*mut Any, *mut Select, *const c_void) -> *mut Any
    )(
        &mut any,
        &mut sel,
        w().extras.select_vtable as *const c_void,
    );

    let mut wrap = new_flex(true, 0.0);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut wrap);
    let width_bits = match width_px {
        Some(px) => u64::from(px.to_bits()) << 32,
        None => (u64::from(1.0f32.to_bits()) << 32) | 2,
    };
    unsafe {
        style
            .add(w().layout.style.size[0])
            .cast::<u64>()
            .write_unaligned(width_bits);
    }

    let mut out = Div::new();
    extra_fn!(
        div_child_any,
        extern "C" fn(*mut Div, *mut Div, *mut Any) -> *mut Div
    )(&mut out, &mut wrap, &mut any);
    out
}

/// Real native Discord Phoenix `SearchBar` backed by a live `Entity<mana_gpui::field_state::FieldState>`.
/// Returns `(search_bar_div, current_query_text)`.
pub fn plugin_search_bar(
    id: &str,
    placeholder: &str,
    window: *mut c_void,
    cx: *mut c_void,
) -> (Div, String) {
    let app = if cx.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { *cx.cast::<*mut c_void>() }
    };
    if app.is_null() || window.is_null() {
        return (stack_gap(0.0), String::new());
    }

    let mut guard = SEARCH_ENTITY.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let mut entity = Entity::new();
        extra_fn!(
            field_state_new,
            extern "C" fn(*mut Entity, *mut c_void, *mut c_void) -> *mut Entity
        )(&mut entity, app, window);

        // Subscribe to FieldEvent on the entity so every keystroke re-renders SettingsModal.
        let (ent_idx, ent_gen) = unsafe {
            let p = entity.0.as_ptr();
            (
                p.cast::<u32>().read_unaligned(),
                p.add(4).cast::<u32>().read_unaligned(),
            )
        };
        let allocate = function!(alloc_or_oom, extern "C" fn(usize, usize) -> *mut u64);
        let cb_data = allocate(8, 8);
        unsafe { cb_data.write(0) };
        let mut listener = EventListener {
            type_id: w().extras.field_event_type_id,
            cb_data: cb_data.cast::<c_void>(),
            cb_vtable: &SUBSCRIBE_CALLBACK,
        };
        let sub = extra_fn!(
            subscribe_internal,
            extern "C" fn(*mut c_void, u32, u32, *mut EventListener) -> Subscription
        )(app, ent_idx, ent_gen, &mut listener);
        extra_fn!(subscription_detach, extern "C" fn(usize, usize))(sub.a, sub.b);

        *guard = Some(entity);
    }

    let entity_ref = guard.as_ref().unwrap();
    let state_ptr = extra_fn!(
        field_state_read,
        extern "C" fn(*const Entity, *mut c_void) -> *const c_void
    )(entity_ref, app);

    let query = if state_ptr.is_null() {
        String::new()
    } else {
        let mut text_out = Text {
            tag: 0,
            pointer: std::ptr::null(),
            length: 0,
        };
        extra_fn!(
            field_state_value,
            extern "C" fn(*mut Text, *const c_void) -> *mut Text
        )(&mut text_out, state_ptr);
        let slice =
            extra_fn!(shared_string_as_str, extern "C" fn(*const Text) -> StrSlice)(&text_out);
        let s = if slice.ptr.is_null() || slice.len == 0 {
            String::new()
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(slice.ptr, slice.len) };
            String::from_utf8_lossy(bytes).into_owned()
        };
        extra_fn!(shared_string_drop, extern "C" fn(*mut Text))(&mut text_out);
        s
    };

    // Build native SearchBar (clones the Entity handle inside SearchBar::new).
    let mut sb = SearchBar::new();
    extra_fn!(
        search_bar_new,
        extern "C" fn(*mut SearchBar, *const Entity) -> *mut SearchBar
    )(&mut sb, entity_ref);
    drop(guard);

    let id_s = intern(id);
    let mut sb_with_id = SearchBar::new();
    extra_fn!(
        search_bar_id,
        extern "C" fn(*mut SearchBar, *mut SearchBar, *const u8, usize) -> *mut SearchBar
    )(&mut sb_with_id, &mut sb, id_s.as_ptr(), id_s.len());

    let ph = Text::new(placeholder);
    let mut sb_with_ph = SearchBar::new();
    extra_fn!(
        search_bar_placeholder,
        extern "C" fn(*mut SearchBar, *mut SearchBar, *const Text) -> *mut SearchBar
    )(&mut sb_with_ph, &mut sb_with_id, &ph);

    let mut wrap = new_flex(true, 0.0);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut wrap);
    unsafe {
        style
            .add(w().layout.style.size[0])
            .cast::<u64>()
            .write_unaligned((u64::from(1.0f32.to_bits()) << 32) | 2);
    }

    let mut out = Div::new();
    extra_fn!(
        div_child_searchbar,
        extern "C" fn(*mut Div, *mut Div, *mut SearchBar) -> *mut Div
    )(&mut out, &mut wrap, &mut sb_with_ph);
    (out, query)
}

/// Native bordered settings card (Connections-card style).
pub fn panel() -> Div {
    styled_panel(
        1.0,
        16.0,
        10.0,
        Some([0.64, 0.06, 0.16, 1.0]),
        [0.64, 0.04, 0.34, 0.32],
    )
}

/// Inner recessed metadata bar inside a card (like Connections' stats/refresh bar).
pub fn recessed_bar() -> Div {
    styled_panel(
        1.0,
        12.0,
        8.0,
        Some([0.64, 0.06, 0.125, 1.0]),
        [0.64, 0.04, 0.30, 0.25],
    )
}

/// Nitro-inspired blurple hero banner for the Workshop tab.
pub fn hero_banner() -> Div {
    styled_panel(
        1.0,
        20.0,
        12.0,
        Some([0.66, 0.34, 0.19, 1.0]),
        [0.66, 0.55, 0.58, 0.45],
    )
}

/// Warm amber-tinted info banner (inspired by Equicord's contributor/info card).
pub fn accent_banner() -> Div {
    styled_panel(
        1.0,
        18.0,
        12.0,
        Some([0.10, 0.36, 0.18, 1.0]),
        [0.11, 0.62, 0.52, 0.42],
    )
}

fn styled_panel(
    width_fraction: f32,
    padding_px: f32,
    radius_px: f32,
    bg_hsla: Option<[f32; 4]>,
    border_hsla: [f32; 4],
) -> Div {
    let mut div = stack_gap(12.0);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    let offsets = &w().layout.style;
    unsafe {
        if let Some(hsla) = bg_hsla
            && offsets.background + 0x48 <= offsets.bytes
        {
            style
                .add(offsets.background)
                .cast::<u64>()
                .write_unaligned(0);
            style
                .add(offsets.background + 8)
                .cast::<[f32; 4]>()
                .write_unaligned(hsla);
            style
                .add(offsets.background + 0x18)
                .cast::<[u64; 6]>()
                .write_unaligned([0u64; 6]);
        }
        for (fields, pixels) in [
            (&offsets.padding[..], padding_px),
            (&offsets.corner_radii[..], radius_px),
            (&offsets.border_widths[..], 1f32),
        ] {
            for &offset in fields {
                style
                    .add(offset)
                    .cast::<u64>()
                    .write_unaligned(u64::from(pixels.to_bits()) << 32);
            }
        }
        style
            .add(offsets.border_color)
            .cast::<u32>()
            .write_unaligned(1);
        style
            .add(offsets.border_color + 4)
            .cast::<[f32; 4]>()
            .write_unaligned(border_hsla);
        let width_bits = (u64::from(width_fraction.to_bits()) << 32) | 2;
        style
            .add(offsets.size[0])
            .cast::<u64>()
            .write_unaligned(width_bits);
    }
    div
}
