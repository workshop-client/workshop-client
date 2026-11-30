//! Narrow bindings to the native GPUI widgets resolved by phoenix-sigs.
use phoenix_hook::image::Image;
use phoenix_sigs::desktop::{self, Gpui, GpuiLayout};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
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
type LayoutImage = Buffer<0x320>;
type Svg = Buffer<{ desktop::layout::SVG_CAP }>;
type SearchBar = Buffer<0xe8>;
type TextInput = Buffer<0x1c8>;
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
    image_source_url: usize,
    layout_image_new: usize,
    layout_image_into_any: usize,
    select_new: usize,
    select_option_new: usize,
    select_into_any: usize,
    select_vtable: usize,
    text_input_new: usize,
    field_entity_get: usize,
    text_input_into_any: usize,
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
    Unfilled = 8,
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

/// GPUI's `svg().path(..)` builders, so bundled Discord icons can be drawn.
#[derive(Clone, Copy)]
struct SvgFns {
    new: usize,
    path: usize,
    into_any: usize,
    style_box: usize,
    size: usize,
}

/// `Interactivity` listener plumbing, reused from the modal's press handling.
#[derive(Clone, Copy)]
struct ClickFns {
    push: usize,
    is_hovered: usize,
    interactivity: usize,
    mouse_down: usize,
}

struct Widgets {
    functions: Gpui,
    layout: GpuiLayout,
    extras: NativeExtras,
    svg: Option<SvgFns>,
    click: Option<ClickFns>,
}
static WIDGETS: OnceLock<Widgets> = OnceLock::new();
static SETTINGS_ENTITY: AtomicU64 = AtomicU64::new(0);
static PROFILE_ENTITY: AtomicU64 = AtomicU64::new(0);
pub(super) const REVIEWDB_SETTINGS_SLOT: u64 = 2;
static FIELDS: LazyLock<Mutex<HashMap<u64, Entity>>> = LazyLock::new(Mutex::default);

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
    // ImageElement is used for remotely loaded artwork in Phoenix cards. Check the
    // URL source, constructor and IntoElement entry points on the pinned build.
    for (offset, prologue) in [
        (0x093e_24c5, &[0x55, 0x41, 0x56, 0x53, 0x48, 0x81, 0xec][..]),
        (0x1270_aeb9, &[0x53, 0x48, 0x83, 0xec, 0x20][..]),
        (
            0x12d3_111d,
            &[0x41, 0x56, 0x53, 0x48, 0x81, 0xec, 0xb8, 0x02],
        ),
        (0x1465_1e70, &[0x53, 0x48, 0x81, 0xec, 0xe0, 0x05]),
    ] {
        if image.read(base + offset, prologue.len()) != Some(prologue) {
            anyhow::bail!("native review image layout mismatch");
        }
    }
    for (offset, prologue) in [
        (
            0x1444_89d0,
            &[0x41, 0x56, 0x53, 0x48, 0x81, 0xec, 0xd8, 0x01][..],
        ),
        (0x1462_9050, &[0x53, 0x48, 0x81, 0xec, 0x80, 0x04]),
    ] {
        if image.read(base + offset, prologue.len()) != Some(prologue) {
            anyhow::bail!("native text input layout mismatch");
        }
    }
    let extras = NativeExtras {
        app_notify: base + 0x153e_7cc0,
        shared_string_as_str: base + 0x095a_f0b0,
        shared_string_drop: base + 0x0945_29b4,
        div_child_any: base + 0x1520_2780,
        image_source_url: base + 0x1270_aeb9,
        layout_image_new: base + 0x12d3_111d,
        layout_image_into_any: base + 0x1465_1e70,
        select_new: base + 0x132d_786a,
        select_option_new: base + 0x135b_b200,
        select_into_any: base + 0x13da_7850,
        select_vtable: base + 0x1936_aee8,
        text_input_new: base + 0x1444_89d0,
        field_entity_get: base + 0x1539_f570,
        text_input_into_any: base + 0x1462_9050,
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
    let svg = desktop::svg_builders(image).ok().map(|svg| SvgFns {
        new: svg.new,
        path: svg.path,
        into_any: svg.into_any,
        style_box: svg.style_box,
        size: svg.size,
    });
    let click = desktop::modal(image, functions.div_into_any, &layout.div)
        .ok()
        .map(|modal| ClickFns {
            push: modal.dismiss.listener_push,
            is_hovered: modal.dismiss.hitbox_is_hovered,
            interactivity: layout.div.interactivity,
            mouse_down: modal.dismiss.mouse_down_listeners,
        });
    WIDGETS
        .set(Widgets {
            functions,
            layout,
            extras,
            svg,
            click,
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

pub(crate) fn notify_settings(app: *mut c_void) {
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

/// Record the active ShellProfileModal `EntityId` so ReviewDB actions and background
/// fetches trigger instant native GPUI redraws.
pub fn set_profile_entity(cx: *mut c_void) {
    if cx.is_null() {
        return;
    }
    unsafe {
        let idx = cx.cast::<u8>().add(8).cast::<u32>().read_unaligned();
        let generation = cx.cast::<u8>().add(12).cast::<u32>().read_unaligned();
        let packed = u64::from(idx) | (u64::from(generation) << 32);
        PROFILE_ENTITY.store(packed, Ordering::Release);
    }
}

pub fn notify_profile(app: *mut c_void) {
    if app.is_null() || WIDGETS.get().is_none() {
        return;
    }
    let packed = PROFILE_ENTITY.load(Ordering::Acquire);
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

pub fn review_vote_stack() -> Div {
    align_children(stack_gap(0.0), 4) // Center
}

fn align_children(mut div: Div, alignment: u8) -> Div {
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    unsafe {
        style
            .add(w().layout.style.align_items)
            .write_unaligned(alignment)
    };
    div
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

/// Discord's muted body text (`#b5bac1`) as GPUI's HSLA.
const MUTED: [f32; 4] = [215.0, 0.088, 0.733, 1.0];
/// Discord's primary text (`#dbdee1`).
const PRIMARY: [f32; 4] = [210.0, 0.09, 0.871, 1.0];

/// Overrides the inherited text style of a `text_block` host div.
fn text_style(mut div: Div, size_px: f32, color: [f32; 4]) -> Div {
    let offsets = w().layout.style;
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    unsafe {
        style
            .add(offsets.font_size)
            .cast::<u64>()
            .write_unaligned(u64::from(size_px.to_bits()) << 32);
        // `Option<Hsla>`: a `Some` tag followed by h, s, l and a.
        let hsla = style.add(offsets.text_color);
        hsla.cast::<u32>().write_unaligned(1);
        for (i, channel) in color.iter().enumerate() {
            hsla.add(4 + i * 4).cast::<f32>().write_unaligned(*channel);
        }
    }
    div
}

/// Vote count between the arrows. A `Button` keeps the label centred in the
/// same 24px column as the arrow icons; a text block would reserve an empty
/// second line and shift the digit down.
pub fn push_review_score(mut parent: Div, id: &str, score: &str) -> Div {
    let id = intern(id);
    let label_text = Text::new(score);
    let mut btn = Button::new();
    function!(
        button_new,
        extern "C" fn(*mut Button, *const u8, usize, *const Text) -> *mut Button
    )(&mut btn, id.as_ptr(), id.len(), &label_text);
    let at = w().layout.button;
    btn.put(at.variant, BtnVariant::Unfilled as u8);
    btn.put(at.scale, BtnSize::Small as u8);
    for (offset, pixels) in [(0x28, 24.0f32), (0x68, 24.0), (0x70, 3.0)] {
        btn.put(offset, 1u32);
        btn.put(offset + 4, pixels);
    }
    let mut out = Div::new();
    function!(
        div_child_button,
        extern "C" fn(*mut Div, *mut Div, *mut Button) -> *mut Div
    )(&mut out, &mut parent, &mut btn);
    out
}

/// Review row text: a single muted `name  date` line above the comment.
pub fn review_body(author: &str, meta: &str, comment: &str) -> Div {
    let mut col = stack_gap(2.0);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut col);
    unsafe {
        // flex_1 + min_w_0 so long comments wrap cleanly without pushing vote controls off-screen.
        style
            .add(0xf0)
            .cast::<u64>()
            .write_unaligned(0x3f80_0000_0000_0001);
        style
            .add(0xf8)
            .cast::<u64>()
            .write_unaligned(0x3f80_0000_0000_0001);
        style
            .add(w().layout.style.min_size[0])
            .cast::<u64>()
            .write_unaligned(0);
    }
    let mut head = author.to_owned();
    if !meta.is_empty() {
        head.push_str("  ");
        head.push_str(meta);
    }
    // A single text block keeps the date beside the name; two blocks would be
    // pushed apart by the host row and the empty title of the second.
    col = push(col, text_style(text(&head, ""), 14.0, MUTED));
    if !comment.is_empty() {
        col = push(col, text_style(text(comment, ""), 14.0, PRIMARY));
    }
    col
}

/// Borderless review row with Vencord-sized vertical rhythm.
pub fn review_entry_row() -> Div {
    let mut div = align_children(row_styled(12.0, true, false), 2); // FlexStart
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    let padding = w().layout.style.padding;
    unsafe {
        style
            .add(padding[0])
            .cast::<u64>()
            .write_unaligned(u64::from(6.0f32.to_bits()) << 32);
        style
            .add(padding[2])
            .cast::<u64>()
            .write_unaligned(u64::from(6.0f32.to_bits()) << 32);
    }
    div
}

/// Small action row at the right edge of a review.
pub fn review_actions_row() -> Div {
    row_auto(2.0)
}

/// Rounded, borderless shell for the review composer.
pub fn composer_panel() -> Div {
    styled_panel(
        1.0,
        4.0,
        10.0,
        Some([0.0, 0.0, 0.0, 0.16]),
        [0.62, 0.05, 0.55, 0.22],
    )
}

/// Reviews only accept avatar URLs from Discord's CDN. Empty or unrelated
/// image sources fall back to Discord's generated default avatar.
pub fn reviewer_avatar(id: &str, author: &str, author_id: &str, url: &str) -> Div {
    const SIZE: f32 = 40.0;
    let allowed = [
        "https://cdn.discordapp.com/",
        "https://media.discordapp.net/",
    ]
    .iter()
    .any(|origin| {
        url.strip_prefix(origin)
            .is_some_and(|path| path.starts_with("avatars/") || path.starts_with("embed/avatars/"))
    });
    let url = if allowed && url.len() <= 512 && !url.bytes().any(|byte| byte.is_ascii_control()) {
        url.to_owned()
    } else if author_id.is_empty() {
        return review_initial(author);
    } else {
        crate::plugins::context::default_avatar_url(author_id, None)
    };
    let url = intern(&url);
    let id = intern(id);
    let source = extra_fn!(
        image_source_url,
        extern "C" fn(*const u8, usize) -> *mut c_void
    )(url.as_ptr(), url.len());
    let mut image = LayoutImage::new();
    extra_fn!(
        layout_image_new,
        extern "C" fn(*mut LayoutImage, *mut c_void, *const u8, usize) -> *mut LayoutImage
    )(&mut image, source, id.as_ptr(), id.len());

    let style = &w().layout.style;
    for offset in style.size {
        image.put(offset, u64::from(SIZE.to_bits()) << 32);
    }
    for offset in style.corner_radii {
        image.put(offset, u64::from((SIZE / 2.0).to_bits()) << 32);
    }
    image.put(style.flex_shrink, 1u64);

    let mut element = Any::new();
    extra_fn!(
        layout_image_into_any,
        extern "C" fn(*mut Any, *mut LayoutImage) -> *mut Any
    )(&mut element, &mut image);
    push_any(row_auto(0.0), element)
}

/// Avatar placeholder until remote images can be rendered by a verified widget.
pub fn review_initial(author: &str) -> Div {
    let initial = author
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .map(|ch| ch.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "?".to_owned());
    let mut badge = styled_panel(0.0, 6.0, 20.0, None, [0.64, 0.06, 0.20, 1.0]);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut badge);
    let pixels = u64::from(40.0f32.to_bits()) << 32;
    unsafe {
        for offset in w().layout.style.size {
            style.add(offset).cast::<u64>().write_unaligned(pixels);
        }
        style.add(0xf8).cast::<u64>().write_unaligned(1);
    }
    badge = push(badge, text(&initial, ""));
    badge
}

pub fn push(mut parent: Div, mut child: Div) -> Div {
    let mut out = Div::new();
    function!(
        div_child_div,
        extern "C" fn(*mut Div, *mut Div, *mut Div) -> *mut Div
    )(&mut out, &mut parent, &mut child);
    out
}

pub fn push_any(mut parent: Div, mut child: Any) -> Div {
    let mut out = Div::new();
    extra_fn!(
        div_child_any,
        extern "C" fn(*mut Div, *mut Div, *mut Any) -> *mut Div
    )(&mut out, &mut parent, &mut child);
    out
}

/// Bundled Discord SVG icon (`icons/Trash.svg`, ...) as an `AnyElement`.
fn svg_icon(path: &'static str, px: f32, color: [f32; 4]) -> Option<Any> {
    let svg = w().svg?;
    if svg.size > desktop::layout::SVG_CAP {
        return None;
    }
    let mut fresh = Svg::new();
    let mut icon = Svg::new();
    unsafe {
        std::mem::transmute::<usize, unsafe extern "C" fn(*mut Svg, *const c_void) -> *mut Svg>(
            svg.new,
        )(&mut fresh, w().functions.caller_loc as *const c_void);
        std::mem::transmute::<
            usize,
            unsafe extern "C" fn(*mut Svg, *mut Svg, *const u8, usize) -> *mut Svg,
        >(svg.path)(&mut icon, &mut fresh, path.as_ptr(), path.len());
    }
    // The SVG's boxed StyleRefinement carries the size and fill color.
    let style = unsafe {
        icon.0
            .as_mut_ptr()
            .add(svg.style_box)
            .cast::<*mut u8>()
            .read_unaligned()
    };
    if style.is_null() {
        return None;
    }
    let offsets = &w().layout.style;
    unsafe {
        let pixels = u64::from(px.to_bits()) << 32;
        for offset in offsets.size {
            style.add(offset).cast::<u64>().write_unaligned(pixels);
        }
        style
            .add(offsets.flex_shrink)
            .cast::<u64>()
            .write_unaligned(1);
        let hsla = style.add(offsets.text_color);
        hsla.cast::<u32>().write_unaligned(1);
        for (i, channel) in color.iter().enumerate() {
            hsla.add(4 + i * 4).cast::<f32>().write_unaligned(*channel);
        }
    }
    let mut any = Any::new();
    unsafe {
        std::mem::transmute::<usize, unsafe extern "C" fn(*mut Any, *mut Svg) -> *mut Any>(
            svg.into_any,
        )(&mut any, &mut icon);
    }
    Some(any)
}

/// Fixed square that centers a single icon.
fn icon_shell(px: f32, hovered: bool) -> Div {
    let mut div = row_auto(0.0);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut div);
    let offsets = &w().layout.style;
    let pixels = u64::from(px.to_bits()) << 32;
    unsafe {
        for offset in offsets.size {
            style.add(offset).cast::<u64>().write_unaligned(pixels);
        }
        style.add(offsets.align_items).write_unaligned(4u8); // Center
        style.add(offsets.justify_content).write_unaligned(4u8); // Center
        // The pinned Phoenix layout stores Option<CursorStyle> here.
        style.add(0x27d).write_unaligned(5); // PointingHand
        if hovered {
            for offset in offsets.corner_radii {
                style
                    .add(offset)
                    .cast::<u64>()
                    .write_unaligned(u64::from(4.0f32.to_bits()) << 32);
            }
            set_solid_background(style, [TRASH_RED[0], TRASH_RED[1], TRASH_RED[2], 0.18]);
        }
        style
            .add(offsets.flex_shrink)
            .cast::<u64>()
            .write_unaligned(1);
    }
    div
}

/// The `Interactivity` listener vtable, as the modal press handler builds it.
#[repr(C)]
struct ListenerVtbl {
    drop_in_place: *const c_void,
    size: usize,
    align: usize,
    call_once: *const c_void,
    call_mut: *const c_void,
    call: *const c_void,
    extra: *const c_void,
}

unsafe impl Sync for ListenerVtbl {}

static CLICK_VTBL: ListenerVtbl = ListenerVtbl {
    drop_in_place: drop_noop as *const c_void,
    size: 0,
    align: 1,
    call_once: click_listener as *const c_void,
    call_mut: click_listener as *const c_void,
    call: click_listener as *const c_void,
    extra: std::ptr::null(),
};

/// GPUI press listener: runs the review action when its own hitbox is hovered.
unsafe fn click_listener(
    data: *mut u8,
    _event: *const c_void,
    phase: u8,
    hitbox: *const c_void,
    window: *const c_void,
    app: *mut u8,
) {
    let _ = std::panic::catch_unwind(|| {
        if phase != 0 || data.is_null() || app.is_null() {
            return;
        }
        let Some(click) = w().click else {
            return;
        };
        let hovered = unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *const c_void) -> bool>(
                click.is_hovered,
            )(hitbox, window)
        };
        if !hovered {
            return;
        }
        let action = data as usize as u64 - 1;
        crate::profiles::desktop::on_button(action, app.cast());
        notify_profile(app.cast());
    });
}

/// Gives `div` a click hitbox that runs `action_id` in the profile dispatcher.
fn attach_click(div: &mut Div, action_id: u64) -> bool {
    let Some(click) = w().click else {
        return false;
    };
    unsafe {
        let interactivity = div
            .0
            .as_mut_ptr()
            .add(click.interactivity)
            .cast::<*mut u8>()
            .read_unaligned();
        if interactivity.is_null() {
            return false;
        }
        let push = std::mem::transmute::<
            usize,
            unsafe extern "C" fn(*mut c_void, *mut u8, *const ListenerVtbl),
        >(click.push);
        push(
            interactivity.add(click.mouse_down).cast::<c_void>(),
            (action_id + 1) as usize as *mut u8,
            &CLICK_VTBL,
        );
    }
    true
}

static HOVERED_DELETE: AtomicUsize = AtomicUsize::new(0);
static HOVERED_REVIEW: AtomicUsize = AtomicUsize::new(0);
/// Set by a row that claimed the current mouse move, so the body's clear
/// listener (which runs after its children) leaves that row's actions alone.
static HOVER_CLAIM: AtomicBool = AtomicBool::new(false);

/// Stable key for a review id, shared by the hover listener and the renderer.
pub fn review_hover_key(id: &str) -> usize {
    intern(id).as_ptr() as usize
}

/// Whether the review with `key` is under the pointer.
pub fn review_hovered(key: usize) -> bool {
    HOVERED_REVIEW.load(Ordering::Acquire) == key
}

static HOVER_VTBL: ListenerVtbl = ListenerVtbl {
    drop_in_place: drop_noop as *const c_void,
    size: 0,
    align: 1,
    call_once: hover_listener as *const c_void,
    call_mut: hover_listener as *const c_void,
    call: hover_listener as *const c_void,
    extra: std::ptr::null(),
};

/// Tracks whether a review row's hitbox is under the pointer and redraws on
/// change. A null `data` is the body's listener, which clears stale hover.
unsafe fn hover_listener(
    data: *mut u8,
    _event: *const c_void,
    _phase: u8,
    hitbox: *const c_void,
    window: *const c_void,
    app: *mut u8,
) {
    let _ = std::panic::catch_unwind(|| {
        if app.is_null() {
            return;
        }
        let Some(click) = w().click else {
            return;
        };
        if data.is_null() {
            if !HOVER_CLAIM.swap(false, Ordering::AcqRel)
                && HOVERED_REVIEW.swap(0, Ordering::AcqRel) != 0
            {
                HOVERED_DELETE.store(0, Ordering::Release);
                notify_profile(app.cast());
            }
            return;
        }
        let hovering = unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *const c_void) -> bool>(
                click.is_hovered,
            )(hitbox, window)
        };
        if !hovering {
            return;
        }
        HOVER_CLAIM.store(true, Ordering::Release);
        let key = data as usize;
        if HOVERED_REVIEW.swap(key, Ordering::AcqRel) != key {
            notify_profile(app.cast());
        }
    });
}

/// Registers pointer tracking on an element. GPUI's `mouse_move_listeners`
/// follows `mouse_down_listeners`; the builds differ on whether a pressure
/// list sits between them, so register on both candidate `Vec`s. The move one
/// drives hover, and a stray pressure/up/exit hit is harmless.
fn attach_hover(div: &mut Div, data: usize, listener: &'static ListenerVtbl) {
    let Some(click) = w().click else {
        return;
    };
    unsafe {
        let interactivity = div
            .0
            .as_mut_ptr()
            .add(click.interactivity)
            .cast::<*mut u8>()
            .read_unaligned();
        if interactivity.is_null() {
            return;
        }
        let push = std::mem::transmute::<
            usize,
            unsafe extern "C" fn(*mut c_void, *mut u8, *const ListenerVtbl),
        >(click.push);
        for slot in [0x30usize, 0x48] {
            push(
                interactivity.add(click.mouse_down + slot).cast::<c_void>(),
                data as *mut u8,
                listener,
            );
        }
    }
}

/// Reveals a review row's actions while the pointer is over it.
pub fn attach_review_hover(div: &mut Div, key: usize) {
    attach_hover(div, key, &HOVER_VTBL);
}

/// Clears the hovered review when the pointer leaves every row.
pub fn attach_review_hover_clear(div: &mut Div) {
    attach_hover(div, 0, &HOVER_VTBL);
}

static DELETE_HOVER_VTBL: ListenerVtbl = ListenerVtbl {
    call_once: delete_hover_listener as *const c_void,
    call_mut: delete_hover_listener as *const c_void,
    call: delete_hover_listener as *const c_void,
    ..HOVER_VTBL
};

unsafe fn delete_hover_listener(
    data: *mut u8,
    _event: *const c_void,
    _phase: u8,
    hitbox: *const c_void,
    window: *const c_void,
    app: *mut u8,
) {
    let _ = std::panic::catch_unwind(|| {
        let Some(click) = w().click else {
            return;
        };
        if app.is_null() {
            return;
        }
        let is_hovered = unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *const c_void) -> bool>(
                click.is_hovered,
            )(hitbox, window)
        };
        let key = data as usize;
        let changed = if is_hovered {
            HOVERED_DELETE.swap(key, Ordering::AcqRel) != key
        } else {
            HOVERED_DELETE
                .compare_exchange(key, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        };
        if changed {
            notify_profile(app.cast());
        }
    });
}

/// Hides an element without collapsing its space, like CSS `visibility`.
pub fn set_hidden(div: &mut Div, hidden: bool) {
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(div);
    unsafe {
        // `Visibility`: 0 visible, 1 hidden (keeps layout, skips paint).
        style.add(0x272).write_unaligned(u8::from(hidden));
    }
}

/// Discord's red for destructive actions (`#ed4245`) as GPUI's HSLA.
const TRASH_RED: [f32; 4] = [0.9971, 0.8260, 0.5941, 1.0];

/// Delete control for the viewer's own review: the bundled Discord trash icon,
/// falling back to a text button when SVGs cannot be drawn.
pub fn push_review_delete(parent: Div, id: &str, action_id: u64, review_key: usize) -> Div {
    let hovered =
        review_hovered(review_key) && HOVERED_DELETE.load(Ordering::Acquire) == review_key;
    let mut button = icon_shell(24.0, hovered);
    if w().svg.is_some() && attach_click(&mut button, action_id) {
        if let Some(icon) = svg_icon("icons/Trash.svg", 15.0, TRASH_RED) {
            attach_hover(&mut button, review_key, &DELETE_HOVER_VTBL);
            button = push_any(button, icon);
            return push(parent, button);
        }
    }
    push_profile_icon(parent, id, "Delete", BtnVariant::Critical, action_id)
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
static PROFILE_BUTTON_CALLBACK: ButtonCallback = ButtonCallback {
    drop: drop_noop,
    size: 8,
    align: 8,
    once: profile_button_clicked,
    mutable: profile_button_clicked,
    call: profile_button_clicked,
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
        super::desktop::on_button(unsafe { *data }, app);
        notify_settings(app);
    });
}
unsafe extern "C" fn profile_button_clicked(
    data: *const u64,
    _event: *const c_void,
    _window: *mut c_void,
    app: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        crate::profiles::desktop::on_button(unsafe { *data }, app);
        notify_profile(app);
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
    data: *mut c_void,
    event_data: *const c_void,
    _event_vtable: *const c_void,
    app: *mut c_void,
) -> u8 {
    let slot = if data.is_null() {
        0
    } else {
        unsafe { *data.cast::<u64>() }
    };
    let _ = std::panic::catch_unwind(|| {
        if slot == 0 || slot == REVIEWDB_SETTINGS_SLOT {
            notify_settings(app);
        } else if slot == crate::profiles::desktop::INPUT_SLOT_COMMENT
            && !event_data.is_null()
            // This Phoenix build emits variants 0 and 1 for field confirmation.
            && unsafe { event_data.cast::<u8>().read() } < 2
        {
            crate::profiles::desktop::submit_review(app);
        } else {
            notify_profile(app);
        }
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

pub fn push_profile_button(
    parent: Div,
    id: &str,
    label: &str,
    variant: BtnVariant,
    size: BtnSize,
    action_id: u64,
) -> Div {
    profile_button(parent, id, label, variant, size, action_id, false)
}

pub fn push_profile_icon(
    parent: Div,
    id: &str,
    label: &str,
    variant: BtnVariant,
    action_id: u64,
) -> Div {
    profile_button(parent, id, label, variant, BtnSize::Small, action_id, true)
}

fn profile_button(
    parent: Div,
    id: &str,
    label: &str,
    variant: BtnVariant,
    size: BtnSize,
    action_id: u64,
    icon: bool,
) -> Div {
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
    if icon {
        // Mana Button's explicit width, height and horizontal padding. With
        // width unset its renderer reserves at least 60 px for a text label.
        for (offset, pixels) in [(0x28, 24.0f32), (0x68, 24.0), (0x70, 3.0)] {
            btn.put(offset, 1u32);
            btn.put(offset + 4, pixels);
        }
    }
    append_profile_button(parent, btn, action_id)
}

fn append_profile_button(mut parent: Div, mut btn: Button, action_id: u64) -> Div {
    let at = &w().layout.button;
    btn.put(at.on_click, alloc_action(action_id));
    btn.put(
        at.on_click + 8,
        &PROFILE_BUTTON_CALLBACK as *const ButtonCallback,
    );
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
    text_input_slot(0, id, placeholder, window, cx)
}

/// Drops the cached native `FieldState` for `slot` so the next render starts empty.
pub fn clear_text_input(slot: u64) {
    FIELDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&slot);
}

pub(crate) fn text_input_value(slot: u64, app: *mut c_void) -> String {
    if app.is_null() {
        return String::new();
    }
    let guard = FIELDS.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get(&slot)
        .map_or_else(String::new, |entity| read_text_input(entity, app))
}

fn read_text_input(entity_ref: &Entity, app: *mut c_void) -> String {
    let state_ptr = extra_fn!(
        field_state_read,
        extern "C" fn(*const Entity, *mut c_void) -> *const c_void
    )(entity_ref, app);

    if state_ptr.is_null() {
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
    }
}

/// Native GPUI single-line text input backed by a persistent `FieldState` keyed by `slot`.
pub fn text_input_slot(
    slot: u64,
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

    let mut guard = FIELDS.lock().unwrap_or_else(|e| e.into_inner());
    let entity_ref = guard.entry(slot).or_insert_with(|| {
        let mut entity = Entity::new();
        extra_fn!(
            field_state_new,
            extern "C" fn(*mut Entity, *mut c_void, *mut c_void) -> *mut Entity
        )(&mut entity, app, window);

        let (ent_idx, ent_gen) = unsafe {
            let p = entity.0.as_ptr();
            (
                p.cast::<u32>().read_unaligned(),
                p.add(4).cast::<u32>().read_unaligned(),
            )
        };
        if slot == crate::profiles::desktop::INPUT_SLOT_COMMENT {
            // The pinned FieldState stores its two placeholder strings at these offsets.
            let entity_map = unsafe { app.cast::<u8>().add(0x28) };
            let field = extra_fn!(
                field_entity_get,
                extern "C" fn(*mut u8, u32, u32) -> *mut u8
            )(entity_map, ent_idx, ent_gen);
            if !field.is_null() {
                for offset in [0x30, 0x60] {
                    unsafe {
                        field
                            .add(offset)
                            .cast::<Text>()
                            .write_unaligned(Text::new(placeholder))
                    };
                }
            }
        }
        let allocate = function!(alloc_or_oom, extern "C" fn(usize, usize) -> *mut u64);
        let cb_data = allocate(8, 8);
        unsafe { cb_data.write(slot) };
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
        entity
    });

    let query = read_text_input(entity_ref, app);

    let mut wrap = new_flex(true, 0.0);
    let style = function!(div_style_mut, extern "C" fn(*mut Div) -> *mut u8)(&mut wrap);
    unsafe {
        style
            .add(w().layout.style.size[0])
            .cast::<u64>()
            .write_unaligned((u64::from(1.0f32.to_bits()) << 32) | 2);
    }

    if slot == crate::profiles::desktop::INPUT_SLOT_COMMENT {
        let mut input = TextInput::new();
        extra_fn!(
            text_input_new,
            extern "C" fn(*mut TextInput, *const Entity) -> *mut TextInput
        )(&mut input, entity_ref);
        drop(guard);

        let mut element = Any::new();
        extra_fn!(
            text_input_into_any,
            extern "C" fn(*mut Any, *mut TextInput) -> *mut Any
        )(&mut element, &mut input);
        return (push_any(wrap, element), query);
    }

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

    let mut out = Div::new();
    extra_fn!(
        div_child_searchbar,
        extern "C" fn(*mut Div, *mut Div, *mut SearchBar) -> *mut Div
    )(&mut out, &mut wrap, &mut sb_with_ph);
    (out, query)
}

/// Crimson-tinted error banner for profile/plugin error notices.
pub fn error_banner() -> Div {
    styled_panel(
        1.0,
        14.0,
        10.0,
        Some([0.99, 0.48, 0.19, 1.0]),
        [0.99, 0.72, 0.56, 0.55],
    )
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

unsafe fn set_solid_background(style: *mut u8, hsla: [f32; 4]) {
    let offsets = &w().layout.style;
    if offsets.background + 0x48 <= offsets.bytes {
        unsafe {
            let background = style.add(offsets.background);
            background.cast::<u64>().write_unaligned(0);
            background.add(8).cast::<[f32; 4]>().write_unaligned(hsla);
            background
                .add(0x18)
                .cast::<[u64; 6]>()
                .write_unaligned([0; 6]);
        }
    }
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
        if let Some(hsla) = bg_hsla {
            set_solid_background(style, hsla);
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
