//! Desktop Phoenix (Linux x86_64) native slash command execution and composer attachment staging.
use crate::commands::{self, CommandOutcome, OptionKind};
use anyhow::{Context, Result, bail};
use phoenix_hook::{image::Image, x86};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

const SUBMIT_APP_COMMAND_OFF: usize = 0x0d9a_5afc;
const STRING_DROP_OFF: usize = 0x0d9f_50d0;
const CLEAR_COMPOSER_OFF: usize = 0x0e1f_f43b;
const READ_PATHS_TO_STAGED_OFF: usize = 0x0e20_e118;
const CHAT_STAGE_ITEMS_OFF: usize = 0x0e20_cc49;
const CMD_ATTACH_HASH_ONE_OFF: usize = 0x1712_2fcb;
const CMD_ATTACH_MAP_FIND_OFF: usize = 0x0d80_5926;
const FOREGROUND_SPAWN_OFF: usize = 0x1506_9e20;
const TASK_DETACH_OFF: usize = 0x1357_1256;
const WEAK_APP_UPGRADE_OFF: usize = 0x09c3_7a10;
const RC_APP_DROP_SLOW_OFF: usize = 0x153a_ef10;
const APP_CELL_BORROW_MUT_OFF: usize = 0x1539_a890;
const APP_GUARD_DROP_OFF: usize = 0x0da8_7ac2;
const APP_UPDATE_ENTITY_RAW_OFF: usize = 0x153d_e5a0;
const STATIC_LOCATION_OFF: usize = 0x196d_a090;

const APP_WEAK_CELL_OFFSET: usize = 0x2f8;
const APP_FG_EXECUTOR_OFFSET: usize = 0x340;
const CHAT_PANE_CMD_ATTACH_MAP_OFF: usize = 0x2b0;
const CHAT_PANE_CMD_ATTACH_LEN_OFF: usize = 0x2c8;
const CHAT_PANE_CMD_ATTACH_HASHER_OFF: usize = 0x2d0;

const CHAT_PANE_TYPE_NAME: &[u8] = b"discord_desktop::chat::pane::ChatPaneView";

const SUBMIT_PROLOGUE: &[u8] = &[
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x00, 0x10, 0x00,
    0x00,
];

#[repr(C)]
struct SubmitCommandArgs {
    owned_string: [usize; 3],
    chat_pane: *mut c_void,
    channel_id_ptr: *const u64,
    raw_text_ptr: *const u8,
    raw_text_len: usize,
    window: *mut c_void,
    cx: *mut c_void,
}

#[repr(C)]
struct PhoenixPathBuf {
    cap: usize,
    ptr: *const u8,
    len: usize,
}

#[repr(C)]
struct AppGuard {
    app: *mut c_void,
    refcell: *mut c_void,
}

#[repr(C)]
struct ContextBuf {
    app: *mut c_void,
    tail: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PhoenixRawWaker {
    vtable: *const PhoenixRawWakerVTable,
    data: *const c_void,
}

// SAFETY: async_task wakers are designed to be sent across threads and woken from any thread.
unsafe impl Send for PhoenixRawWaker {}

#[repr(C)]
struct PhoenixRawWakerVTable {
    clone: unsafe extern "C" fn(*const c_void) -> PhoenixRawWaker,
    wake: unsafe extern "C" fn(*const c_void),
    wake_by_ref: unsafe extern "C" fn(*const c_void),
    drop: unsafe extern "C" fn(*const c_void),
}

#[repr(C)]
struct PollResult {
    tag: u64,
    payload: u64,
}

#[repr(C)]
struct FutureVtable {
    drop_in_place: unsafe extern "C" fn(*mut c_void),
    size: usize,
    align: usize,
    poll: unsafe extern "C" fn(*mut c_void, *mut c_void) -> PollResult,
}

#[repr(C)]
struct UpdateVtable {
    drop_in_place: unsafe extern "C" fn(*mut c_void),
    size: usize,
    align: usize,
    call_once: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *mut c_void),
    call_mut: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *mut c_void),
}

#[repr(C)]
struct CmdAttachKey {
    channel_id: u64,
    opt_cap: usize,
    opt_ptr: *const u8,
    opt_len: usize,
}

type CmdAttachHashOne = unsafe extern "C" fn(*const c_void, *const CmdAttachKey) -> u64;
type CmdAttachMapFind = unsafe extern "C" fn(*const c_void, u64, *const CmdAttachKey) -> *const u8;

type SubmitAppCommand = unsafe extern "C" fn(usize, *mut SubmitCommandArgs);
type StringDrop = unsafe extern "C" fn(*mut [usize; 3]);
type ClearComposer = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
type ReadPathsToStaged =
    unsafe extern "C" fn(*mut [u64; 3], *const PhoenixPathBuf, usize) -> *mut [u64; 3];
type ChatStageItems = unsafe extern "C" fn(*mut c_void, *mut [u64; 3], *mut c_void) -> u8;
type ForegroundSpawn = unsafe extern "C" fn(
    *mut [u8; 16],
    *const c_void,
    *mut c_void,
    *const FutureVtable,
    *const c_void,
) -> *mut [u8; 16];
type TaskDetach = unsafe extern "C" fn(*mut [u8; 16], *mut c_void, *const c_void);
type WeakAppUpgrade = unsafe extern "C" fn(*const *mut u8) -> *mut u8;
type RcAppDropSlow = unsafe extern "C" fn(*mut u8);
type AppCellBorrowMut =
    unsafe extern "C" fn(*mut AppGuard, *mut c_void, *const c_void) -> *mut AppGuard;
type AppGuardDrop = unsafe extern "C" fn(*mut AppGuard);
type AppUpdateEntityRaw = unsafe extern "C" fn(
    *mut c_void,
    *const [u32; 2],
    *const u8,
    usize,
    *mut c_void,
    *const UpdateVtable,
);

struct Symbols {
    base: usize,
    submit_orig: SubmitAppCommand,
}

static SYMBOLS: OnceLock<Symbols> = OnceLock::new();

struct PendingState {
    done: bool,
    outcome: Option<CommandOutcome>,
    waker: Option<PhoenixRawWaker>,
}

struct PendingCommandFuture {
    state: Arc<Mutex<PendingState>>,
    weak_app_cell: *mut u8,
    entity_id: [u32; 2],
    cx_tail: [u8; 32],
}

struct StageCallbackData {
    paths: Vec<String>,
    cx_tail: [u8; 32],
}

static FUTURE_VTABLE: FutureVtable = FutureVtable {
    drop_in_place: future_drop,
    // size == 0 tells Phoenix's Box<dyn Future> drop wrapper (0x15097fc0) NOT to call
    // Phoenix's deallocator; future_drop frees the allocation via our own Box::from_raw.
    size: 0,
    align: 1,
    poll: future_poll,
};

static UPDATE_VTABLE: UpdateVtable = UpdateVtable {
    drop_in_place: noop_drop,
    size: 0,
    align: 1,
    call_once: stage_callback,
    call_mut: stage_callback,
};

unsafe extern "C" fn noop_drop(_: *mut c_void) {}

unsafe extern "C" fn main_image_base(
    info: *mut libc::dl_phdr_info,
    _: usize,
    result: *mut c_void,
) -> libc::c_int {
    unsafe {
        if !(*info).dlpi_name.is_null() && *(*info).dlpi_name == 0 {
            *result.cast::<usize>() = (*info).dlpi_addr as usize;
            return 1;
        }
    }
    0
}

/// Install the desktop Phoenix slash command interception hook.
pub fn install() -> Result<()> {
    crate::phoenix::access::supported_build()?;
    let image = unsafe { Image::loaded() }
        .into_iter()
        .find(|image| image.file_name() == "discord-phoenix")
        .context("Phoenix image missing")?;

    let mut base = 0usize;
    unsafe {
        libc::dl_iterate_phdr(Some(main_image_base), (&mut base as *mut usize).cast());
    }
    if base == 0 {
        bail!("could not resolve Phoenix load address");
    }

    let submit_addr = base + SUBMIT_APP_COMMAND_OFF;
    if image.read(submit_addr, SUBMIT_PROLOGUE.len()) != Some(SUBMIT_PROLOGUE) {
        bail!("submit_app_command prologue mismatch for this Phoenix build");
    }

    let orig = unsafe { hook(&image, submit_addr, submit_detour as *const () as usize)? };
    SYMBOLS
        .set(Symbols {
            base,
            submit_orig: unsafe { std::mem::transmute::<usize, SubmitAppCommand>(orig) },
        })
        .map_err(|_| anyhow::anyhow!("slash command hook installed twice"))?;
    Ok(())
}

unsafe fn hook(image: &Image<'static>, address: usize, detour: usize) -> Result<usize> {
    let bytes = image.read(address, 32).context("hook code")?;
    let count = (12..=32)
        .find(|&n| x86::relocatable(&bytes[..n], address))
        .context("submit_app_command prologue cannot relocate")?;
    let memory = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if memory == libc::MAP_FAILED {
        bail!("allocating slash command trampoline");
    }
    let mut original = bytes[..count].to_vec();
    original.extend([0xff, 0x25, 0, 0, 0, 0]);
    original.extend((address + count).to_le_bytes());
    unsafe {
        std::ptr::copy_nonoverlapping(original.as_ptr(), memory.cast::<u8>(), original.len());
        if libc::mprotect(memory, 4096, libc::PROT_READ | libc::PROT_EXEC) != 0 {
            libc::munmap(memory, 4096);
            bail!("protecting slash command trampoline");
        }
        let mut jump = vec![0x48, 0xb8];
        jump.extend(detour.to_le_bytes());
        jump.extend([0xff, 0xe0]);
        jump.resize(count, 0x90);
        image.write_code(address, &jump)?;
    }
    Ok(memory as usize)
}

unsafe extern "C" fn submit_detour(span_id: usize, args: *mut SubmitCommandArgs) {
    let Some(syms) = SYMBOLS.get() else {
        return;
    };
    let handled =
        std::panic::catch_unwind(|| unsafe { try_handle_submit(syms, args) }).unwrap_or(false);
    if !handled {
        unsafe {
            (syms.submit_orig)(span_id, args);
        }
    }
}

unsafe fn try_handle_submit(syms: &Symbols, args: *mut SubmitCommandArgs) -> bool {
    if args.is_null() {
        return false;
    }
    let raw_ptr = unsafe { (*args).raw_text_ptr };
    let raw_len = unsafe { (*args).raw_text_len };
    if raw_ptr.is_null() || raw_len == 0 || raw_len > 4096 {
        return false;
    }
    let raw_bytes = unsafe { std::slice::from_raw_parts(raw_ptr, raw_len) };
    let Ok(raw_text) = std::str::from_utf8(raw_bytes) else {
        return false;
    };
    let Some((cmd, options)) = commands::parse_slash_input(raw_text) else {
        return false;
    };

    let chat_pane = unsafe { (*args).chat_pane };
    let window = unsafe { (*args).window };
    let cx = unsafe { (*args).cx };
    if chat_pane.is_null() || cx.is_null() {
        return false;
    }
    let app = unsafe { *(cx as *const *mut c_void) };
    if app.is_null() {
        return false;
    }

    let channel_id_num = unsafe {
        if (*args).channel_id_ptr.is_null() {
            0u64
        } else {
            *(*args).channel_id_ptr
        }
    };
    let channel_id = if channel_id_num == 0 {
        String::new()
    } else {
        channel_id_num.to_string()
    };

    // Extract any staged slash-command attachment file paths BEFORE clear_composer clears them.
    let mut attachment_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    let map_len = unsafe {
        *((chat_pane as *const u8)
            .add(CHAT_PANE_CMD_ATTACH_LEN_OFF)
            .cast::<usize>())
    };
    if channel_id_num != 0 && map_len > 0 {
        let hash_one: CmdAttachHashOne =
            unsafe { std::mem::transmute(syms.base + CMD_ATTACH_HASH_ONE_OFF) };
        let map_find: CmdAttachMapFind =
            unsafe { std::mem::transmute(syms.base + CMD_ATTACH_MAP_FIND_OFF) };
        let map_ptr = unsafe {
            (chat_pane as *const u8)
                .add(CHAT_PANE_CMD_ATTACH_MAP_OFF)
                .cast::<c_void>()
        };
        let hasher_ptr = unsafe {
            (chat_pane as *const u8)
                .add(CHAT_PANE_CMD_ATTACH_HASHER_OFF)
                .cast::<c_void>()
        };
        for opt in cmd
            .options
            .iter()
            .filter(|o| o.kind == OptionKind::Attachment)
        {
            let key = CmdAttachKey {
                channel_id: channel_id_num,
                opt_cap: 0,
                opt_ptr: opt.name.as_ptr(),
                opt_len: opt.name.len(),
            };
            let hash = unsafe { hash_one(hasher_ptr, &key) };
            let found = unsafe { map_find(map_ptr, hash, &key) };
            if !found.is_null() {
                let path_buf = unsafe { &*(found.sub(0x18).cast::<PhoenixPathBuf>()) };
                if !path_buf.ptr.is_null() && path_buf.len > 0 && path_buf.len <= 4096 {
                    let slice = unsafe { std::slice::from_raw_parts(path_buf.ptr, path_buf.len) };
                    if let Ok(path_str) = std::str::from_utf8(slice) {
                        attachment_paths.insert(opt.name.clone(), PathBuf::from(path_str));
                    }
                }
            }
        }
    }

    eprintln!(
        "[workshop] slash command intercepted: /{} (channel={}, raw={:?}, attachments={})",
        cmd.name,
        channel_id,
        raw_text,
        attachment_paths.len()
    );

    let mut cx_tail = [0u8; 32];
    unsafe {
        std::ptr::copy_nonoverlapping((cx as *const u8).add(8), cx_tail.as_mut_ptr(), 32);
    }
    let entity_id = [
        u32::from_ne_bytes(cx_tail[0..4].try_into().unwrap_or([0; 4])),
        u32::from_ne_bytes(cx_tail[4..8].try_into().unwrap_or([0; 4])),
    ];

    let weak_app_cell =
        unsafe { *((app as *const u8).add(APP_WEAK_CELL_OFFSET) as *const *mut u8) };
    if weak_app_cell.is_null() || weak_app_cell as usize == usize::MAX {
        return false;
    }
    // Clone Weak<RefCell<AppCell>> (non-atomic Rc weak count at +0x08).
    unsafe {
        let weak_count = weak_app_cell.add(8).cast::<usize>();
        *weak_count = (*weak_count).saturating_add(1);
    }

    // Clear the composer immediately so the user sees the command accepted.
    let clear_composer: ClearComposer =
        unsafe { std::mem::transmute(syms.base + CLEAR_COMPOSER_OFF) };
    unsafe {
        clear_composer(chat_pane, window, cx);
    }

    // Drop the owned String argument at args + 0x00 that submit_app_command would have consumed.
    let string_drop: StringDrop = unsafe { std::mem::transmute(syms.base + STRING_DROP_OFF) };
    unsafe {
        string_drop(args.cast());
    }

    let state = Arc::new(Mutex::new(PendingState {
        done: false,
        outcome: None,
        waker: None,
    }));
    let future = Box::into_raw(Box::new(PendingCommandFuture {
        state: Arc::clone(&state),
        weak_app_cell,
        entity_id,
        cx_tail,
    }));

    // Spawn a GPUI foreground future that wakes when our worker thread completes.
    let foreground_spawn: ForegroundSpawn =
        unsafe { std::mem::transmute(syms.base + FOREGROUND_SPAWN_OFF) };
    let task_detach: TaskDetach = unsafe { std::mem::transmute(syms.base + TASK_DETACH_OFF) };
    let loc = (syms.base + STATIC_LOCATION_OFF) as *const c_void;
    let executor = unsafe {
        (app as *const u8)
            .add(APP_FG_EXECUTOR_OFFSET)
            .cast::<c_void>()
    };
    let mut task = [0u8; 16];
    unsafe {
        foreground_spawn(&mut task, executor, future.cast(), &FUTURE_VTABLE, loc);
        task_detach(&mut task, app, loc);
    }

    let raw_owned = raw_text.to_owned();
    let _ = std::thread::Builder::new()
        .name("workshop-cmd".into())
        .spawn(move || {
            let outcome = match commands::execute_command(
                &cmd,
                &channel_id,
                None,
                options,
                attachment_paths,
                &raw_owned,
            ) {
                Ok(out) => out,
                Err(err) => {
                    eprintln!("[workshop] slash command /{} failed: {err:#}", cmd.name);
                    CommandOutcome {
                        attachments: Vec::new(),
                        error: Some(err.to_string()),
                    }
                }
            };
            let waker = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.outcome = Some(outcome);
                guard.done = true;
                guard.waker.take()
            };
            if let Some(waker) = waker {
                unsafe {
                    ((*waker.vtable).wake)(waker.data);
                }
            }
        });

    true
}

unsafe extern "C" fn future_drop(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| unsafe {
        let boxed = Box::from_raw(data.cast::<PendingCommandFuture>());
        let waker = boxed
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waker
            .take();
        if let Some(waker) = waker {
            ((*waker.vtable).drop)(waker.data);
        }
        if !boxed.weak_app_cell.is_null() && boxed.weak_app_cell as usize != usize::MAX {
            let weak_count = boxed.weak_app_cell.add(8).cast::<usize>();
            if *weak_count > 1 {
                *weak_count -= 1;
            }
        }
    });
}

unsafe extern "C" fn future_poll(data: *mut c_void, cx: *mut c_void) -> PollResult {
    let result = std::panic::catch_unwind(|| unsafe {
        let fut = &mut *data.cast::<PendingCommandFuture>();
        let outcome = {
            let mut guard = fut.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.done {
                if let Some(old) = guard.waker.take() {
                    ((*old.vtable).drop)(old.data);
                }
                if !cx.is_null() {
                    let waker_ref = *(cx as *const *const PhoenixRawWaker);
                    if !waker_ref.is_null() {
                        let cloned = ((*(*waker_ref).vtable).clone)((*waker_ref).data);
                        guard.waker = Some(cloned);
                    }
                }
                return PollResult { tag: 1, payload: 0 };
            }
            guard.outcome.take()
        };

        if let Some(outcome) = outcome {
            if let Some(err) = &outcome.error {
                eprintln!("[workshop] slash command returned error: {err}");
            }
            if !outcome.attachments.is_empty() {
                for a in &outcome.attachments {
                    eprintln!(
                        "[workshop] staging command attachment {} ({}) from {}",
                        a.filename,
                        a.mime_type,
                        a.path.display()
                    );
                }
                let paths: Vec<String> = outcome
                    .attachments
                    .iter()
                    .map(|a| a.path.to_string_lossy().into_owned())
                    .collect();
                stage_on_main_thread(fut.weak_app_cell, fut.entity_id, fut.cx_tail, paths);
            }
        }
        PollResult { tag: 0, payload: 0 }
    });
    result.unwrap_or(PollResult { tag: 0, payload: 0 })
}

unsafe fn stage_on_main_thread(
    weak_app_cell: *mut u8,
    entity_id: [u32; 2],
    cx_tail: [u8; 32],
    paths: Vec<String>,
) {
    let Some(syms) = SYMBOLS.get() else {
        return;
    };
    let weak_upgrade: WeakAppUpgrade =
        unsafe { std::mem::transmute(syms.base + WEAK_APP_UPGRADE_OFF) };
    let rc_ptr = unsafe { weak_upgrade(&weak_app_cell) };
    if rc_ptr.is_null() {
        return;
    }

    let borrow_mut: AppCellBorrowMut =
        unsafe { std::mem::transmute(syms.base + APP_CELL_BORROW_MUT_OFF) };
    let guard_drop: AppGuardDrop = unsafe { std::mem::transmute(syms.base + APP_GUARD_DROP_OFF) };
    let update_entity_raw: AppUpdateEntityRaw =
        unsafe { std::mem::transmute(syms.base + APP_UPDATE_ENTITY_RAW_OFF) };
    let loc = (syms.base + STATIC_LOCATION_OFF) as *const c_void;

    let mut guard = AppGuard {
        app: std::ptr::null_mut(),
        refcell: std::ptr::null_mut(),
    };
    unsafe {
        borrow_mut(&mut guard, rc_ptr.add(0x10).cast(), loc);
    }

    if !guard.app.is_null() {
        let mut cb_data = StageCallbackData { paths, cx_tail };
        unsafe {
            update_entity_raw(
                guard.app,
                &entity_id,
                CHAT_PANE_TYPE_NAME.as_ptr(),
                CHAT_PANE_TYPE_NAME.len(),
                (&mut cb_data as *mut StageCallbackData).cast(),
                &UPDATE_VTABLE,
            );
        }
    }

    unsafe {
        guard_drop(&mut guard);
        let strong = rc_ptr.cast::<usize>();
        *strong -= 1;
        if *strong == 0 {
            let drop_slow: RcAppDropSlow = std::mem::transmute(syms.base + RC_APP_DROP_SLOW_OFF);
            drop_slow(rc_ptr);
        }
    }
}

unsafe extern "C" fn stage_callback(
    cb_data: *mut c_void,
    chat_pane: *mut c_void,
    _vtable: *const c_void,
    app: *mut c_void,
) {
    let _ = std::panic::catch_unwind(|| unsafe {
        let Some(syms) = SYMBOLS.get() else {
            return;
        };
        if cb_data.is_null() || chat_pane.is_null() || app.is_null() {
            return;
        }
        let cb = &*cb_data.cast::<StageCallbackData>();
        let path_bufs: Vec<PhoenixPathBuf> = cb
            .paths
            .iter()
            .map(|p| PhoenixPathBuf {
                cap: 0,
                ptr: p.as_ptr(),
                len: p.len(),
            })
            .collect();
        if path_bufs.is_empty() {
            return;
        }

        let read_paths: ReadPathsToStaged =
            std::mem::transmute(syms.base + READ_PATHS_TO_STAGED_OFF);
        let stage_items: ChatStageItems = std::mem::transmute(syms.base + CHAT_STAGE_ITEMS_OFF);

        let mut staged = [0u64; 3];
        read_paths(&mut staged, path_bufs.as_ptr(), path_bufs.len());
        if staged[0] == u64::MAX {
            eprintln!("[workshop] read_paths_to_staged_items returned Err");
            return;
        }

        let mut ctx_buf = ContextBuf {
            app,
            tail: cb.cx_tail,
        };
        let ok = stage_items(
            chat_pane,
            &mut staged,
            (&mut ctx_buf as *mut ContextBuf).cast(),
        );
        eprintln!(
            "[workshop] staged {} slash command attachment(s) into composer (ok={ok})",
            path_bufs.len()
        );
    });
}

struct NotifyState {
    done: bool,
    waker: Option<PhoenixRawWaker>,
}

struct PendingNotifyFuture {
    state: Arc<Mutex<NotifyState>>,
    weak_app_cell: *mut u8,
    notify: fn(*mut c_void),
}

static NOTIFY_FUTURE_VTABLE: FutureVtable = FutureVtable {
    drop_in_place: notify_future_drop,
    // size == 0 tells Phoenix's Box<dyn Future> drop wrapper NOT to call Phoenix's
    // deallocator; notify_future_drop frees the allocation via our own Box::from_raw.
    size: 0,
    align: 1,
    poll: notify_future_poll,
};

unsafe extern "C" fn notify_future_drop(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| unsafe {
        let boxed = Box::from_raw(data.cast::<PendingNotifyFuture>());
        let waker = boxed
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waker
            .take();
        if let Some(waker) = waker {
            ((*waker.vtable).drop)(waker.data);
        }
        if !boxed.weak_app_cell.is_null() && boxed.weak_app_cell as usize != usize::MAX {
            let weak_count = boxed.weak_app_cell.add(8).cast::<usize>();
            if *weak_count > 1 {
                *weak_count -= 1;
            }
        }
    });
}

unsafe extern "C" fn notify_future_poll(data: *mut c_void, cx: *mut c_void) -> PollResult {
    let result = std::panic::catch_unwind(|| unsafe {
        let fut = &mut *data.cast::<PendingNotifyFuture>();
        let done = {
            let mut guard = fut.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.done {
                if let Some(old) = guard.waker.take() {
                    ((*old.vtable).drop)(old.data);
                }
                if !cx.is_null() {
                    let waker_ref = *(cx as *const *const PhoenixRawWaker);
                    if !waker_ref.is_null() {
                        let cloned = ((*(*waker_ref).vtable).clone)((*waker_ref).data);
                        guard.waker = Some(cloned);
                    }
                }
                return PollResult { tag: 1, payload: 0 };
            }
            true
        };
        if done && let Some(syms) = SYMBOLS.get() {
            let weak_upgrade: WeakAppUpgrade =
                std::mem::transmute(syms.base + WEAK_APP_UPGRADE_OFF);
            let rc_ptr = weak_upgrade(&fut.weak_app_cell);
            if !rc_ptr.is_null() {
                let borrow_mut: AppCellBorrowMut =
                    std::mem::transmute(syms.base + APP_CELL_BORROW_MUT_OFF);
                let guard_drop: AppGuardDrop = std::mem::transmute(syms.base + APP_GUARD_DROP_OFF);
                let loc = (syms.base + STATIC_LOCATION_OFF) as *const c_void;
                let mut guard = AppGuard {
                    app: std::ptr::null_mut(),
                    refcell: std::ptr::null_mut(),
                };
                borrow_mut(&mut guard, rc_ptr.add(0x10).cast(), loc);
                if !guard.app.is_null() {
                    (fut.notify)(guard.app);
                }
                guard_drop(&mut guard);
                let strong = rc_ptr.cast::<usize>();
                *strong -= 1;
                if *strong == 0 {
                    let drop_slow: RcAppDropSlow =
                        std::mem::transmute(syms.base + RC_APP_DROP_SLOW_OFF);
                    drop_slow(rc_ptr);
                }
            }
        }
        PollResult { tag: 0, payload: 0 }
    });
    result.unwrap_or(PollResult { tag: 0, payload: 0 })
}

/// Runs `work` on a background thread and wakes GPUI's main thread to notify `ShellProfileModal`.
pub fn spawn_background_and_notify_profile(app: *mut c_void, work: impl FnOnce() + Send + 'static) {
    spawn_background_and_notify(app, crate::settings::widgets::notify_profile, work);
}

pub(crate) fn spawn_background_and_notify(
    app: *mut c_void,
    notify: fn(*mut c_void),
    work: impl FnOnce() + Send + 'static,
) {
    let Some(syms) = SYMBOLS.get() else {
        let _ = std::thread::Builder::new()
            .name("workshop-profile".into())
            .spawn(work);
        return;
    };
    if app.is_null() {
        let _ = std::thread::Builder::new()
            .name("workshop-profile".into())
            .spawn(work);
        return;
    }
    let weak_app_cell =
        unsafe { *((app as *const u8).add(APP_WEAK_CELL_OFFSET) as *const *mut u8) };
    if weak_app_cell.is_null() || weak_app_cell as usize == usize::MAX {
        let _ = std::thread::Builder::new()
            .name("workshop-profile".into())
            .spawn(work);
        return;
    }
    unsafe {
        let weak_count = weak_app_cell.add(8).cast::<usize>();
        *weak_count = (*weak_count).saturating_add(1);
    }

    let state = Arc::new(Mutex::new(NotifyState {
        done: false,
        waker: None,
    }));
    let future = Box::into_raw(Box::new(PendingNotifyFuture {
        state: Arc::clone(&state),
        weak_app_cell,
        notify,
    }));

    let foreground_spawn: ForegroundSpawn =
        unsafe { std::mem::transmute(syms.base + FOREGROUND_SPAWN_OFF) };
    let task_detach: TaskDetach = unsafe { std::mem::transmute(syms.base + TASK_DETACH_OFF) };
    let loc = (syms.base + STATIC_LOCATION_OFF) as *const c_void;
    let executor = unsafe {
        (app as *const u8)
            .add(APP_FG_EXECUTOR_OFFSET)
            .cast::<c_void>()
    };
    let mut task = [0u8; 16];
    unsafe {
        foreground_spawn(
            &mut task,
            executor,
            future.cast(),
            &NOTIFY_FUTURE_VTABLE,
            loc,
        );
        task_detach(&mut task, app, loc);
    }

    let _ = std::thread::Builder::new()
        .name("workshop-profile".into())
        .spawn(move || {
            work();
            let waker = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.done = true;
                guard.waker.take()
            };
            if let Some(waker) = waker {
                unsafe {
                    ((*waker.vtable).wake)(waker.data);
                }
            }
        });
}
