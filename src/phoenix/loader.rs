//! Native process attachment for Linux (`LD_PRELOAD`) and Android (`System.loadLibrary`).
#[cfg(target_os = "android")]
mod platform {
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
        crate::settings::mobile::start();
        crate::profiles::android::start();
        for _ in 0..50 {
            if crate::phoenix::bridge::attach() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        match crate::phoenix::messages::install() {
            Ok(()) => log_info("gateway message hooks installed (MESSAGE_CREATE, MESSAGE_UPDATE)"),
            Err(error) => log_error(&format!("gateway message hooks unavailable: {error:#}")),
        }

        let config = crate::settings::config::get();
        let plugins = crate::plugins::catalog::list();
        log_info(&format!(
            "WASM runtime starting with {} bundled plugin(s), plugins_enabled={}",
            plugins.len(),
            config.plugins_enabled
        ));

        if !config.plugins_enabled {
            return;
        }

        crate::plugins::events::start();

        for plugin in plugins
            .iter()
            .filter(|plugin| crate::plugins::catalog::enabled(plugin, &config))
        {
            if crate::plugins::events::supports(plugin) {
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
}

#[cfg(target_os = "android")]
pub use platform::{log_error, log_info};

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        env,
        ffi::OsStr,
        fs::{self, OpenOptions},
        io::Write,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
    };

    #[used]
    #[unsafe(link_section = ".init_array")]
    static INITIALIZE: extern "C" fn() = initialize;

    extern "C" fn initialize() {
        // The same rlib is linked into the CLI, so require both launcher opt-in and
        // the real executable name. AppImage shells and media helpers do no work.
        if env::var_os("WORKSHOP_LOADER").is_none()
            || !fs::read_link("/proc/self/exe")
                .is_ok_and(|path| path.file_name() == Some(OsStr::new("discord-phoenix")))
        {
            return;
        }
        let _ = std::panic::catch_unwind(|| {
            let loader = env::var_os("WORKSHOP_LOADER").unwrap_or_default();
            let remaining = env::var_os("LD_PRELOAD")
                .unwrap_or_default()
                .as_bytes()
                .split(|byte| matches!(byte, b':' | b' '))
                .filter(|entry| !entry.is_empty() && *entry != loader.as_bytes())
                .map(<[u8]>::to_vec)
                .collect::<Vec<_>>()
                .join(&b':');
            // SAFETY: this startup constructor runs before Phoenix main and before
            // Workshop creates its worker. No plugin code has run at this point.
            unsafe {
                if remaining.is_empty() {
                    env::remove_var("LD_PRELOAD");
                } else {
                    env::set_var("LD_PRELOAD", OsStr::from_bytes(&remaining));
                }
                env::remove_var("WORKSHOP_LOADER");
            }
            let log = env::var_os("WORKSHOP_LOG").map(PathBuf::from);
            write_log(log.as_deref(), "attached to discord-phoenix");
            #[cfg(target_arch = "x86_64")]
            if env::var_os("WORKSHOP_ACCESS_OVERRIDE").as_deref() != Some(OsStr::new("0"))
                && crate::settings::config::get().access_override
            {
                match crate::phoenix::access::apply() {
                    Ok(message) => write_log(log.as_deref(), &message),
                    Err(error) => write_log(log.as_deref(), &format!("access override: {error:#}")),
                }
            } else {
                write_log(log.as_deref(), "client access-screen override disabled");
            }
            #[cfg(target_arch = "x86_64")]
            match crate::settings::install() {
                Ok(()) => write_log(log.as_deref(), "Workshop Settings installed in Phoenix"),
                Err(error) => write_log(
                    log.as_deref(),
                    &format!("settings UI unavailable: {error:#}"),
                ),
            }
            match crate::phoenix::messages::install() {
                Ok(()) => write_log(log.as_deref(), "message receive hooks installed"),
                Err(error) => write_log(
                    log.as_deref(),
                    &format!("message receive hooks unavailable: {error:#}"),
                ),
            }
            match crate::phoenix::transport::install() {
                Ok(()) => write_log(log.as_deref(), "HTTP send and response hooks installed"),
                Err(error) => write_log(
                    log.as_deref(),
                    &format!("message send hook unavailable: {error:#}"),
                ),
            }
            #[cfg(target_arch = "x86_64")]
            match crate::commands::desktop::install() {
                Ok(()) => write_log(log.as_deref(), "slash command hooks installed"),
                Err(error) => write_log(
                    log.as_deref(),
                    &format!("slash command hooks unavailable: {error:#}"),
                ),
            }
            #[cfg(target_arch = "x86_64")]
            match crate::profiles::desktop::install() {
                Ok(()) => write_log(log.as_deref(), "profile tab hooks installed"),
                Err(error) => write_log(
                    log.as_deref(),
                    &format!("profile tab hooks unavailable: {error:#}"),
                ),
            }
            match crate::plugins::images::install() {
                Ok(()) => write_log(log.as_deref(), "plugin image adapter installed"),
                Err(error) => write_log(
                    log.as_deref(),
                    &format!("plugin image adapter unavailable: {error:#}"),
                ),
            }
            crate::plugins::events::start();
            let plugin = env::var_os("WORKSHOP_PLUGIN").map(PathBuf::from);
            if let Err(error) = std::thread::Builder::new()
                .name("workshop-wasm".into())
                .spawn(move || {
                    let result =
                        std::panic::catch_unwind(|| run(plugin.as_deref(), log.as_deref()));
                    match result {
                        Ok(Ok(())) => write_log(log.as_deref(), "plugin finished"),
                        Ok(Err(error)) => {
                            write_log(log.as_deref(), &format!("plugin failed: {error:#}"))
                        }
                        Err(_) => write_log(log.as_deref(), "plugin worker panicked"),
                    }
                })
            {
                eprintln!("[workshop] could not start plugin worker: {error}");
            }
        });
    }

    fn run(plugin: Option<&Path>, log: Option<&Path>) -> anyhow::Result<()> {
        if !crate::settings::config::get().plugins_enabled {
            write_log(log, "startup plugins disabled");
            return Ok(());
        }
        let _ = plugin;
        let config = crate::settings::config::get();
        for plugin in crate::plugins::catalog::list()
            .iter()
            .filter(|plugin| crate::plugins::catalog::enabled(plugin, &config))
        {
            if crate::plugins::events::supports(plugin) {
                continue;
            }
            match crate::run_plugin(&plugin.bytes) {
                Ok(messages) => {
                    for message in messages {
                        if config.plugin_logging {
                            write_log(log, &message);
                        }
                    }
                }
                Err(error) => write_log(log, &format!("plugin {} failed: {error:#}", plugin.name)),
            }
        }

        Ok(())
    }

    fn write_log(path: Option<&Path>, message: &str) {
        let line = format!("[workshop pid={}] {message}", std::process::id());
        eprintln!("{line}");
        if let Some(path) = path
            && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}
