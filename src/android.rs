//! Android process attachment loaded via `DT_NEEDED` inside Phoenix's native host library.
use std::ffi::{CString, c_char, c_int};

const ANDROID_LOG_INFO: c_int = 4;
const ANDROID_LOG_ERROR: c_int = 6;

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

fn log_line(prio: c_int, message: &str) {
    let Ok(text) = CString::new(message.replace('\0', " ")) else {
        return;
    };
    // SAFETY: static NUL-terminated tag and valid CString text pointer.
    unsafe {
        __android_log_write(prio, c"Workshop".as_ptr(), text.as_ptr());
    }
}

pub fn log_info(message: &str) {
    log_line(ANDROID_LOG_INFO, message);
}

pub fn log_error(message: &str) {
    log_line(ANDROID_LOG_ERROR, message);
}

#[used]
#[unsafe(link_section = ".init_array")]
static INITIALIZE: extern "C" fn() = initialize;

extern "C" fn initialize() {
    let _ = std::panic::catch_unwind(|| {
        let process = std::fs::read("/proc/self/cmdline")
            .ok()
            .and_then(|bytes| {
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                std::str::from_utf8(&bytes[..end]).ok().map(str::to_owned)
            })
            .unwrap_or_else(|| "unknown".to_owned());
        log_info(&format!(
            "attached to Android Phoenix (process={process}, pid={})",
            std::process::id()
        ));

        if let Err(error) = std::thread::Builder::new()
            .name("workshop-wasm".into())
            .spawn(|| {
                let result = std::panic::catch_unwind(start_runtime);
                if result.is_err() {
                    log_error("workshop-wasm thread panicked");
                }
            })
        {
            log_error(&format!("failed to start workshop-wasm thread: {error}"));
        }
    });
}

fn start_runtime() {
    crate::android_settings::start();
    for _ in 0..50 {
        if crate::android_bridge::attach() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    match crate::messages::install() {
        Ok(()) => log_info("gateway message hooks installed (MESSAGE_CREATE, MESSAGE_UPDATE)"),
        Err(error) => log_error(&format!("gateway message hooks unavailable: {error:#}")),
    }

    let config = crate::settings::config::get();
    let plugins = crate::plugins::list();
    log_info(&format!(
        "WASM runtime starting with {} bundled plugin(s), plugins_enabled={}",
        plugins.len(),
        config.plugins_enabled
    ));

    if !config.plugins_enabled {
        return;
    }

    crate::plugin_events::start();

    for plugin in plugins
        .iter()
        .filter(|plugin| crate::plugins::enabled(plugin, &config))
    {
        if crate::plugin_events::supports(plugin) {
            log_info(&format!(
                "event plugin ready: {} ({})",
                plugin.name, plugin.id
            ));
            continue;
        }
        match crate::transform_message(
            &plugin.bytes,
            crate::MessageEvent::Send,
            "https://example.com/?utm_source=workshop&ok=1",
        ) {
            Ok(out) => log_info(&format!(
                "transform plugin ready: {} ({}) -> sample={out}",
                plugin.name, plugin.id
            )),
            Err(error) => log_error(&format!(
                "plugin {} ({}) self-check failed: {error:#}",
                plugin.name, plugin.id
            )),
        }
    }
}
