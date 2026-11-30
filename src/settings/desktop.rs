use super::{
    config,
    widgets::{self, Any, BtnSize, BtnVariant, Text},
};
use anyhow::{Context, Result, bail};
use phoenix_hook::{image::Image, pattern::Pattern, x86};
use phoenix_sigs::desktop;
use std::{
    ffi::c_void,
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Settings,
    Versions,
}

struct UiState {
    filter: Filter,
    selected_plugin: Option<(usize, DetailTab)>,
}

static UI_STATE: Mutex<UiState> = Mutex::new(UiState {
    filter: Filter::All,
    selected_plugin: None,
});

const REVIEWDB_LOGIN: u64 = 21;
const REVIEWDB_CONNECT: u64 = 22;
const REVIEWDB_CANCEL: u64 = 23;
const REVIEWDB_USE_TOKEN: u64 = 24;

struct ReviewDbLogin {
    open: bool,
    pending: bool,
    token: String,
    notice: Option<crate::profiles::tabs::TabNotice>,
}

static REVIEWDB: Mutex<ReviewDbLogin> = Mutex::new(ReviewDbLogin {
    open: false,
    pending: false,
    token: String::new(),
    notice: None,
});

fn authorize_reviewdb() -> Result<String> {
    use std::{
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixStream},
        path::PathBuf,
        time::Duration,
    };

    fn send(socket: &mut UnixStream, opcode: u32, body: &[u8]) -> Result<()> {
        socket.write_all(&opcode.to_le_bytes())?;
        socket.write_all(&(body.len() as u32).to_le_bytes())?;
        socket.write_all(body)?;
        Ok(())
    }

    fn receive(socket: &mut UnixStream) -> Result<serde_json::Value> {
        loop {
            let mut header = [0; 8];
            socket.read_exact(&mut header)?;
            let opcode = u32::from_le_bytes(header[..4].try_into()?);
            let length = u32::from_le_bytes(header[4..].try_into()?) as usize;
            anyhow::ensure!(length <= 64 * 1024, "Discord RPC response is too large");
            let mut body = vec![0; length];
            socket.read_exact(&mut body)?;
            match opcode {
                1 => return Ok(serde_json::from_slice(&body)?),
                3 => send(socket, 4, &body)?,
                _ => bail!("Discord closed the authorization request"),
            }
        }
    }

    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let mut socket = runtime
        .into_iter()
        .chain([std::env::temp_dir()])
        .flat_map(|dir| (0..10).map(move |index| dir.join(format!("discord-ipc-{index}"))))
        .filter_map(|path| UnixStream::connect(path).ok())
        .find(|socket| {
            // Another Discord installation may own discord-ipc-0.
            let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
            let mut length = size_of::<libc::ucred>() as libc::socklen_t;
            let status = unsafe {
                libc::getsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut credentials as *mut libc::ucred).cast(),
                    &mut length,
                )
            };
            status == 0 && credentials.pid as u32 == std::process::id()
        })
        .context("Phoenix's Discord RPC socket is unavailable")?;

    const CLIENT_ID: &str = "915703782174752809";
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let hello = serde_json::json!({ "v": 1, "client_id": CLIENT_ID });
    send(&mut socket, 0, &serde_json::to_vec(&hello)?)?;
    anyhow::ensure!(
        receive(&mut socket)?["evt"] == "READY",
        "Discord RPC is unavailable"
    );

    socket.set_read_timeout(Some(Duration::from_secs(120)))?;
    let request = serde_json::json!({
        "cmd": "AUTHORIZE",
        "nonce": "workshop-reviewdb",
        "args": { "client_id": CLIENT_ID, "scopes": ["identify"] },
    });
    send(&mut socket, 1, &serde_json::to_vec(&request)?)?;
    loop {
        let reply = receive(&mut socket)?;
        if reply["cmd"] == "AUTHORIZE" && reply["nonce"] == "workshop-reviewdb" {
            let code = reply["data"]["code"].as_str().filter(|code| {
                !code.is_empty()
                    && code.len() <= 512
                    && code
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            });
            anyhow::ensure!(
                reply["evt"] != "ERROR",
                "Discord authorization was canceled or declined"
            );
            return Ok(code
                .context("Discord returned no valid authorization code")?
                .to_owned());
        }
    }
}

fn exchange_reviewdb_code(code: &str, account: &str) -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    // Pass the URL through stdin so the OAuth code stays out of process arguments.
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--config",
            "-",
            "--silent",
            "--proto",
            "=https",
            "--max-time",
            "20",
            "--max-filesize",
            "65536",
            "--write-out",
            "\n%{http_code}",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start the ReviewDB exchange")?;
    let mut stdin = child
        .stdin
        .take()
        .context("ReviewDB exchange input is unavailable")?;
    let written = writeln!(
        stdin,
        "url = \"https://manti.vendicated.dev/api/reviewdb/auth?code={code}&returnType=json&clientMod=fairecord\""
    );
    drop(stdin);
    let output = child
        .wait_with_output()
        .context("Could not reach ReviewDB")?;
    anyhow::ensure!(
        written.is_ok() && output.status.success(),
        "Could not reach ReviewDB"
    );
    let split = output
        .stdout
        .iter()
        .rposition(|&byte| byte == b'\n')
        .context("ReviewDB returned an invalid response")?;
    let body = &output.stdout[..split];
    let status = &output.stdout[split + 1..];
    let reply: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| anyhow::anyhow!("ReviewDB returned an invalid response"))?;
    anyhow::ensure!(
        status.starts_with(b"2") && reply["success"] == true,
        "ReviewDB rejected the desktop authorization code"
    );
    let token = reply["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .context("ReviewDB did not return a session")?;
    anyhow::ensure!(
        crate::plugins::context::current_user()["id"] == account,
        "The active Discord account changed"
    );
    let view = crate::profiles::tabs::run_action(
        "reviewdb",
        "reviews",
        "",
        "set_token",
        serde_json::json!({ "token": token }),
    )
    .map_err(|_| anyhow::anyhow!("Could not verify the ReviewDB session"))?;
    anyhow::ensure!(
        !view.auth_required && view.notice.as_ref().is_some_and(|notice| !notice.error),
        "Could not verify the ReviewDB session"
    );
    crate::profiles::tabs::invalidate_plugin("reviewdb");
    Ok(())
}

fn open_reviewdb_consent(app: *mut c_void) {
    let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
    if login.pending {
        return;
    }
    login.pending = true;
    login.notice = None;
    drop(login);

    crate::commands::desktop::spawn_background_and_notify(app, widgets::notify_settings, || {
        let result = (|| -> Result<()> {
            let current = crate::plugins::context::current_user();
            let account = current["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("Workshop could not identify your Discord account")?;
            let code = authorize_reviewdb()?;
            exchange_reviewdb_code(&code, account)
        })();
        let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
        login.pending = false;
        login.notice = Some(crate::profiles::tabs::TabNotice {
            text: match &result {
                Ok(()) => "Signed in to ReviewDB.".into(),
                Err(error) => format!("Could not sign in to ReviewDB. {error}."),
            },
            error: result.is_err(),
        });
    });
}

fn close_reviewdb_login() {
    let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
    login.open = false;
    login.token.clear();
    widgets::clear_text_input(widgets::REVIEWDB_SETTINGS_SLOT);
}

fn connect_reviewdb(app: *mut c_void) {
    let token = {
        let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
        if !login.open || login.pending {
            return;
        }
        login.pending = true;
        login.notice = None;
        std::mem::take(&mut login.token)
    };
    widgets::clear_text_input(widgets::REVIEWDB_SETTINGS_SLOT);
    crate::commands::desktop::spawn_background_and_notify(
        app,
        widgets::notify_settings,
        move || {
            let result = crate::profiles::tabs::run_action(
                "reviewdb",
                "reviews",
                "",
                "set_token",
                serde_json::json!({ "token": token }),
            );
            let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
            login.pending = false;
            login.notice = match result {
                Ok(view) => {
                    if !view.auth_required
                        && view.notice.as_ref().is_some_and(|notice| !notice.error)
                    {
                        login.open = false;
                        crate::profiles::tabs::invalidate_plugin("reviewdb");
                    }
                    view.notice
                }
                Err(_) => Some(crate::profiles::tabs::TabNotice {
                    text: "Could not connect to ReviewDB. Try again.".into(),
                    error: true,
                }),
            };
        },
    );
}

fn render_reviewdb_login(
    mut card: widgets::Div,
    window: *mut c_void,
    cx: *mut c_void,
) -> widgets::Div {
    let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
    if login.open {
        card = widgets::push(
            card,
            widgets::text(
                "Connect ReviewDB",
                "Enter a ReviewDB-issued token for the Discord account you're using.",
            ),
        );
    } else {
        let row = widgets::push(
            widgets::row_between(8.0),
            widgets::text("ReviewDB account", "Connect to post and vote on reviews."),
        );
        let row = widgets::push_button(
            row,
            "workshop-reviewdb-login",
            "Log in with Discord",
            BtnVariant::Primary,
            BtnSize::Small,
            REVIEWDB_LOGIN,
        );
        card = widgets::push(
            card,
            widgets::push_button(
                row,
                "workshop-reviewdb-use-token",
                "Use a token",
                BtnVariant::Secondary,
                BtnSize::Small,
                REVIEWDB_USE_TOKEN,
            ),
        );
    }
    if login.pending {
        let message = if login.open {
            "Checking your ReviewDB token…"
        } else {
            "Waiting for Discord authorization…"
        };
        return widgets::push(card, widgets::text("", message));
    }
    if let Some(notice) = &login.notice {
        card = widgets::push(card, widgets::text("", &notice.text));
    }
    if login.open {
        let (field, input) = widgets::text_input_slot(
            widgets::REVIEWDB_SETTINGS_SLOT,
            "workshop-reviewdb-token",
            "ReviewDB-issued token",
            window,
            cx,
        );
        login.token = input;
        card = widgets::push(card, field);
        let controls = widgets::push_button(
            widgets::row_auto(8.0),
            "workshop-reviewdb-connect",
            "Connect",
            BtnVariant::Primary,
            BtnSize::Small,
            REVIEWDB_CONNECT,
        );
        let controls = widgets::push_button(
            controls,
            "workshop-reviewdb-cancel",
            "Cancel",
            BtnVariant::Secondary,
            BtnSize::Small,
            REVIEWDB_CANCEL,
        );
        card = widgets::push(card, controls);
    }
    card
}

pub(crate) fn on_select(group: u64, value: &str) {
    if group == 1 {
        let next = match value {
            "enabled" => Filter::Enabled,
            "disabled" => Filter::Disabled,
            _ => Filter::All,
        };
        UI_STATE.lock().unwrap_or_else(|e| e.into_inner()).filter = next;
    }
}

pub(crate) fn on_button(action: u64, app: *mut c_void) {
    if matches!(action, 20 | 1000..=2999) {
        close_reviewdb_login();
    }
    match action {
        REVIEWDB_LOGIN => open_reviewdb_consent(app),
        REVIEWDB_USE_TOKEN => {
            let mut login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
            if !login.pending {
                login.open = true;
                login.notice = None;
            }
        }
        REVIEWDB_CONNECT => connect_reviewdb(app),
        REVIEWDB_CANCEL => close_reviewdb_login(),
        1 => {
            let _ = config::set_all_plugins(false);
        }
        2 => {
            let _ = config::set_all_plugins(true);
        }
        3 => crate::plugins::registry::refresh(),
        4 => {
            let _ = std::process::Command::new("xdg-open")
                .arg("https://github.com/workshop-client/workshop-client")
                .spawn();
        }
        5 => {
            let dir = config::data_dir();
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
        20 => {
            UI_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .selected_plugin = None;
        }
        1000..=1999 => {
            crate::plugins::registry::ensure_loaded();
            UI_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .selected_plugin = Some(((action - 1000) as usize, DetailTab::Versions));
        }
        2000..=2999 => {
            UI_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .selected_plugin = Some(((action - 2000) as usize, DetailTab::Settings));
        }
        100_000.. => {
            let rel = action - 100_000;
            let plugin_idx = (rel / 1000) as usize;
            let ver_idx = (rel % 1000) as usize;
            if let Some(plugin) = crate::plugins::catalog::list().get(plugin_idx) {
                let versions = crate::plugins::registry::versions_for(&plugin.id, &plugin.version);
                if let Some(target) = versions.into_iter().nth(ver_idx) {
                    crate::plugins::registry::switch_version(&plugin.id, &plugin.version, target);
                }
            }
        }
        _ => {}
    }
}
const WORKSHOP: u8 = 30;
const PLUGINS: u8 = 31;
type Section = unsafe extern "C" fn(
    *mut Any,
    *mut u8,
    *mut c_void,
    *const c_void,
    *mut c_void,
    *mut c_void,
) -> *mut Any;
type Label = unsafe extern "C" fn(*mut Text, u8) -> *mut Text;
type Descriptor = unsafe extern "C" fn(*mut u8, *mut u8, u8, *mut c_void, *mut c_void) -> *mut u8;
type Select = unsafe extern "C" fn(*mut u8, u8, *mut c_void);
type Visible = unsafe extern "C" fn(u8, *mut c_void, *mut c_void) -> u8;
type BuildVersionInfo = unsafe extern "C" fn(
    *mut VersionInfo,
    *const c_void,
    *const u8,
    usize,
    *const u8,
    usize,
) -> *mut VersionInfo;
type PhoenixStringFrom =
    unsafe extern "C" fn(*mut PhoenixString, *const u8, usize) -> *mut PhoenixString;
type PhoenixStringPush = unsafe extern "C" fn(*mut PhoenixString, *const u8, usize);

#[repr(C)]
struct PhoenixString {
    cap: usize,
    ptr: *mut u8,
    len: usize,
}

#[repr(C)]
struct VersionInfo {
    primary_line: PhoenixString,
    copy_text: PhoenixString,
    host_line: PhoenixString,
    override_line: PhoenixString,
}

const BUILD_VERSION_INFO_OFF: usize = 0x1611_ea4d;
const PHOENIX_STRING_FROM_OFF: usize = 0x093b_0480;
const PHOENIX_STRING_PUSH_OFF: usize = 0x095a_f399;
const PAGE_ICON_FUNC_OFF: usize = 0x0957_98eb;
const PAGE_ICON_TABLE_OFF: usize = 0x0293_3948;
const ICON_SETTINGS_COG: u16 = 547;
const ICON_WRENCH: u16 = 695;
const VERSION_INFO_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x70,
];

struct FooterVersionHooks {
    orig: BuildVersionInfo,
    string_from: PhoenixStringFrom,
    string_push: PhoenixStringPush,
}

static SECTION: OnceLock<Section> = OnceLock::new();
static LABEL: OnceLock<Label> = OnceLock::new();
static DESCRIPTOR: OnceLock<Descriptor> = OnceLock::new();
static SELECT: OnceLock<Select> = OnceLock::new();
static VISIBLE: OnceLock<Visible> = OnceLock::new();
static FOOTER_VERSION: OnceLock<FooterVersionHooks> = OnceLock::new();
static PAGE_OFFSET: OnceLock<usize> = OnceLock::new();
fn custom(page: u8) -> bool {
    page == WORKSHOP || page == PLUGINS
}

/// Install before Phoenix main. Strict build identity remains required while
/// Workshop's extra page IDs and native ABI are experimental.
pub fn install() -> Result<()> {
    crate::phoenix::access::supported_build()?;
    let image = unsafe { Image::loaded() }
        .into_iter()
        .find(|image| image.file_name() == "discord-phoenix")
        .context("Phoenix image missing")?;
    let section = desktop::settings_section(&image).map_err(anyhow::Error::msg)?;
    let (_, section_end) = image
        .function_bounds(section.func)
        .context("section bounds")?;
    let (root, end) = image
        .function_bounds(section_end)
        .context("settings host bounds")?;
    let code = image.read(root, end - root).context("settings host code")?;
    let one = |pattern: Pattern| -> Result<usize> {
        let matches = pattern.find_in(code);
        if matches.len() != 1 {
            bail!("settings host pattern has {} matches", matches.len());
        }
        Ok(root + matches[0])
    };
    let table_load = one(Pattern::new("48 8D 0D ?? ?? ?? ?? 49 8B 44 0C F0"))?;
    let table_load2 = one(Pattern::new("48 8D 05 ?? ?? ?? ?? 49 8D 34 04 48 83 C6 C0"))?;
    let limit = one(Pattern::new("49 81 FC C0 01 00 00"))?;
    let relative = |at: usize| -> Result<usize> {
        let displacement = i32::from_le_bytes(
            image
                .read(at + 3, 4)
                .context("table displacement")?
                .try_into()?,
        );
        Ok((at + 7).wrapping_add_signed(displacement as isize))
    };
    let table = relative(table_load)?;
    if relative(table_load2)? != table {
        bail!("settings category table references disagree");
    }
    let old = image
        .read(table, 6 * 64)
        .context("settings category table")?;
    let pages = image
        .read_usize(table + 5 * 64 + 48)
        .context("utility pages")?;
    if image.read(pages, 2) != Some(&[16, 24]) {
        bail!("utility category layout changed");
    }
    let labels = desktop::settings_label_parts(&image).map_err(anyhow::Error::msg)?;
    let label_site = image
        .rip_refs(labels.id..labels.id + 1)
        .into_iter()
        .map(|(site, _)| site)
        .filter(|&site| image.is_code(site))
        .collect::<Vec<_>>();
    if label_site.len() != 1 {
        bail!("page label function is ambiguous");
    }
    let label = image
        .function_bounds(label_site[0])
        .context("label function bounds")?
        .0;
    let descriptor = unique(
        &image,
        Pattern::new(
            "55 41 57 41 56 41 55 41 54 53 48 81 EC ?? ?? ?? ?? 49 89 FC 0F B6 C2 6A FF 41 5D 6A 20 5B FF C8 83 F8 1C",
        ),
    )?;
    let select = unique(
        &image,
        Pattern::new(
            "41 57 41 56 53 48 89 D3 49 89 FE 40 88 B7 ?? ?? ?? ?? C6 87 ?? ?? ?? ?? 00 C6 87 ?? ?? ?? ?? 01",
        ),
    )?;
    let visibility = desktop::settings_visibility(&image).map_err(anyhow::Error::msg)? - 11;
    widgets::locate(&image, section.func)?;
    PAGE_OFFSET
        .set(section.page_offset)
        .map_err(|_| anyhow::anyhow!("settings installed twice"))?;
    // A nearby immutable copy preserves all existing categories and adds ours.
    let memory = nearby(root, 4096)?;
    unsafe {
        std::ptr::copy_nonoverlapping(old.as_ptr(), memory as *mut u8, old.len());
        let words = (memory + old.len()) as *mut usize;
        let title = "Workshop Settings";
        let key = "WORKSHOP_SETTINGS";
        let page_list = memory + 7 * 64;
        (page_list as *mut [u8; 2]).write([WORKSHOP, PLUGINS]);
        for (i, value) in [
            0,
            key.as_ptr() as usize,
            key.len(),
            title.as_ptr() as usize,
            title.len(),
            0,
            page_list,
            2,
        ]
        .into_iter()
        .enumerate()
        {
            words.add(i).write(value);
        }
        // The startup hook consumes each original function's complete instructions.
        LABEL
            .set(std::mem::transmute::<usize, Label>(hook(
                &image,
                label,
                label_detour as *const () as usize,
            )?))
            .ok();
        DESCRIPTOR
            .set(std::mem::transmute::<usize, Descriptor>(hook(
                &image,
                descriptor,
                descriptor_detour as *const () as usize,
            )?))
            .ok();
        SELECT
            .set(std::mem::transmute::<usize, Select>(hook(
                &image,
                select,
                select_detour as *const () as usize,
            )?))
            .ok();
        VISIBLE
            .set(std::mem::transmute::<usize, Visible>(hook(
                &image,
                visibility,
                visible_detour as *const () as usize,
            )?))
            .ok();
        SECTION
            .set(std::mem::transmute::<usize, Section>(hook(
                &image,
                section.func,
                section_detour as *const () as usize,
            )?))
            .ok();
        if let Some(base) = section.func.checked_sub(0x0957_f6f0) {
            let version_addr = base + BUILD_VERSION_INFO_OFF;
            if image.read(version_addr, VERSION_INFO_PROLOGUE.len()) == Some(VERSION_INFO_PROLOGUE)
                && let Ok(orig) = hook(
                    &image,
                    version_addr,
                    version_info_detour as *const () as usize,
                )
            {
                let _ = FOOTER_VERSION.set(FooterVersionHooks {
                    orig: std::mem::transmute::<usize, BuildVersionInfo>(orig),
                    string_from: std::mem::transmute::<usize, PhoenixStringFrom>(
                        base + PHOENIX_STRING_FROM_OFF,
                    ),
                    string_push: std::mem::transmute::<usize, PhoenixStringPush>(
                        base + PHOENIX_STRING_PUSH_OFF,
                    ),
                });
            }

            // Extend the settings page icon lookup table (30 built-in pages -> 32 with Workshop & Plugins List).
            let icon_fn = base + PAGE_ICON_FUNC_OFF;
            let icon_lea = icon_fn + 4;
            if let Some(code) = image.read(icon_fn, 16)
                && code[..7] == [0x40, 0x0f, 0xb6, 0xc7, 0x48, 0x8d, 0x0d]
                && code[11..16] == [0x0f, 0xb7, 0x04, 0x41, 0xc3]
                && let Some(orig_icons) = image.read(base + PAGE_ICON_TABLE_OFF, 30 * 2)
            {
                let icon_table = memory + 0x200;
                std::ptr::copy_nonoverlapping(
                    orig_icons.as_ptr(),
                    icon_table as *mut u8,
                    orig_icons.len(),
                );
                let entries = icon_table as *mut u16;
                entries.add(WORKSHOP as usize).write(ICON_SETTINGS_COG);
                entries.add(PLUGINS as usize).write(ICON_WRENCH);
                if let Ok(disp) = i32::try_from(icon_table as isize - (icon_lea + 7) as isize) {
                    let _ = image.write_code(icon_lea + 3, &disp.to_le_bytes());
                }
            }
        }
        for at in [table_load, table_load2] {
            let disp = i32::try_from(memory as isize - (at + 7) as isize)?;
            image.write_code(at + 3, &disp.to_le_bytes())?;
        }
        image.write_code(limit + 3, &0x200u32.to_le_bytes())?;
        if libc::mprotect(memory as *mut _, 4096, libc::PROT_READ) != 0 {
            bail!(
                "protecting category table: {}",
                std::io::Error::last_os_error()
            );
        }
    }
    Ok(())
}
fn unique(image: &Image<'_>, pattern: Pattern) -> Result<usize> {
    let matches = image.scan(pattern);
    if let [address] = matches.as_slice() {
        Ok(*address)
    } else {
        bail!("native settings function has {} matches", matches.len())
    }
}
fn nearby(address: usize, len: usize) -> Result<usize> {
    for distance in (0x2000_0000..0x6000_0000).step_by(0x100_0000) {
        let hint = (address + distance) & !4095;
        let memory = unsafe {
            libc::mmap(
                hint as *mut _,
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        if memory != libc::MAP_FAILED {
            return Ok(memory as usize);
        }
    }
    bail!("no nearby memory for settings categories")
}
/// Twelve-byte absolute entry jump, with a checked relocatable trampoline.
/// Called exclusively from the loader before the affected functions execute.
unsafe fn hook(image: &Image<'static>, address: usize, detour: usize) -> Result<usize> {
    let bytes = image.read(address, 32).context("hook code")?;
    let count = (12..=32)
        .find(|&n| x86::relocatable(&bytes[..n], address))
        .context("settings prologue cannot relocate")?;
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
        bail!("allocating native trampoline");
    }
    let mut original = bytes[..count].to_vec();
    original.extend([0xff, 0x25, 0, 0, 0, 0]);
    original.extend((address + count).to_le_bytes());
    unsafe {
        std::ptr::copy_nonoverlapping(original.as_ptr(), memory.cast::<u8>(), original.len());
        if libc::mprotect(memory, 4096, libc::PROT_READ | libc::PROT_EXEC) != 0 {
            libc::munmap(memory, 4096);
            bail!("protecting native trampoline");
        }
        let mut jump = vec![0x48, 0xb8];
        jump.extend(detour.to_le_bytes());
        jump.extend([0xff, 0xe0]);
        jump.resize(count, 0x90);
        image.write_code(address, &jump)?;
    }
    Ok(memory as usize)
}
unsafe extern "C" fn version_info_detour(
    out: *mut VersionInfo,
    store: *const c_void,
    sha_ptr: *const u8,
    sha_len: usize,
    os_ptr: *const u8,
    os_len: usize,
) -> *mut VersionInfo {
    let hooks = FOOTER_VERSION.get().unwrap();
    let res = unsafe { (hooks.orig)(out, store, sha_ptr, sha_len, os_ptr, os_len) };
    let _ = std::panic::catch_unwind(|| unsafe {
        if res.is_null() {
            return;
        }
        let line = concat!(
            "Workshop ",
            env!("CARGO_PKG_VERSION"),
            " (",
            env!("WORKSHOP_GIT_HASH"),
            ")"
        );
        let nl_line = concat!(
            "\nWorkshop ",
            env!("CARGO_PKG_VERSION"),
            " (",
            env!("WORKSHOP_GIT_HASH"),
            ")"
        );
        let info = &mut *res;
        if info.override_line.cap == usize::MAX {
            (hooks.string_from)(&mut info.override_line, line.as_ptr(), line.len());
        } else {
            (hooks.string_push)(&mut info.override_line, nl_line.as_ptr(), nl_line.len());
        }
        (hooks.string_push)(&mut info.copy_text, nl_line.as_ptr(), nl_line.len());
    });
    res
}

unsafe extern "C" fn label_detour(out: *mut Text, page: u8) -> *mut Text {
    if custom(page) {
        unsafe {
            out.write(Text::new(if page == WORKSHOP {
                "Workshop"
            } else {
                "Plugins List"
            }));
        }
        out
    } else {
        unsafe { LABEL.get().unwrap()(out, page) }
    }
}
unsafe extern "C" fn descriptor_detour(
    out: *mut u8,
    state: *mut u8,
    page: u8,
    account: *mut c_void,
    cx: *mut c_void,
) -> *mut u8 {
    let result = unsafe {
        DESCRIPTOR.get().unwrap()(
            out,
            state,
            if custom(page) { 24 } else { page },
            account,
            cx,
        )
    };
    if custom(page) {
        let id = if page == WORKSHOP {
            "workshop-client-settings"
        } else {
            "workshop-client-plugins"
        };
        unsafe {
            out.add(16)
                .cast::<usize>()
                .write_unaligned(id.as_ptr() as usize);
            out.add(24).cast::<usize>().write_unaligned(id.len());
        }
    }
    result
}
unsafe extern "C" fn select_detour(state: *mut u8, page: u8, cx: *mut c_void) {
    unsafe {
        SELECT.get().unwrap()(state, if custom(page) { 24 } else { page }, cx);
        if custom(page) {
            state.add(*PAGE_OFFSET.get().unwrap()).write(page);
        }
    }
}
unsafe extern "C" fn visible_detour(page: u8, a: *mut c_void, b: *mut c_void) -> u8 {
    if custom(page) {
        1
    } else {
        unsafe { VISIBLE.get().unwrap()(page, a, b) }
    }
}
unsafe extern "C" fn section_detour(
    out: *mut Any,
    state: *mut u8,
    data: *mut c_void,
    vtable: *const c_void,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut Any {
    widgets::set_settings_entity(cx);
    let page = unsafe { *state.add(*PAGE_OFFSET.get().unwrap()) };
    if custom(page) {
        let rendered = std::panic::catch_unwind(|| render(page, out, window, cx));
        if rendered.is_ok() {
            return out;
        }
        // Do not feed Workshop's custom page IDs into Phoenix's section switch.
        unsafe {
            state.add(*PAGE_OFFSET.get().unwrap()).write(24);
        }
    }
    unsafe { SECTION.get().unwrap()(out, state, data, vtable, window, cx) }
}
fn render(page: u8, out: *mut Any, window: *mut c_void, cx: *mut c_void) {
    let config = config::get();
    let mut root = widgets::stack();
    if page == WORKSHOP {
        crate::plugins::registry::ensure_loaded();
        let plugins = crate::plugins::catalog::list();
        let enabled_count = plugins
            .iter()
            .filter(|plugin| crate::plugins::catalog::enabled(plugin, &config))
            .count();

        // Nitro / Equicord inspired hero banner
        let mut hero = widgets::hero_banner();
        hero = widgets::push(
            hero,
            widgets::text(
                "Workshop Client",
                "Open-source WebAssembly plugin mod for Discord Phoenix (Linux & Android). Plugins are sandboxed and built from source.",
            ),
        );
        let mut hero_actions = widgets::row(8.0);
        hero_actions = widgets::push_button(
            hero_actions,
            "workshop-open-github",
            "GitHub Repository",
            BtnVariant::Primary,
            BtnSize::Small,
            4,
        );
        hero_actions = widgets::push_button(
            hero_actions,
            "workshop-check-updates",
            "Check Plugin Updates",
            BtnVariant::Secondary,
            BtnSize::Small,
            3,
        );
        hero = widgets::push(hero, hero_actions);
        root = widgets::push(root, hero);

        // Secondary info/status banner (Equicord contributor/info card style)
        let registry_summary = match crate::plugins::registry::state() {
            crate::plugins::registry::CatalogState::Idle
            | crate::plugins::registry::CatalogState::Loading => "Loading catalog…".to_owned(),
            crate::plugins::registry::CatalogState::Ready(index) => {
                let versions: usize = index.plugins.iter().map(|p| p.versions.len()).sum();
                format!("{} package(s), {versions} version(s)", index.plugins.len())
            }
            crate::plugins::registry::CatalogState::Error => "Offline (bundled)".to_owned(),
        };
        let mut info = widgets::accent_banner();
        info = widgets::push(
            info,
            widgets::action_row(
                "workshop-open-data",
                concat!(
                    "Workshop Client v",
                    env!("CARGO_PKG_VERSION"),
                    " (",
                    env!("WORKSHOP_GIT_HASH"),
                    ")  •  wasmi WASM Runtime"
                ),
                &format!(
                    "Enabled plugins: {enabled_count} of {}  •  Registry: {registry_summary}",
                    plugins.len()
                ),
                "Open Data Folder",
                BtnVariant::Secondary,
                BtnSize::Small,
                5,
            ),
        );
        root = widgets::push(root, info);

        // Client settings in a native Connections-style card
        let mut settings_card = widgets::panel();
        settings_card = widgets::push(
            settings_card,
            widgets::text(
                "Client Settings",
                "Changes below take effect after restarting Discord Phoenix.",
            ),
        );
        for (id, title, description, on, index) in [
            (
                "workshop-enable-plugins",
                "Enable plugins",
                "Run enabled WebAssembly plugins when Phoenix starts.",
                config.plugins_enabled,
                0,
            ),
            (
                "workshop-plugin-logging",
                "Plugin logging",
                "Write plugin messages to the Workshop log and terminal.",
                config.plugin_logging,
                1,
            ),
            (
                "workshop-access-override",
                "Skip the client access screen",
                "Open Phoenix past its local account-availability screen.",
                config.access_override,
                2,
            ),
        ] {
            settings_card = widgets::push(
                settings_card,
                widgets::toggle(id, title, description, on, index),
            );
        }
        root = widgets::push(root, settings_card);
    } else {
        crate::plugins::registry::ensure_loaded();
        let (filter, selected) = {
            let ui = UI_STATE.lock().unwrap_or_else(|e| e.into_inner());
            (ui.filter, ui.selected_plugin)
        };
        if let Some((plugin_idx, tab)) = selected
            && let Some(plugin) = crate::plugins::catalog::list().get(plugin_idx)
        {
            root = render_plugin_detail(root, &config, plugin_idx, plugin, tab, window, cx);
        } else {
            root = render_plugin_grid(root, &config, filter, window, cx);
        }
    }

    unsafe {
        widgets::finish(root, out);
    }
}

fn render_plugin_grid(
    mut root: widgets::Div,
    config: &config::Config,
    filter: Filter,
    window: *mut c_void,
    cx: *mut c_void,
) -> widgets::Div {
    let plugins = crate::plugins::catalog::list();
    let enabled_count = plugins
        .iter()
        .filter(|plugin| crate::plugins::catalog::enabled(plugin, config))
        .count();

    // Top Plugin Management card with Disable/Enable All Plugins button
    let mut header = widgets::panel();
    let (all_label, all_variant, all_action) = if enabled_count > 0 {
        ("Disable All Plugins", BtnVariant::Critical, 1)
    } else {
        ("Enable All Plugins", BtnVariant::Primary, 2)
    };
    header = widgets::push(
        header,
        widgets::action_row(
            "workshop-toggle-all",
            "Plugin Management",
            &format!(
                "Enabled: {enabled_count}  •  Total: {}  •  Click Settings or Versions on any plugin.",
                plugins.len()
            ),
            all_label,
            all_variant,
            BtnSize::Small,
            all_action,
        ),
    );
    root = widgets::push(root, header);

    // Filters section: native Phoenix SearchBar + native floating ManaSelect dropdown
    let mut filters_card = widgets::panel();
    filters_card = widgets::push(
        filters_card,
        widgets::text("Filters", "Search plugins or filter by status."),
    );

    let (search_div, search_query) = widgets::plugin_search_bar(
        "workshop-plugin-search",
        "Search for a plugin...",
        window,
        cx,
    );
    filters_card = widgets::push(filters_card, search_div);

    let current_value = match filter {
        Filter::All => "all",
        Filter::Enabled => "enabled",
        Filter::Disabled => "disabled",
    };
    let mut drop_row = widgets::row_between(12.0);
    drop_row = widgets::push(
        drop_row,
        widgets::select(
            "workshop-filter-select",
            &[
                ("all", "Show All"),
                ("enabled", "Show Enabled"),
                ("disabled", "Show Disabled"),
            ],
            current_value,
            1,
            Some(260.0),
        ),
    );
    drop_row = widgets::push_button(
        drop_row,
        "workshop-refresh-catalog",
        "Refresh Catalog",
        BtnVariant::Secondary,
        BtnSize::Small,
        3,
    );
    filters_card = widgets::push(filters_card, drop_row);
    root = widgets::push(root, filters_card);

    if !config.plugins_enabled {
        let mut paused = widgets::accent_banner();
        paused = widgets::push(
            paused,
            widgets::text(
                "Plugins are paused",
                "Turn on Enable plugins in the Workshop tab to run your enabled plugins.",
            ),
        );
        root = widgets::push(root, paused);
    }

    let query_lower = search_query.to_lowercase();
    let visible: Vec<(usize, &crate::plugins::catalog::Plugin)> = plugins
        .iter()
        .enumerate()
        .filter(|(_, plugin)| {
            let on = config
                .plugin_enabled
                .get(&plugin.id)
                .copied()
                .unwrap_or(true);
            let status_ok = match filter {
                Filter::All => true,
                Filter::Enabled => on,
                Filter::Disabled => !on,
            };
            if !status_ok {
                return false;
            }
            if query_lower.is_empty() {
                return true;
            }
            plugin.name.to_lowercase().contains(&query_lower)
                || plugin.id.to_lowercase().contains(&query_lower)
                || plugin.description.to_lowercase().contains(&query_lower)
        })
        .collect();

    if visible.is_empty() {
        let mut empty = widgets::panel();
        empty = widgets::push(
            empty,
            widgets::text(
                "No plugins match this filter",
                "Try switching back to Show All.",
            ),
        );
        root = widgets::push(root, empty);
        return root;
    }

    // Discord Connections-style plugin cards:
    // Top: Plugin name + description + enable switch
    // Bottom: Recessed version/metadata bar with [Settings] + [Versions] buttons
    for (index, plugin) in visible {
        let on = config
            .plugin_enabled
            .get(&plugin.id)
            .copied()
            .unwrap_or(true);
        let active_ver = plugin.active_version();
        let versions = crate::plugins::registry::versions_for(&plugin.id, &plugin.version);
        let has_settings = crate::plugins::events::schemas()
            .iter()
            .any(|s| s.plugin_id == plugin.id);
        let ver_meta = format!(
            "Active: v{active_ver}  •  {} version(s) available  •  WASM sandboxed",
            versions.len()
        );

        let mut card = widgets::panel();
        card = widgets::push(
            card,
            widgets::toggle(
                &format!("plugin-toggle-{}", plugin.id),
                &plugin.name,
                &plugin.description,
                on,
                100 + index as u64,
            ),
        );

        let mut meta_bar = widgets::recessed_bar();
        let mut bar_row = widgets::row_between(12.0);
        bar_row = widgets::push(
            bar_row,
            widgets::text(&format!("Version v{active_ver}"), &ver_meta),
        );
        let mut actions = widgets::row_auto(8.0);
        if has_settings {
            actions = widgets::push_button(
                actions,
                &format!("plugin-settings-{}", plugin.id),
                "Settings",
                BtnVariant::Secondary,
                BtnSize::Small,
                2000 + index as u64,
            );
        }
        actions = widgets::push_button(
            actions,
            &format!("plugin-open-{}", plugin.id),
            "Versions",
            BtnVariant::Secondary,
            BtnSize::Small,
            1000 + index as u64,
        );
        bar_row = widgets::push(bar_row, actions);
        meta_bar = widgets::push(meta_bar, bar_row);
        card = widgets::push(card, meta_bar);

        root = widgets::push(root, card);
    }

    root
}

fn render_plugin_detail(
    mut root: widgets::Div,
    config: &config::Config,
    index: usize,
    plugin: &crate::plugins::catalog::Plugin,
    tab: DetailTab,
    window: *mut c_void,
    cx: *mut c_void,
) -> widgets::Div {
    let active_ver = plugin.active_version();
    let on = config
        .plugin_enabled
        .get(&plugin.id)
        .copied()
        .unwrap_or(true);
    let has_settings = crate::plugins::events::schemas()
        .iter()
        .any(|s| s.plugin_id == plugin.id);

    let mut nav = widgets::row(8.0);
    nav = widgets::push_button(
        nav,
        "workshop-back-plugins",
        "← Back to Plugins",
        BtnVariant::Secondary,
        BtnSize::Small,
        20,
    );
    if has_settings {
        nav = widgets::push_button(
            nav,
            "workshop-tab-settings",
            "Settings",
            if tab == DetailTab::Settings {
                BtnVariant::Primary
            } else {
                BtnVariant::Secondary
            },
            BtnSize::Small,
            2000 + index as u64,
        );
    }
    nav = widgets::push_button(
        nav,
        "workshop-tab-versions",
        "Versions",
        if tab == DetailTab::Versions {
            BtnVariant::Primary
        } else {
            BtnVariant::Secondary
        },
        BtnSize::Small,
        1000 + index as u64,
    );
    if tab == DetailTab::Versions {
        nav = widgets::push_button(
            nav,
            "workshop-detail-refresh",
            "Refresh Versions",
            BtnVariant::Secondary,
            BtnSize::Small,
            3,
        );
    }
    root = widgets::push(root, nav);

    if tab == DetailTab::Settings {
        if plugin.id == "reviewdb" {
            root = widgets::push(root, render_reviewdb_login(widgets::panel(), window, cx));
            let login = REVIEWDB.lock().unwrap_or_else(|e| e.into_inner());
            if login.open || login.pending {
                return root;
            }
        }
        let mut card = widgets::panel();
        card = widgets::push(
            card,
            widgets::toggle(
                &format!("detail-toggle-{}", plugin.id),
                &format!("{}  (v{active_ver})", plugin.name),
                &plugin.description,
                on,
                100 + index as u64,
            ),
        );
        for (setting_index, setting) in crate::plugins::events::schemas()
            .iter()
            .enumerate()
            .filter(|(_, setting)| setting.plugin_id == plugin.id)
        {
            let checked = config
                .plugin_settings
                .get(&plugin.id)
                .and_then(|values| values.get(&setting.key))
                .copied()
                .unwrap_or(setting.default);
            card = widgets::push(
                card,
                widgets::toggle(
                    &format!("detail-setting-{}-{}", plugin.id, setting.key),
                    &setting.title,
                    &setting.description,
                    checked,
                    1000 + setting_index as u64,
                ),
            );
        }
        return widgets::push(root, card);
    }

    // Versions view (upgrade / downgrade)
    let mut versions_card = widgets::panel();
    let subtitle = crate::plugins::registry::status().unwrap_or_else(|| {
        format!(
            "{} — currently running v{active_ver}. Select any published version to switch or downgrade.",
            plugin.name
        )
    });
    versions_card = widgets::push(versions_card, widgets::text("Plugin Versions", &subtitle));

    let versions = crate::plugins::registry::versions_for(&plugin.id, &plugin.version);
    for (ver_idx, ver) in versions.iter().enumerate() {
        let is_active = ver.version == active_ver;
        let mut label = format!("v{}", ver.version);
        if ver_idx == 0 && !ver.url.is_empty() {
            label.push_str("  (Latest)");
        } else if ver.version == plugin.version && ver.url.is_empty() {
            label.push_str("  (Bundled)");
        }
        let info = if ver.size > 0 && ver.sha256.len() >= 12 {
            format!("{} KB  •  sha256: {}…", ver.size / 1024, &ver.sha256[..12])
        } else {
            "Bundled with Workshop Client".to_owned()
        };
        let (btn_label, variant) = if is_active {
            ("Active", BtnVariant::Primary)
        } else {
            ("Switch", BtnVariant::Secondary)
        };
        versions_card = widgets::push(
            versions_card,
            widgets::action_row(
                &format!("plugin-ver-{}-{}", plugin.id, ver.version),
                &label,
                &info,
                btn_label,
                variant,
                BtnSize::Small,
                100_000 + (index as u64) * 1000 + ver_idx as u64,
            ),
        );
    }
    widgets::push(root, versions_card)
}
