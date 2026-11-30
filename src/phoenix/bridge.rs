//! Android JNI UI-op bridge for intercepting Phoenix's Rust <-> Java UI stream.
use jni_sys::{
    _jmethodID, _jobject, JNI_FALSE, JNI_OK, JNI_TRUE, JNI_VERSION_1_6, JNIEnv,
    JNINativeInterface__1_6, JNINativeMethod, JavaVM, jboolean, jbyte, jbyteArray, jclass, jint,
    jlong, jmethodID, jobject, jsize, jstring, jvalue,
};
use phoenix_hook::image::swap_words;
use std::{
    ffi::{CStr, c_void},
    mem::offset_of,
    ptr,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

pub enum Action {
    Pass,
    Drop,
    Replace(Vec<u8>),
}

struct Table(JNINativeInterface__1_6);
// SAFETY: ART's JNI function table holds process-wide function pointers into libart.
unsafe impl Send for Table {}
// SAFETY: never mutated after initialization.
unsafe impl Sync for Table {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Other,
    ApplyOps,
    Invoke,
}

type DispatchFn = unsafe extern "system" fn(*mut JNIEnv, jclass, jlong, jbyteArray) -> jboolean;

static VM: AtomicPtr<JavaVM> = AtomicPtr::new(ptr::null_mut());
static SAVED: OnceLock<Table> = OnceLock::new();
static PATCH_LOCK: Mutex<()> = Mutex::new(());
static METHODS: Mutex<Vec<(usize, Method)>> = Mutex::new(Vec::new());
static GUEST_HOST: AtomicPtr<_jobject> = AtomicPtr::new(ptr::null_mut());
static INVOKE_METHOD: AtomicPtr<_jmethodID> = AtomicPtr::new(ptr::null_mut());
static ENQUEUE_METHOD: AtomicPtr<_jmethodID> = AtomicPtr::new(ptr::null_mut());
static NATIVES_BOUND: AtomicBool = AtomicBool::new(false);
static ORIGINAL_DISPATCH: OnceLock<DispatchFn> = OnceLock::new();
static DEFERRED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
const WAKE_SENTINEL: &[u8] = b"\0\0\0\0WKSH";

macro_rules! jni {
    ($env:expr, $name:ident $(, $arg:expr)* $(,)?) => {
        (table($env).$name)($env $(, $arg)*)
    };
}

unsafe fn table(env: *mut JNIEnv) -> &'static JNINativeInterface__1_6 {
    SAVED
        .get()
        .map_or_else(|| unsafe { &(**env).v1_6 }, |saved| &saved.0)
}

fn vm() -> *mut JavaVM {
    type GetCreatedVms = unsafe extern "system" fn(*mut *mut JavaVM, jsize, *mut jsize) -> jint;
    let cached = VM.load(Ordering::Acquire);
    if !cached.is_null() {
        return cached;
    }
    unsafe {
        let mut symbol = libc::dlsym(libc::RTLD_DEFAULT, c"JNI_GetCreatedJavaVMs".as_ptr());
        if symbol.is_null() {
            let handle = libc::dlopen(c"libnativehelper.so".as_ptr(), libc::RTLD_NOW);
            if !handle.is_null() {
                symbol = libc::dlsym(handle, c"JNI_GetCreatedJavaVMs".as_ptr());
            }
        }
        if symbol.is_null() {
            return ptr::null_mut();
        }
        let get_created: GetCreatedVms = std::mem::transmute(symbol);
        let (mut vm, mut count) = (ptr::null_mut(), 0);
        if get_created(&raw mut vm, 1, &raw mut count) != JNI_OK || count < 1 {
            return ptr::null_mut();
        }
        VM.store(vm, Ordering::Release);
        vm
    }
}

fn current_env() -> Option<*mut JNIEnv> {
    let vm = vm();
    if vm.is_null() {
        return None;
    }
    let mut env = ptr::null_mut();
    unsafe {
        if ((**vm).v1_2.GetEnv)(vm, &raw mut env, JNI_VERSION_1_6) == JNI_OK {
            return Some(env.cast());
        }
        (((**vm).v1_2.AttachCurrentThread)(vm, &raw mut env, ptr::null_mut()) == JNI_OK)
            .then_some(env.cast())
    }
}

unsafe fn clear_exception(env: *mut JNIEnv) -> bool {
    unsafe {
        let pending = jni!(env, ExceptionCheck);
        if pending {
            jni!(env, ExceptionClear);
        }
        pending
    }
}

unsafe fn read_bytes(env: *mut JNIEnv, array: jbyteArray, limit: Option<jsize>) -> Vec<u8> {
    if array.is_null() {
        return Vec::new();
    }
    unsafe {
        let mut len = jni!(env, GetArrayLength, array).max(0);
        if let Some(limit) = limit
            && (0..len).contains(&limit)
        {
            len = limit;
        }
        let mut out = vec![0u8; usize::try_from(len).unwrap_or(0)];
        if len > 0 {
            jni!(
                env,
                GetByteArrayRegion,
                array,
                0,
                len,
                out.as_mut_ptr().cast::<jbyte>()
            );
        }
        out
    }
}

unsafe fn new_bytes(env: *mut JNIEnv, bytes: &[u8]) -> Option<(jbyteArray, jsize)> {
    let len = jsize::try_from(bytes.len()).ok()?;
    unsafe {
        let array = jni!(env, NewByteArray, len);
        if array.is_null() {
            clear_exception(env);
            return None;
        }
        if len > 0 {
            jni!(
                env,
                SetByteArrayRegion,
                array,
                0,
                len,
                bytes.as_ptr().cast::<jbyte>()
            );
        }
        Some((array, len))
    }
}

unsafe fn read_string(env: *mut JNIEnv, string: jstring) -> Option<String> {
    if string.is_null() {
        return None;
    }
    unsafe {
        let chars = jni!(env, GetStringUTFChars, string, ptr::null_mut());
        if chars.is_null() {
            clear_exception(env);
            return None;
        }
        let value = CStr::from_ptr(chars).to_string_lossy().into_owned();
        jni!(env, ReleaseStringUTFChars, string, chars);
        Some(value)
    }
}

/// Patches ART's process-wide JNI function table once the JVM is available.
pub fn attach() -> bool {
    if SAVED.get().is_some() {
        return true;
    }
    let Some(env) = current_env() else {
        return false;
    };
    let _guard = PATCH_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if SAVED.get().is_some() {
        return true;
    }
    let (functions, saved) = unsafe { (*env, (**env).v1_6) };
    if SAVED.set(Table(saved)).is_err() {
        return true;
    }
    let base = functions as usize;
    let writes = [
        (
            base + offset_of!(JNINativeInterface__1_6, CallVoidMethodA),
            call_void_method_a as *const () as usize,
        ),
        (
            base + offset_of!(JNINativeInterface__1_6, CallObjectMethodA),
            call_object_method_a as *const () as usize,
        ),
    ];
    match unsafe { swap_words(&writes) } {
        Ok(_) => {
            crate::phoenix::loader::log_info("bridge: JNI table patched");
            true
        }
        Err(err) => {
            crate::phoenix::loader::log_error(&format!("bridge: JNI table patch failed: {err}"));
            false
        }
    }
}

/// Performs an HTTPS GET via Android's `java.net.HttpURLConnection`.
pub fn http_get(url: &str) -> anyhow::Result<(u16, String)> {
    let (status, bytes) = http_get_bytes(url)?;
    Ok((status, String::from_utf8(bytes)?))
}

/// Performs a binary HTTPS GET via Android's `java.net.HttpURLConnection`.
pub fn http_get_bytes(url: &str) -> anyhow::Result<(u16, Vec<u8>)> {
    http_request("GET", url, &[], None)
}

/// Performs an HTTPS request (`GET`/`POST`/`PUT`/`PATCH`/`DELETE`) via `HttpURLConnection`.
pub fn http_request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    req_body: Option<&[u8]>,
) -> anyhow::Result<(u16, Vec<u8>)> {
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    const CHUNK: jsize = 64 * 1024;
    if !url.starts_with("https://") {
        anyhow::bail!("only https URLs are allowed");
    }
    let env = current_env().ok_or_else(|| anyhow::anyhow!("JVM unavailable"))?;
    let c_url = std::ffi::CString::new(url)?;
    let c_method = std::ffi::CString::new(method)?;
    unsafe {
        if jni!(env, PushLocalFrame, 48) != JNI_OK {
            clear_exception(env);
            anyhow::bail!("JNI local frame failed");
        }
        let result = (|| -> anyhow::Result<(u16, Vec<u8>)> {
            let url_cls = jni!(env, FindClass, c"java/net/URL".as_ptr());
            let http_cls = jni!(env, FindClass, c"java/net/HttpURLConnection".as_ptr());
            if url_cls.is_null() || http_cls.is_null() {
                clear_exception(env);
                anyhow::bail!("Java networking classes unavailable");
            }
            let url_init = jni!(
                env,
                GetMethodID,
                url_cls,
                c"<init>".as_ptr(),
                c"(Ljava/lang/String;)V".as_ptr()
            );
            let open_conn = jni!(
                env,
                GetMethodID,
                url_cls,
                c"openConnection".as_ptr(),
                c"()Ljava/net/URLConnection;".as_ptr()
            );
            let jurl_str = jni!(env, NewStringUTF, c_url.as_ptr());
            let url_obj = jni!(
                env,
                NewObjectA,
                url_cls,
                url_init,
                [jvalue { l: jurl_str }].as_ptr()
            );
            if clear_exception(env) || url_obj.is_null() {
                anyhow::bail!("invalid URL");
            }
            let conn = jni!(env, CallObjectMethodA, url_obj, open_conn, ptr::null());
            if clear_exception(env) || conn.is_null() {
                anyhow::bail!("openConnection failed");
            }

            let set_method = jni!(
                env,
                GetMethodID,
                http_cls,
                c"setRequestMethod".as_ptr(),
                c"(Ljava/lang/String;)V".as_ptr()
            );
            let jmethod = jni!(env, NewStringUTF, c_method.as_ptr());
            jni!(
                env,
                CallVoidMethodA,
                conn,
                set_method,
                [jvalue { l: jmethod }].as_ptr()
            );
            if clear_exception(env) {
                anyhow::bail!("setRequestMethod failed");
            }

            let set_connect = jni!(
                env,
                GetMethodID,
                http_cls,
                c"setConnectTimeout".as_ptr(),
                c"(I)V".as_ptr()
            );
            let set_read = jni!(
                env,
                GetMethodID,
                http_cls,
                c"setReadTimeout".as_ptr(),
                c"(I)V".as_ptr()
            );
            let set_prop = jni!(
                env,
                GetMethodID,
                http_cls,
                c"setRequestProperty".as_ptr(),
                c"(Ljava/lang/String;Ljava/lang/String;)V".as_ptr()
            );
            jni!(
                env,
                CallVoidMethodA,
                conn,
                set_connect,
                [jvalue { i: 15_000 }].as_ptr()
            );
            jni!(
                env,
                CallVoidMethodA,
                conn,
                set_read,
                [jvalue { i: 20_000 }].as_ptr()
            );
            let ua_k = jni!(env, NewStringUTF, c"User-Agent".as_ptr());
            let ua_v = jni!(env, NewStringUTF, c"WorkshopClient/0.1".as_ptr());
            jni!(
                env,
                CallVoidMethodA,
                conn,
                set_prop,
                [jvalue { l: ua_k }, jvalue { l: ua_v }].as_ptr()
            );
            for (k, v) in headers {
                if let (Ok(ck), Ok(cv)) = (
                    std::ffi::CString::new(k.as_str()),
                    std::ffi::CString::new(v.as_str()),
                ) {
                    let jk = jni!(env, NewStringUTF, ck.as_ptr());
                    let jv = jni!(env, NewStringUTF, cv.as_ptr());
                    jni!(
                        env,
                        CallVoidMethodA,
                        conn,
                        set_prop,
                        [jvalue { l: jk }, jvalue { l: jv }].as_ptr()
                    );
                    clear_exception(env);
                    jni!(env, DeleteLocalRef, jk);
                    jni!(env, DeleteLocalRef, jv);
                }
            }

            if let Some(payload) = req_body {
                let set_out = jni!(
                    env,
                    GetMethodID,
                    http_cls,
                    c"setDoOutput".as_ptr(),
                    c"(Z)V".as_ptr()
                );
                jni!(
                    env,
                    CallVoidMethodA,
                    conn,
                    set_out,
                    [jvalue { z: JNI_TRUE }].as_ptr()
                );
                let get_out = jni!(
                    env,
                    GetMethodID,
                    http_cls,
                    c"getOutputStream".as_ptr(),
                    c"()Ljava/io/OutputStream;".as_ptr()
                );
                let out_stream = jni!(env, CallObjectMethodA, conn, get_out, ptr::null());
                if clear_exception(env) || out_stream.is_null() {
                    anyhow::bail!("getOutputStream failed");
                }
                let out_cls = jni!(env, GetObjectClass, out_stream);
                let write_m = jni!(
                    env,
                    GetMethodID,
                    out_cls,
                    c"write".as_ptr(),
                    c"([B)V".as_ptr()
                );
                let close_m = jni!(
                    env,
                    GetMethodID,
                    out_cls,
                    c"close".as_ptr(),
                    c"()V".as_ptr()
                );
                if let Some((jbytes, _)) = new_bytes(env, payload) {
                    jni!(
                        env,
                        CallVoidMethodA,
                        out_stream,
                        write_m,
                        [jvalue { l: jbytes }].as_ptr()
                    );
                    jni!(env, DeleteLocalRef, jbytes);
                }
                jni!(env, CallVoidMethodA, out_stream, close_m, ptr::null());
                if clear_exception(env) {
                    anyhow::bail!("request body write failed");
                }
            }

            let get_code = jni!(
                env,
                GetMethodID,
                http_cls,
                c"getResponseCode".as_ptr(),
                c"()I".as_ptr()
            );
            let code = jni!(env, CallIntMethodA, conn, get_code, ptr::null());
            if clear_exception(env) || code < 0 {
                anyhow::bail!("HTTP request failed");
            }
            let stream_name = if code >= 400 {
                c"getErrorStream".as_ptr()
            } else {
                c"getInputStream".as_ptr()
            };
            let get_stream = jni!(
                env,
                GetMethodID,
                http_cls,
                stream_name,
                c"()Ljava/io/InputStream;".as_ptr()
            );
            let stream = jni!(env, CallObjectMethodA, conn, get_stream, ptr::null());
            let mut body = Vec::new();
            if !clear_exception(env) && !stream.is_null() {
                let stream_cls = jni!(env, GetObjectClass, stream);
                let read_m = jni!(
                    env,
                    GetMethodID,
                    stream_cls,
                    c"read".as_ptr(),
                    c"([B)I".as_ptr()
                );
                let close_m = jni!(
                    env,
                    GetMethodID,
                    stream_cls,
                    c"close".as_ptr(),
                    c"()V".as_ptr()
                );
                let buf = jni!(env, NewByteArray, CHUNK);
                loop {
                    let n = jni!(
                        env,
                        CallIntMethodA,
                        stream,
                        read_m,
                        [jvalue { l: buf }].as_ptr()
                    );
                    if clear_exception(env) || n < 0 {
                        break;
                    }
                    body.extend(read_bytes(env, buf, Some(n)));
                    if body.len() > MAX_BYTES {
                        break;
                    }
                }
                jni!(env, CallVoidMethodA, stream, close_m, ptr::null());
                clear_exception(env);
            }
            let disconnect = jni!(
                env,
                GetMethodID,
                http_cls,
                c"disconnect".as_ptr(),
                c"()V".as_ptr()
            );
            jni!(env, CallVoidMethodA, conn, disconnect, ptr::null());
            clear_exception(env);

            if body.len() > MAX_BYTES {
                anyhow::bail!("HTTP response too large");
            }
            let log_url = url.split_once('?').map_or(url, |(base, _)| base);
            crate::phoenix::loader::log_info(&format!(
                "http_request: {method} status={code} bytes={} url={log_url}",
                body.len()
            ));
            Ok((code as u16, body))
        })();
        jni!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// Enqueues a view event frame (starting with 4 zero bytes) on `wasm-guest` via `GuestHost.d`.
pub fn inject_view_event(frame: &[u8]) -> bool {
    let guest_host = GUEST_HOST.load(Ordering::Acquire);
    let (Some(body), false) = (frame.strip_prefix(&[0; 4]), guest_host.is_null()) else {
        return false;
    };
    let Some(env) = current_env() else {
        return false;
    };
    unsafe {
        let mut method = ENQUEUE_METHOD.load(Ordering::Acquire);
        if method.is_null() {
            let class = jni!(env, GetObjectClass, guest_host);
            method = jni!(
                env,
                GetMethodID,
                class,
                c"d".as_ptr(),
                c"([BLkotlin/jvm/functions/Function0;)V".as_ptr()
            );
            jni!(env, DeleteLocalRef, class);
            if clear_exception(env) || method.is_null() {
                crate::phoenix::loader::log_error("bridge: GuestHost.d([B, Function0) not found");
                return false;
            }
            ENQUEUE_METHOD.store(method, Ordering::Release);
        }
        let Some((array, _)) = new_bytes(env, body) else {
            return false;
        };
        jni!(
            env,
            CallVoidMethodA,
            guest_host,
            method,
            [jvalue { l: array }, jvalue { l: ptr::null_mut() }].as_ptr()
        );
        jni!(env, DeleteLocalRef, array);
        if clear_exception(env) {
            crate::phoenix::loader::log_error("bridge: GuestHost.d threw");
            return false;
        }
    }
    true
}

/// Queues a raw dispatch frame (e.g. a synthetic `@http` reply) for delivery on `wasm-guest`.
pub fn dispatch_deferred(frame: Vec<u8>) {
    DEFERRED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(frame);
    let _ = inject_view_event(WAKE_SENTINEL);
}

/// Registers a local file in Android Phoenix's `picked://` handle registry (`qa.c(File, String)`).
pub fn register_picked_file(path: &std::path::Path, mime: &str) -> Option<String> {
    let guest_host = GUEST_HOST.load(Ordering::Acquire);
    if guest_host.is_null() {
        return None;
    }
    let env = current_env()?;
    let c_path = std::ffi::CString::new(path.to_str()?).ok()?;
    let c_mime = std::ffi::CString::new(mime).ok()?;
    unsafe {
        if jni!(env, PushLocalFrame, 24) != JNI_OK {
            clear_exception(env);
            return None;
        }
        let result = (|| -> Option<String> {
            let qa_cls = load_class(env, guest_host, c"com.discord.nativeapp.modules.qa")?;
            let reg = jni!(
                env,
                GetStaticMethodID,
                qa_cls,
                c"c".as_ptr(),
                c"(Ljava/io/File;Ljava/lang/String;)Ljava/lang/String;".as_ptr()
            );
            if clear_exception(env) || reg.is_null() {
                return None;
            }
            let file_cls = jni!(env, FindClass, c"java/io/File".as_ptr());
            if clear_exception(env) || file_cls.is_null() {
                return None;
            }
            let file_init = jni!(
                env,
                GetMethodID,
                file_cls,
                c"<init>".as_ptr(),
                c"(Ljava/lang/String;)V".as_ptr()
            );
            if clear_exception(env) || file_init.is_null() {
                return None;
            }
            let jpath = jni!(env, NewStringUTF, c_path.as_ptr());
            let file_obj = jni!(
                env,
                NewObjectA,
                file_cls,
                file_init,
                [jvalue { l: jpath }].as_ptr()
            );
            if clear_exception(env) || file_obj.is_null() {
                return None;
            }
            let jmime = jni!(env, NewStringUTF, c_mime.as_ptr());
            let jhandle = jni!(
                env,
                CallStaticObjectMethodA,
                qa_cls,
                reg,
                [jvalue { l: file_obj }, jvalue { l: jmime }].as_ptr()
            );
            if clear_exception(env) || jhandle.is_null() {
                return None;
            }
            read_string(env, jhandle)
        })();
        jni!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// Resolves a `picked://<N>` handle back to its backing file path (`qa.b(String)`).
pub fn resolve_picked_file(handle: &str) -> Option<std::path::PathBuf> {
    let guest_host = GUEST_HOST.load(Ordering::Acquire);
    if guest_host.is_null() {
        return None;
    }
    let env = current_env()?;
    let c_handle = std::ffi::CString::new(handle).ok()?;
    unsafe {
        if jni!(env, PushLocalFrame, 24) != JNI_OK {
            clear_exception(env);
            return None;
        }
        let result = (|| -> Option<std::path::PathBuf> {
            let qa_cls = load_class(env, guest_host, c"com.discord.nativeapp.modules.qa")?;
            let get = jni!(
                env,
                GetStaticMethodID,
                qa_cls,
                c"b".as_ptr(),
                c"(Ljava/lang/String;)Ljava/io/File;".as_ptr()
            );
            if clear_exception(env) || get.is_null() {
                return None;
            }
            let jhandle = jni!(env, NewStringUTF, c_handle.as_ptr());
            let file_obj = jni!(
                env,
                CallStaticObjectMethodA,
                qa_cls,
                get,
                [jvalue { l: jhandle }].as_ptr()
            );
            if clear_exception(env) || file_obj.is_null() {
                return None;
            }
            let file_cls = jni!(env, GetObjectClass, file_obj);
            let abs_path = jni!(
                env,
                GetMethodID,
                file_cls,
                c"getAbsolutePath".as_ptr(),
                c"()Ljava/lang/String;".as_ptr()
            );
            if clear_exception(env) || abs_path.is_null() {
                return None;
            }
            let jpath = jni!(env, CallObjectMethodA, file_obj, abs_path, ptr::null());
            if clear_exception(env) || jpath.is_null() {
                return None;
            }
            read_string(env, jpath).map(std::path::PathBuf::from)
        })();
        jni!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// Sends an encoded UI-op batch to Phoenix's Java `GuestHost.invoke([B)[B`.
pub fn apply_ops(batch: &[u8]) -> bool {
    let mut frame = Vec::with_capacity(4 + batch.len());
    frame.extend_from_slice(&[0; 4]);
    frame.extend_from_slice(batch);
    invoke_host(&frame)
}

pub fn open_discord_link(url: &str) -> bool {
    use phoenix_wire::{HostCall, Key, Value};

    // Linking.openURL and its url field in the supported Android APK.
    invoke_host(
        &HostCall {
            module: 37,
            method: 150,
            args: Value::Obj(vec![(Key::new(422), Value::Str(url.to_owned()))]),
            body: Vec::new(),
        }
        .encode(),
    )
}

fn invoke_host(frame: &[u8]) -> bool {
    let guest_host = GUEST_HOST.load(Ordering::Acquire);
    let method = INVOKE_METHOD.load(Ordering::Acquire);
    if guest_host.is_null() || method.is_null() {
        return false;
    }
    let Some(env) = current_env() else {
        return false;
    };
    unsafe {
        let Some((array, _)) = new_bytes(env, frame) else {
            return false;
        };
        let result = jni!(
            env,
            CallObjectMethodA,
            guest_host,
            method,
            [jvalue { l: array }].as_ptr()
        );
        if !result.is_null() {
            jni!(env, DeleteLocalRef, result);
        }
        jni!(env, DeleteLocalRef, array);
        if clear_exception(env) {
            crate::phoenix::loader::log_error("bridge: GuestHost.invoke threw on a Workshop host call");
            return false;
        }
    }
    true
}

unsafe fn method_kind(env: *mut JNIEnv, obj: jobject, method: jmethodID) -> Method {
    let key = method as usize;
    if let Some(kind) = METHODS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(id, _)| *id == key)
        .map(|&(_, kind)| kind)
    {
        return kind;
    }
    let kind = unsafe {
        if jni!(env, PushLocalFrame, 8) != JNI_OK {
            clear_exception(env);
            return Method::Other;
        }
        let resolve = || -> Option<Method> {
            let class = jni!(env, GetObjectClass, obj);
            let reflected = jni!(env, ToReflectedMethod, class, method, JNI_FALSE);
            if reflected.is_null() {
                return None;
            }
            let reflected_class = jni!(env, GetObjectClass, reflected);
            let get_name = c"getName".as_ptr();
            let sig = c"()Ljava/lang/String;".as_ptr();
            let method_name = jni!(env, GetMethodID, reflected_class, get_name, sig);
            if method_name.is_null() {
                return None;
            }
            let name = read_string(
                env,
                jni!(env, CallObjectMethodA, reflected, method_name, ptr::null()),
            )?;
            let class_class = jni!(env, FindClass, c"java/lang/Class".as_ptr());
            if class_class.is_null() {
                return None;
            }
            let class_name = jni!(env, GetMethodID, class_class, get_name, sig);
            if class_name.is_null() {
                return None;
            }
            let owner = read_string(
                env,
                jni!(env, CallObjectMethodA, class, class_name, ptr::null()),
            )?;
            if !owner.contains("nativeapp.bridge.GuestHost") {
                return Some(Method::Other);
            }
            Some(match name.as_str() {
                "applyOps" => Method::ApplyOps,
                "invoke" => Method::Invoke,
                _ => Method::Other,
            })
        };
        let kind = resolve().unwrap_or(Method::Other);
        clear_exception(env);
        jni!(env, PopLocalFrame, ptr::null_mut());
        kind
    };
    let mut methods = METHODS.lock().unwrap_or_else(PoisonError::into_inner);
    if methods.len() < 64 {
        methods.push((key, kind));
    }
    kind
}

unsafe fn remember_guest_host(env: *mut JNIEnv, obj: jobject, method: jmethodID) {
    let current = GUEST_HOST.load(Ordering::Acquire);
    if !current.is_null() && unsafe { jni!(env, IsSameObject, current, obj) } == JNI_TRUE {
        return;
    }
    INVOKE_METHOD.store(method, Ordering::Release);
    let global = unsafe { jni!(env, NewGlobalRef, obj) };
    GUEST_HOST.store(global, Ordering::Release);
    if !current.is_null() {
        crate::phoenix::loader::log_info("bridge: GuestHost updated");
    }
}

unsafe fn load_class(env: *mut JNIEnv, anchor: jobject, dotted: &CStr) -> Option<jclass> {
    unsafe {
        let anchor_class = jni!(env, GetObjectClass, anchor);
        let class_class = jni!(env, FindClass, c"java/lang/Class".as_ptr());
        if class_class.is_null() {
            clear_exception(env);
            return None;
        }
        let get_loader = jni!(
            env,
            GetMethodID,
            class_class,
            c"getClassLoader".as_ptr(),
            c"()Ljava/lang/ClassLoader;".as_ptr()
        );
        if get_loader.is_null() {
            clear_exception(env);
            return None;
        }
        let loader = jni!(
            env,
            CallObjectMethodA,
            anchor_class,
            get_loader,
            ptr::null()
        );
        if loader.is_null() {
            clear_exception(env);
            return None;
        }
        let loader_class = jni!(env, FindClass, c"java/lang/ClassLoader".as_ptr());
        if loader_class.is_null() {
            clear_exception(env);
            return None;
        }
        let load = jni!(
            env,
            GetMethodID,
            loader_class,
            c"loadClass".as_ptr(),
            c"(Ljava/lang/String;)Ljava/lang/Class;".as_ptr()
        );
        let class_name = jni!(env, NewStringUTF, dotted.as_ptr());
        if load.is_null() || class_name.is_null() {
            clear_exception(env);
            return None;
        }
        let found = jni!(
            env,
            CallObjectMethodA,
            loader,
            load,
            [jvalue { l: class_name }].as_ptr()
        );
        (!clear_exception(env) && !found.is_null()).then_some(found)
    }
}

unsafe fn bind_natives(env: *mut JNIEnv, guest_host: jobject) {
    if NATIVES_BOUND.swap(true, Ordering::AcqRel) {
        return;
    }
    let original = unsafe {
        let handle = libc::dlopen(
            c"liblibdiscord_wasm_host.so".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_NOLOAD,
        );
        let symbol = if handle.is_null() {
            ptr::null_mut()
        } else {
            libc::dlsym(
                handle,
                c"Java_com_discord_nativeapp_bridge_WasmRuntime_nativeDispatch".as_ptr(),
            )
        };
        (!symbol.is_null()).then(|| std::mem::transmute::<*mut c_void, DispatchFn>(symbol))
    };
    let Some(original) = original else {
        crate::phoenix::loader::log_error("bridge: nativeDispatch symbol not found");
        return;
    };
    if ORIGINAL_DISPATCH.set(original).is_err() {
        return;
    }
    unsafe {
        let Some(runtime) =
            load_class(env, guest_host, c"com.discord.nativeapp.bridge.WasmRuntime")
        else {
            crate::phoenix::loader::log_error("bridge: WasmRuntime class not found");
            return;
        };
        let entry = JNINativeMethod {
            name: c"nativeDispatch".as_ptr().cast_mut(),
            signature: c"(J[B)Z".as_ptr().cast_mut(),
            fnPtr: (native_dispatch as *const ()).cast_mut().cast(),
        };
        if jni!(env, RegisterNatives, runtime, &raw const entry, 1) != JNI_OK {
            clear_exception(env);
            crate::phoenix::loader::log_error("bridge: RegisterNatives failed for nativeDispatch");
            return;
        }
    }
    crate::phoenix::loader::log_info("bridge: nativeDispatch re-bound");
}

unsafe extern "system" fn call_void_method_a(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: *const jvalue,
) {
    unsafe {
        let original = table(env).CallVoidMethodA;
        let kind = method_kind(env, obj, method);
        if kind != Method::Other {
            bind_natives(env, obj);
        }
        if kind != Method::ApplyOps {
            return original(env, obj, method, args);
        }
        let batch = read_bytes(env, (*args).l, Some((*args.add(1)).i));
        crate::commands::android::observe_ops(&batch);
        match crate::settings::mobile::rewrite_ops(&batch) {
            Action::Drop => {}
            Action::Pass => original(env, obj, method, args),
            Action::Replace(replaced) => {
                let Some((array, len)) = new_bytes(env, &replaced) else {
                    return original(env, obj, method, args);
                };
                let replaced_args = [jvalue { l: array }, jvalue { i: len }];
                original(env, obj, method, replaced_args.as_ptr());
                jni!(env, DeleteLocalRef, array);
            }
        }
    }
}

unsafe extern "system" fn call_object_method_a(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: *const jvalue,
) -> jobject {
    unsafe {
        let original = table(env).CallObjectMethodA;
        let kind = method_kind(env, obj, method);
        if kind != Method::Other {
            bind_natives(env, obj);
        }
        if kind != Method::Invoke {
            return original(env, obj, method, args);
        }
        remember_guest_host(env, obj, method);
        let request = (*args).l;
        let head = read_bytes(env, request, Some(6));
        if !head.starts_with(&[0, 0, 0, 0]) {
            match crate::phoenix::transport::intercept_call(&head, || read_bytes(env, request, None)) {
                Action::Pass => return original(env, obj, method, args),
                Action::Drop => return ptr::null_mut(),
                Action::Replace(replaced) => {
                    let Some((array, _)) = new_bytes(env, &replaced) else {
                        return original(env, obj, method, args);
                    };
                    let result = original(env, obj, method, [jvalue { l: array }].as_ptr());
                    jni!(env, DeleteLocalRef, array);
                    return result;
                }
            }
        }
        let frame = read_bytes(env, request, None);
        if frame.len() <= 4 {
            return original(env, obj, method, args);
        }
        crate::commands::android::observe_ops(&frame[4..]);
        match crate::settings::mobile::rewrite_ops(&frame[4..]) {
            Action::Drop => ptr::null_mut(),
            Action::Pass => original(env, obj, method, args),
            Action::Replace(replaced) => {
                let mut replaced_frame = Vec::with_capacity(4 + replaced.len());
                replaced_frame.extend_from_slice(&[0; 4]);
                replaced_frame.extend_from_slice(&replaced);
                let Some((array, _)) = new_bytes(env, &replaced_frame) else {
                    return original(env, obj, method, args);
                };
                let result = original(env, obj, method, [jvalue { l: array }].as_ptr());
                jni!(env, DeleteLocalRef, array);
                result
            }
        }
    }
}

unsafe extern "system" fn native_dispatch(
    env: *mut JNIEnv,
    class: jclass,
    handle: jlong,
    frame: jbyteArray,
) -> jboolean {
    let Some(&original) = ORIGINAL_DISPATCH.get() else {
        return JNI_FALSE;
    };
    unsafe {
        let pending = std::mem::take(&mut *DEFERRED.lock().unwrap_or_else(PoisonError::into_inner));
        for queued in pending {
            if let Some((array, _)) = new_bytes(env, &queued) {
                let _ = original(env, class, handle, array);
                jni!(env, DeleteLocalRef, array);
            }
        }

        let mut payload = read_bytes(env, frame, None);
        let mut stripped_wake = false;
        if payload == WAKE_SENTINEL {
            return JNI_TRUE;
        }
        if payload.first() == Some(&4)
            && let Ok(items) = phoenix_wire::decode_dispatch(&payload)
        {
            let wakes = items
                .iter()
                .filter(|item| &payload[item.offset..item.offset + item.len] == WAKE_SENTINEL)
                .map(|item| item.offset)
                .collect::<Vec<_>>();
            if !wakes.is_empty() {
                if wakes.len() == items.len() {
                    return JNI_TRUE;
                }
                payload = phoenix_wire::without_frames(&payload, &wakes);
                stripped_wake = true;
            }
        }

        let mut current = match crate::phoenix::transport::filter_dispatch(&payload) {
            Action::Drop => return JNI_TRUE,
            Action::Pass => stripped_wake.then_some(payload.clone()),
            Action::Replace(rest) => Some(rest),
        };
        current = match crate::commands::android::filter_dispatch(
            current.as_deref().unwrap_or(&payload),
        ) {
            Action::Drop => return JNI_TRUE,
            Action::Pass => current,
            Action::Replace(rest) => Some(rest),
        };
        current =
            match crate::profiles::android::filter_dispatch(current.as_deref().unwrap_or(&payload)) {
                Action::Drop => return JNI_TRUE,
                Action::Pass => current,
                Action::Replace(rest) => Some(rest),
            };
        let next = match crate::settings::mobile::filter_dispatch(
            current.as_deref().unwrap_or(&payload),
        ) {
            Action::Drop => return JNI_TRUE,
            Action::Pass => current,
            Action::Replace(rest) => Some(rest),
        };
        let Some(rest) = next else {
            return original(env, class, handle, frame);
        };
        let Some((array, _)) = new_bytes(env, &rest) else {
            return original(env, class, handle, frame);
        };
        let handled = original(env, class, handle, array);
        jni!(env, DeleteLocalRef, array);
        handled
    }
}
