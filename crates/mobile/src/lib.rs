//! Embeddable DropBridge runtime: C ABI for desktop/iOS shells and JNI exports
//! for Android. The daemon is a library; no external binary is spawned.

use bridge_daemon::{start_endpoint, App, AppConfig};
use serde_json::{json, Value};
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

struct MobileRuntime {
    executor: tokio::runtime::Runtime,
    app: App,
    startup: Value,
}

static RUNTIME: Mutex<Option<MobileRuntime>> = Mutex::new(None);

fn with_app<T>(f: impl FnOnce(&App) -> T) -> Option<T> {
    RUNTIME
        .lock()
        .unwrap()
        .as_ref()
        .map(|service| f(&service.app))
}

fn config(data_dir: &str, port: u16) -> AppConfig {
    let root = PathBuf::from(data_dir);
    AppConfig {
        api_port: port,
        token: hex::encode(rand::random::<[u8; 16]>()),
        share_dir: root.join("shared"),
        spool_dir: root.join("received"),
        alias: "DropBridge".into(),
        guest_ttl: Duration::from_secs(600),
        connect_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(300),
    }
}

/// Starts the daemon in-process. Returns owned JSON with management URL and
/// token, or {"error": ...}. Free with dropbridge_free_string().
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_start(data_dir: *const c_char, port: u16) -> *mut c_char {
    if data_dir.is_null() {
        return std::ptr::null_mut();
    }
    let dir = unsafe { CStr::from_ptr(data_dir) }
        .to_string_lossy()
        .into_owned();
    let mut owner = RUNTIME.lock().unwrap();
    if let Some(service) = owner.as_ref() {
        return CString::new(service.startup.to_string())
            .unwrap()
            .into_raw();
    }
    let result = (|| -> Result<MobileRuntime, bridge_core::BridgeError> {
        let executor = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let cfg = config(&dir, port);
        let app = executor.block_on(async {
            let (app, listener) = start_endpoint(cfg).await?;
            let server = app.clone();
            tokio::spawn(async move {
                let _ = server.serve_with_listener(listener).await;
            });
            Ok::<_, bridge_core::BridgeError>(app)
        })?;
        let startup = json!({
            "managementUrl": app.config.management_url(),
            "token": app.config.token, "dataDir": dir
        });
        Ok(MobileRuntime {
            executor,
            app,
            startup,
        })
    })();
    let text = match result {
        Ok(service) => {
            let text = service.startup.to_string();
            *owner = Some(service);
            text
        }
        Err(error) => json!({"error":error.to_string()}).to_string(),
    };
    CString::new(text).unwrap().into_raw()
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_free_string(value: *mut c_char) {
    if !value.is_null() {
        unsafe { drop(CString::from_raw(value)) };
    }
}

/// Returns the actual management URL including token, or empty string.
#[no_mangle]
pub extern "C" fn dropbridge_management_url() -> *mut c_char {
    let url = RUNTIME
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|service| service.startup["managementUrl"].as_str().map(str::to_owned))
        .unwrap_or_default();
    CString::new(url).unwrap().into_raw()
}

/// Registers platform-granted content URIs; returns JSON array of source IDs.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_enqueue_uris(uris_json: *const c_char) -> *mut c_char {
    if uris_json.is_null() {
        return std::ptr::null_mut();
    }
    let text = unsafe { CStr::from_ptr(uris_json) }
        .to_string_lossy()
        .into_owned();
    let uris: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
    let ids = with_app(|app| app.enqueue_content_uris(uris)).unwrap_or_default();
    CString::new(json!(ids).to_string()).unwrap().into_raw()
}

/// Begins bounded staging for a native file handle. Returns staging ID JSON.
/// JSON snapshot of real transfer sources for native share sheets.
#[no_mangle]
pub extern "C" fn dropbridge_sources_json() -> *mut c_char {
    let value = with_app(|app| json!(app.sources.all())).unwrap_or_else(|| json!([]));
    CString::new(value.to_string()).unwrap().into_raw()
}

/// Retains one registry source while the native share controller consumes its URL.
/// The returned opaque handle has exactly one matching release by the native shell.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_retain_source(id: *const c_char) -> *mut std::ffi::c_void {
    if id.is_null() { return std::ptr::null_mut(); }
    let Ok(id) = (unsafe { CStr::from_ptr(id) }).to_str() else { return std::ptr::null_mut() };
    with_app(|app| bridge_core::source::SourceLease::acquire(app.sources.clone(), id).ok())
        .flatten().map_or(std::ptr::null_mut(), |lease| Box::into_raw(Box::new(lease)).cast())
}

/// # Safety
/// Pass null or a live handle returned by dropbridge_retain_source exactly once.
#[no_mangle]
pub unsafe extern "C" fn dropbridge_release_source(handle: *mut std::ffi::c_void) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle.cast::<bridge_core::source::SourceLease>())) };
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_stage_begin(name: *const c_char, size: u64) -> *mut c_char {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let result = with_app(|app| app.begin_native_stage(&name, size)).unwrap_or(Err(
        bridge_core::BridgeError::Protocol("runtime not started".into()),
    ));
    let value = match result {
        Ok(id) => json!({ "id": id }),
        Err(error) => json!({ "error": error.to_string() }),
    };
    CString::new(value.to_string()).unwrap().into_raw()
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_stage_append(
    id: *const c_char,
    bytes: *const u8,
    len: usize,
) -> *mut c_char {
    if id.is_null() || (len != 0 && bytes.is_null()) || len > isize::MAX as usize {
        return std::ptr::null_mut();
    }
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    let slice = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(bytes, len) }
    };
    let result = with_app(|app| app.append_native_stage(&id, slice)).unwrap_or(Err(
        bridge_core::BridgeError::Protocol("runtime not started".into()),
    ));
    let value = match result {
        Ok(()) => json!({ "ok": true }),
        Err(error) => json!({ "error": error.to_string() }),
    };
    CString::new(value.to_string()).unwrap().into_raw()
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_stage_finish(id: *const c_char) -> *mut c_char {
    if id.is_null() {
        return std::ptr::null_mut();
    }
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    let result = with_app(|app| app.finish_native_stage(&id)).unwrap_or(Err(
        bridge_core::BridgeError::Protocol("runtime not started".into()),
    ));
    let value = match result {
        Ok(source_id) => json!({ "sourceId": source_id }),
        Err(error) => json!({ "error": error.to_string() }),
    };
    CString::new(value.to_string()).unwrap().into_raw()
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn dropbridge_stage_abort(id: *const c_char) -> *mut c_char {
    if id.is_null() {
        return std::ptr::null_mut();
    }
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    let aborted = with_app(|app| app.abort_native_stage(&id)).unwrap_or(false);
    CString::new(json!({ "aborted": aborted }).to_string())
        .unwrap()
        .into_raw()
}

#[no_mangle]
pub extern "C" fn dropbridge_stop() {
    let mut owner = RUNTIME.lock().unwrap();
    if let Some(service) = owner.take() {
        service.executor.block_on(async {
            if tokio::time::timeout(Duration::from_secs(1), service.app.stop_embedded()).await.is_err() {
                eprintln!("DropBridge: receiver shutdown timed out");
            }
        });
        service.executor.shutdown_timeout(Duration::from_secs(1));
    }
}

#[cfg(any(feature = "android-jni", test))]
fn checked_chunk<T>(
    length: Result<i32, &'static str>,
    copy: impl FnOnce(&mut [i8]) -> Result<(), &'static str>,
    append: impl FnOnce(&[i8]) -> T,
) -> Result<T, &'static str> {
    let len = usize::try_from(length?).map_err(|_| "invalid array length")?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| "stage allocation failed")?;
    bytes.resize(len, 0);
    if len > 0 {
        copy(&mut bytes)?;
    }
    Ok(append(&bytes))
}

#[cfg(test)]
mod stage_tests {
    use super::*;

    #[test]
    fn failed_conversion_never_appends() {
        for length in [Err("length"), Ok(-1), Ok(2)] {
            let result: Result<(), _> = checked_chunk(length, |buf| {
                buf[0] = 42;
                Err("copy")
            }, |_| panic!("invalid chunk reached storage"));
            assert!(result.is_err());
        }
        checked_chunk(Ok(2), |buf| {
            buf.copy_from_slice(&[0, -1]);
            Ok(())
        }, |bytes| assert_eq!(bytes, &[0, -1])).unwrap();
        checked_chunk(Ok(0), |_| panic!("empty copy"), |bytes| assert!(bytes.is_empty())).unwrap();
    }

    #[test]
    fn partial_copy_error_allows_clean_abort() {
        let root = std::env::temp_dir().join(format!("stage-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        let app = App::new(config(root.to_str().unwrap(), 0));
        let id = app.begin_native_stage("binary", 4).unwrap();
        app.append_native_stage(&id, &[0, 255]).unwrap();
        let result = checked_chunk(Ok(2), |buf| {
            buf[0] = 7;
            Err("copy")
        }, |buf| app.append_native_stage(&id, &[buf[0] as u8, buf[1] as u8]));
        assert!(result.is_err());
        let part = root.join("received").join(format!(".native-stage-{id}"));
        assert_eq!(std::fs::read(&part).unwrap(), [0, 255]);
        assert!(app.abort_native_stage(&id));
        assert!(!part.exists());
        assert!(app.sources.all().is_empty());
        assert_eq!(app.storage.active_count(), 0);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn null_bytes_only_allowed_for_empty_append() {
        let id = CString::new("absent").unwrap();
        assert!(dropbridge_stage_append(id.as_ptr(), std::ptr::null(), 1).is_null());
        let response = dropbridge_stage_append(id.as_ptr(), std::ptr::null(), 0);
        assert!(!response.is_null());
        let json = unsafe { CStr::from_ptr(response) }.to_str().unwrap();
        assert!(serde_json::from_str::<Value>(json).unwrap()["error"].is_string());
        dropbridge_free_string(response);
    }
}

#[cfg(feature = "android-jni")]
mod android {
    use super::*;
    use jni::objects::JClass;
    use jni::sys::{jint, jstring};
    use jni::JNIEnv;

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_startDaemon(
        mut env: JNIEnv,
        _class: JClass,
        data_dir: jstring,
    ) -> jstring {
        let object = unsafe { jni::objects::JObject::from_raw(data_dir) };
        let path: String = env
            .get_string((&object).into())
            .map(|s| s.into())
            .unwrap_or_default();
        let cpath = CString::new(path).unwrap();
        let result = dropbridge_start(cpath.as_ptr(), 0);
        let value = if result.is_null() {
            "{\"error\":\"startup failed\"}".to_string()
        } else {
            let text = unsafe { CStr::from_ptr(result) }
                .to_string_lossy()
                .into_owned();
            dropbridge_free_string(result);
            text
        };
        env.new_string(value)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_stopDaemon(
        _env: JNIEnv,
        _class: JClass,
    ) {
        dropbridge_stop();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_managementUrl(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        let ptr = dropbridge_management_url();
        let url = if ptr.is_null() {
            String::new()
        } else {
            let value = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            dropbridge_free_string(ptr);
            value
        };
        env.new_string(url)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }

    fn stage_call(
        env: &mut JNIEnv,
        raw: jstring,
        call: impl FnOnce(&mut JNIEnv, &CStr) -> Result<*mut c_char, &'static str>,
    ) -> jstring {
        let result = (|| {
            if raw.is_null() {
                return Err("missing stage argument");
            }
            let object = unsafe { jni::objects::JString::from_raw(raw) };
            let text: String = env.get_string(&object).map_err(|_| "stage string conversion failed")?.into();
            let arg = CString::new(text).map_err(|_| "invalid stage argument")?;
            let ptr = call(env, &arg)?;
            if ptr.is_null() {
                return Err("stage operation failed");
            }
            // All staging replies originate from CString::into_raw in this library.
            let reply = unsafe { CString::from_raw(ptr) };
            env.new_string(reply.to_string_lossy().as_ref())
                .map(|s| s.into_raw())
                .map_err(|_| "stage response conversion failed")
        })();
        match result {
            Ok(value) => value,
            Err(message) => {
                if matches!(env.exception_check(), Ok(false)) {
                    if let Err(error) = env.throw_new("java/io/IOException", message) {
                        eprintln!("DropBridge: cannot raise staging exception: {error}");
                    }
                }
                std::ptr::null_mut()
            }
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_stageBegin(
        mut env: JNIEnv,
        _class: JClass,
        name: jstring,
        size: jni::sys::jlong,
    ) -> jstring {
        stage_call(&mut env, name, |_, name| {
            let size = u64::try_from(size).map_err(|_| "invalid stage size")?;
            Ok(dropbridge_stage_begin(name.as_ptr(), size))
        })
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_stageAppend(
        mut env: JNIEnv,
        _class: JClass,
        id: jstring,
        bytes: jni::sys::jbyteArray,
    ) -> jstring {
        stage_call(&mut env, id, |env, id| {
            if bytes.is_null() {
                return Err("missing stage bytes");
            }
            let array = unsafe { jni::objects::JByteArray::from_raw(bytes) };
            checked_chunk(
                env.get_array_length(&array).map_err(|_| "array length unavailable"),
                |buf| env.get_byte_array_region(&array, 0, buf).map_err(|_| "array copy failed"),
                |buf| dropbridge_stage_append(id.as_ptr(), buf.as_ptr().cast(), buf.len()),
            )
        })
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_stageFinish(
        mut env: JNIEnv,
        _class: JClass,
        id: jstring,
    ) -> jstring {
        stage_call(&mut env, id, |_, id| Ok(dropbridge_stage_finish(id.as_ptr())))
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_stageAbort(
        mut env: JNIEnv,
        _class: JClass,
        id: jstring,
    ) -> jstring {
        stage_call(&mut env, id, |_, id| Ok(dropbridge_stage_abort(id.as_ptr())))
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dropbridge_app_BridgeJni_enqueueUris(
        mut env: JNIEnv,
        _class: JClass,
        uris: jni::sys::jobjectArray,
    ) -> jint {
        let array = unsafe { jni::objects::JObjectArray::from_raw(uris) };
        let mut list: Vec<String> = Vec::new();
        if let Ok(len) = env.get_array_length(&array) {
            for index in 0..len {
                if let Ok(value) = env.get_object_array_element(&array, index) {
                    if let Ok(text) = env.get_string((&value).into()) {
                        list.push(text.into());
                    }
                }
            }
        }
        let json = CString::new(serde_json::to_string(&list).unwrap()).unwrap();
        let ids = dropbridge_enqueue_uris(json.as_ptr());
        let count = if ids.is_null() {
            0
        } else {
            let value = unsafe { CStr::from_ptr(ids) }
                .to_string_lossy()
                .into_owned();
            dropbridge_free_string(ids);
            serde_json::from_str::<Vec<String>>(&value)
                .map(|v| v.len())
                .unwrap_or(0) as jint
        };
        count
    }
}
