//! JNI exports for `org.aethervpn.app.vpn.NativeAvp` (see AvpBackend.kt).
//! Handles are positive integers; 0 or negative means "no tunnel".

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::bridge::{self, Protect, Tunnel};

fn handles() -> &'static Mutex<HashMap<i64, Arc<Tunnel>>> {
    static H: OnceLock<Mutex<HashMap<i64, Arc<Tunnel>>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

static NEXT: AtomicI64 = AtomicI64::new(1);

fn get(h: jlong) -> Option<Arc<Tunnel>> {
    handles().lock().unwrap().get(&h).cloned()
}

/// Wraps `Callbacks.protectSocket(int): boolean`. Called from runtime
/// threads, which are attached to the JVM on first use.
fn protect_fn(env: &mut JNIEnv, callbacks: &JObject) -> jni::errors::Result<Protect> {
    let vm = env.get_java_vm()?;
    let cb = env.new_global_ref(callbacks)?;
    Ok(Arc::new(move |fd: i32| {
        let Ok(mut env) = vm.attach_current_thread_permanently() else {
            return false;
        };
        match env
            .call_method(cb.as_obj(), "protectSocket", "(I)Z", &[JValue::Int(fd)])
            .and_then(|v| v.z())
        {
            Ok(ok) => ok,
            Err(_) => {
                let _ = env.exception_clear();
                false
            }
        }
    }))
}

fn to_jstring(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_org_aethervpn_app_vpn_NativeAvp_start<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    config: JString<'l>,
    callbacks: JObject<'l>,
) -> jlong {
    let Ok(cfg) = env.get_string(&config).map(String::from) else {
        return -1;
    };
    let Ok(protect) = protect_fn(&mut env, &callbacks) else {
        return -1;
    };
    let t = Tunnel::start(&cfg, protect);
    let h = NEXT.fetch_add(1, Ordering::Relaxed);
    handles().lock().unwrap().insert(h, t);
    h
}

#[no_mangle]
pub extern "system" fn Java_org_aethervpn_app_vpn_NativeAvp_status<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jstring {
    let json = match get(handle) {
        Some(t) => t.status_json(),
        None => r#"{"state":"closed","kind":"local"}"#.to_string(),
    };
    to_jstring(&mut env, &json)
}

#[no_mangle]
pub extern "system" fn Java_org_aethervpn_app_vpn_NativeAvp_attachTun<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    fd: jint,
) -> jboolean {
    match get(handle) {
        Some(t) if t.attach_tun(fd) => JNI_TRUE,
        Some(_) => JNI_FALSE,
        None => {
            // SAFETY: Kotlin transferred ownership of fd; nobody else closes it.
            unsafe { libc::close(fd) };
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_org_aethervpn_app_vpn_NativeAvp_rebind<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jboolean {
    match get(handle) {
        Some(t) if t.rebind() => JNI_TRUE,
        _ => JNI_FALSE,
    }
}

#[no_mangle]
pub extern "system" fn Java_org_aethervpn_app_vpn_NativeAvp_stop<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) {
    let t = handles().lock().unwrap().remove(&handle);
    if let Some(t) = t {
        t.stop();
    }
}

#[no_mangle]
pub extern "system" fn Java_org_aethervpn_app_vpn_NativeAvp_probe<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    config: JString<'l>,
    callbacks: JObject<'l>,
) -> jstring {
    let result = match (
        env.get_string(&config).map(String::from),
        protect_fn(&mut env, &callbacks),
    ) {
        (Ok(cfg), Ok(protect)) => bridge::probe(&cfg, protect),
        _ => bridge::ProbeResult {
            outcome: "failed",
            rtt_ms: None,
            kind: Some("local_error".into()),
            detail: Some("JNI argument error".into()),
        },
    };
    let json = serde_json::to_string(&result).unwrap_or_else(|_| r#"{"outcome":"failed"}"#.into());
    to_jstring(&mut env, &json)
}
