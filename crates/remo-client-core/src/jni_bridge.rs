#[cfg(feature = "android")]
mod jni_impl {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, OnceLock};

    use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
    use jni::sys::{jboolean, jint, jshort, jstring};
    use jni::{JNIEnv, JavaVM};
    use remo_proto::codec::VideoCodec;
    use remo_proto::control::{MediaCommand, NotificationEvent, PowerCommand};
    use remo_proto::input::{GamepadState, InputEvent};

    use crate::engine::{ClientCallbacks, ClientEngine};

    static ENGINE: OnceLock<Mutex<Option<ClientEngine>>> = OnceLock::new();

    fn engine_slot() -> &'static Mutex<Option<ClientEngine>> {
        ENGINE.get_or_init(|| Mutex::new(None))
    }

    fn lock_engine() -> std::sync::MutexGuard<'static, Option<ClientEngine>> {
        engine_slot().lock().unwrap_or_else(|e| e.into_inner())
    }

    struct JniCallbacks {
        jvm: JavaVM,
        target: GlobalRef,
    }

    impl JniCallbacks {
        fn with_env<F: FnOnce(&mut JNIEnv, &JObject)>(&self, f: F) {
            match self.jvm.attach_current_thread_as_daemon() {
                Ok(mut env) => {
                    let frame_res = env.with_local_frame(16, |env| {
                        f(env, self.target.as_obj());
                        if env.exception_check().unwrap_or(false) {
                            let detail = env
                                .exception_occurred()
                                .ok()
                                .and_then(|exc| {
                                    let _ = env.exception_clear();
                                    let s = env
                                        .call_method(&exc, "toString", "()Ljava/lang/String;", &[])
                                        .and_then(|v| v.l())
                                        .ok()
                                        .and_then(|obj| {
                                            let jstr = JString::from(obj);
                                            env.get_string(&jstr).ok().map(String::from)
                                        });
                                    if env.exception_check().unwrap_or(false) {
                                        let _ = env.exception_clear();
                                    }
                                    s
                                })
                                .unwrap_or_else(|| "unknown Java exception".into());
                            crate::engine::log_platform(
                                true,
                                "RemoJni",
                                &format!("Cleared Java exception during JNI callback: {detail}"),
                            );
                        }
                        Ok::<_, jni::errors::Error>(())
                    });
                    if let Err(e) = frame_res {
                        crate::engine::log_platform(
                            true,
                            "RemoJni",
                            &format!("JNI local frame failed: {e}"),
                        );
                    }
                }
                Err(e) => {
                    crate::engine::log_platform(
                        true,
                        "RemoJni",
                        &format!("attach_current_thread_as_daemon failed: {e}"),
                    );
                }
            }
        }

        fn log_if_non_java_err<T>(method: &str, res: jni::errors::Result<T>) {
            if let Err(e) = res {
                if !matches!(e, jni::errors::Error::JavaException) {
                    crate::engine::log_platform(
                        true,
                        "RemoJni",
                        &format!("JNI call_method {method} failed: {e}"),
                    );
                }
            }
        }
    }

    impl ClientCallbacks for JniCallbacks {
        fn on_connected(&self, host_name: String, codecs_csv: String, paired: bool) {
            self.with_env(|env, obj| {
                if let (Ok(h), Ok(c)) = (env.new_string(host_name), env.new_string(codecs_csv)) {
                    let _ = env.call_method(
                        obj,
                        "onConnected",
                        "(Ljava/lang/String;Ljava/lang/String;Z)V",
                        &[
                            JValue::Object(&h.into()),
                            JValue::Object(&c.into()),
                            JValue::Bool(if paired { 1 } else { 0 }),
                        ],
                    );
                }
            });
        }

        fn on_pairing_pin(&self, sas_pin: String) {
            self.with_env(|env, obj| {
                if let Ok(p) = env.new_string(sas_pin) {
                    let _ = env.call_method(
                        obj,
                        "onPairingPin",
                        "(Ljava/lang/String;)V",
                        &[JValue::Object(&p.into())],
                    );
                }
            });
        }

        fn on_paired(&self, success: bool, reason: String) {
            self.with_env(|env, obj| {
                if let Ok(r) = env.new_string(reason) {
                    let _ = env.call_method(
                        obj,
                        "onPaired",
                        "(ZLjava/lang/String;)V",
                        &[
                            JValue::Bool(if success { 1 } else { 0 }),
                            JValue::Object(&r.into()),
                        ],
                    );
                }
            });
        }

        fn on_stream_ready(&self, codec: String, width: u32, height: u32, fps: u32) {
            self.with_env(|env, obj| {
                if let Ok(c) = env.new_string(codec) {
                    let res = env.call_method(
                        obj,
                        "onStreamReady",
                        "(Ljava/lang/String;III)V",
                        &[
                            JValue::Object(&c.into()),
                            JValue::Int(width as i32),
                            JValue::Int(height as i32),
                            JValue::Int(fps as i32),
                        ],
                    );
                    Self::log_if_non_java_err("onStreamReady", res);
                }
            });
        }

        fn on_video_frame(&self, data: &[u8], keyframe: bool) {
            self.with_env(|env, obj| {
                if let Ok(arr) = env.byte_array_from_slice(data) {
                    let res = env.call_method(
                        obj,
                        "onVideoFrame",
                        "([BZ)V",
                        &[
                            JValue::Object(&arr.into()),
                            JValue::Bool(if keyframe { 1 } else { 0 }),
                        ],
                    );
                    Self::log_if_non_java_err("onVideoFrame", res);
                }
            });
        }

        fn on_audio_pcm(&self, samples: &[i16]) {
            self.with_env(|env, obj| {
                if let Ok(arr) = env.new_short_array(samples.len() as i32) {
                    let _ = env.set_short_array_region(&arr, 0, samples);
                    let _ = env.call_method(
                        obj,
                        "onAudioPcm",
                        "([S)V",
                        &[JValue::Object(&arr.into())],
                    );
                }
            });
        }

        fn on_rumble(&self, slot: u8, large_motor: u8, small_motor: u8) {
            self.with_env(|env, obj| {
                let _ = env.call_method(
                    obj,
                    "onRumble",
                    "(III)V",
                    &[
                        JValue::Int(slot as i32),
                        JValue::Int(large_motor as i32),
                        JValue::Int(small_motor as i32),
                    ],
                );
            });
        }

        fn on_stats(&self, rtt_ms: u32, fec_recovered: u32, dropped: u32) {
            self.with_env(|env, obj| {
                let _ = env.call_method(
                    obj,
                    "onStats",
                    "(III)V",
                    &[
                        JValue::Int(rtt_ms.min(i32::MAX as u32) as i32),
                        JValue::Int(fec_recovered.min(i32::MAX as u32) as i32),
                        JValue::Int(dropped.min(i32::MAX as u32) as i32),
                    ],
                );
            });
        }

        fn on_clipboard(&self, text: String) {
            self.with_env(|env, obj| {
                if let Ok(t) = env.new_string(text) {
                    let _ = env.call_method(
                        obj,
                        "onClipboard",
                        "(Ljava/lang/String;)V",
                        &[JValue::Object(&t.into())],
                    );
                }
            });
        }

        fn on_file_done(&self, transfer_id: String, ok: bool, message: String) {
            self.with_env(|env, obj| {
                if let (Ok(tid), Ok(msg)) = (env.new_string(transfer_id), env.new_string(message)) {
                    let _ = env.call_method(
                        obj,
                        "onFileDone",
                        "(Ljava/lang/String;ZLjava/lang/String;)V",
                        &[
                            JValue::Object(&tid.into()),
                            JValue::Bool(if ok { 1 } else { 0 }),
                            JValue::Object(&msg.into()),
                        ],
                    );
                }
            });
        }

        fn on_error(&self, message: String) {
            self.with_env(|env, obj| {
                if let Ok(m) = env.new_string(message) {
                    let res = env.call_method(
                        obj,
                        "onError",
                        "(Ljava/lang/String;)V",
                        &[JValue::Object(&m.into())],
                    );
                    Self::log_if_non_java_err("onError", res);
                }
            });
        }

        fn on_disconnected(&self, reason: String) {
            self.with_env(|env, obj| {
                if let Ok(r) = env.new_string(reason) {
                    let res = env.call_method(
                        obj,
                        "onDisconnected",
                        "(Ljava/lang/String;)V",
                        &[JValue::Object(&r.into())],
                    );
                    Self::log_if_non_java_err("onDisconnected", res);
                }
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeInit(
        mut env: JNIEnv,
        _class: JClass,
        data_dir: JString,
        device_name: JString,
    ) -> jstring {
        let dir_str: String = env.get_string(&data_dir).map(Into::into).unwrap_or_default();
        let name_str: String = env.get_string(&device_name).map(Into::into).unwrap_or_else(|_| "Android".into());
        let res = match ClientEngine::new(PathBuf::from(dir_str), name_str) {
            Ok(eng) => {
                let fp = eng.fingerprint_hex();
                let prev = {
                    let mut slot = lock_engine();
                    slot.replace(eng)
                };
                // Не дропаємо старий Tokio Runtime на UI-потоці під м'ютексом.
                if let Some(mut old) = prev {
                    std::thread::spawn(move || {
                        old.disconnect();
                        drop(old);
                    });
                }
                fp
            }
            Err(e) => format!("ERR:{e}"),
        };
        match env.new_string(res) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeConnect(
        mut env: JNIEnv,
        _class: JClass,
        host_ip: JString,
        ctl_port: jint,
        decoders_csv: JString,
        callback: JObject,
    ) {
        let Ok(jvm) = env.get_java_vm() else { return };
        let Ok(target) = env.new_global_ref(callback) else { return };
        let ip: String = env.get_string(&host_ip).map(Into::into).unwrap_or_default();
        let dec: String = env.get_string(&decoders_csv).map(Into::into).unwrap_or_else(|_| "h264".into());
        let cb = Arc::new(JniCallbacks { jvm, target });
        let Ok(port) = u16::try_from(ctl_port) else {
            cb.on_error(format!("Invalid port: {ctl_port}"));
            cb.on_disconnected("invalid port".into());
            return;
        };
        if port == 0 {
            cb.on_error("Invalid port: 0".into());
            cb.on_disconnected("invalid port".into());
            return;
        }
        if let Some(eng) = lock_engine().as_mut() {
            eng.connect(ip, port, dec, cb);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeConfirmPairing(
        _env: JNIEnv,
        _class: JClass,
        accepted: jboolean,
    ) {
        if let Some(eng) = lock_engine().as_mut() {
            eng.confirm_pairing(accepted != 0);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeForceIdr(
        _env: JNIEnv,
        _class: JClass,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.force_idr();
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeForgetCurrentHost(
        _env: JNIEnv,
        _class: JClass,
    ) {
        if let Some(eng) = lock_engine().as_mut() {
            eng.forget_current_host();
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeStartStream(
        mut env: JNIEnv,
        _class: JClass,
        display_index: jint,
        width: jint,
        height: jint,
        fps: jint,
        bitrate_kbps: jint,
        codec_token: JString,
        audio_enabled: jboolean,
        fec_percent: jint,
    ) {
        let tok: String = env.get_string(&codec_token).map(Into::into).unwrap_or_default();
        let codec = VideoCodec::from_txt_token(&tok).unwrap_or(VideoCodec::Hevc);
        if let Some(eng) = lock_engine().as_mut() {
            eng.start_stream(
                display_index.max(0) as u32,
                width.max(0) as u32,
                height.max(0) as u32,
                fps.clamp(30, 144) as u32,
                bitrate_kbps.clamp(2000, 120_000) as u32,
                codec,
                audio_enabled != 0,
                fec_percent.clamp(5, 50) as u8,
            );
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeStopStream(
        _env: JNIEnv,
        _class: JClass,
    ) {
        if let Some(eng) = lock_engine().as_mut() {
            eng.stop_stream();
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeDisconnect(
        _env: JNIEnv,
        _class: JClass,
    ) {
        if let Some(eng) = lock_engine().as_mut() {
            eng.disconnect();
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendMouseRelative(
        _env: JNIEnv,
        _class: JClass,
        dx: jint,
        dy: jint,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_input(InputEvent::MouseMoveRelative {
                dx: dx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                dy: dy.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendMouseAbsolute(
        _env: JNIEnv,
        _class: JClass,
        x_norm: jint,
        y_norm: jint,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_input(InputEvent::MouseMoveAbsolute {
                x_norm: x_norm.clamp(0, u16::MAX as i32) as u16,
                y_norm: y_norm.clamp(0, u16::MAX as i32) as u16,
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendMouseButton(
        _env: JNIEnv,
        _class: JClass,
        button: jint,
        down: jboolean,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_input(InputEvent::MouseButton {
                button: button as u8,
                down: down != 0,
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendMouseWheel(
        _env: JNIEnv,
        _class: JClass,
        dx: jint,
        dy: jint,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_input(InputEvent::MouseWheel {
                delta_x: dx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                delta_y: dy.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendKey(
        _env: JNIEnv,
        _class: JClass,
        scan_code: jint,
        extended: jboolean,
        down: jboolean,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_input(InputEvent::KeyEvent {
                scan_code: scan_code as u16,
                extended: extended != 0,
                down: down != 0,
            });
        }
    }

    #[no_mangle]
    #[allow(clippy::too_many_arguments)]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendGamepad(
        _env: JNIEnv,
        _class: JClass,
        slot: jint,
        buttons: jint,
        lt: jint,
        rt: jint,
        lx: jshort,
        ly: jshort,
        rx: jshort,
        ry: jshort,
    ) {
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_gamepad(GamepadState {
                slot: slot.clamp(0, 3) as u8,
                buttons: buttons as u16,
                left_trigger: lt.clamp(0, 255) as u8,
                right_trigger: rt.clamp(0, 255) as u8,
                thumb_lx: lx,
                thumb_ly: ly,
                thumb_rx: rx,
                thumb_ry: ry,
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendClipboard(
        mut env: JNIEnv,
        _class: JClass,
        text: JString,
    ) {
        let s: String = env.get_string(&text).map(Into::into).unwrap_or_default();
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_clipboard(s);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendMediaCommand(
        _env: JNIEnv,
        _class: JClass,
        cmd_id: jint,
        volume_pct: jint,
    ) {
        let cmd = match cmd_id {
            0 => MediaCommand::PlayPause,
            1 => MediaCommand::Next,
            2 => MediaCommand::Previous,
            3 => MediaCommand::Stop,
            4 => MediaCommand::VolumeUp,
            5 => MediaCommand::VolumeDown,
            6 => MediaCommand::ToggleMute,
            7 => MediaCommand::SetVolumePercent(volume_pct.clamp(0, 100) as u8),
            _ => return,
        };
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_media(cmd);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendPowerCommand(
        _env: JNIEnv,
        _class: JClass,
        cmd_id: jint,
    ) {
        let cmd = match cmd_id {
            0 => PowerCommand::LockWorkstation,
            1 => PowerCommand::TurnOffDisplay,
            2 => PowerCommand::Sleep,
            _ => return,
        };
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_power(cmd);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendNotification(
        mut env: JNIEnv,
        _class: JClass,
        app_name: JString,
        title: JString,
        body: JString,
    ) {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static NOTIF_SEQ: AtomicU64 = AtomicU64::new(1);

        let app: String = env.get_string(&app_name).map(Into::into).unwrap_or_default();
        let t: String = env.get_string(&title).map(Into::into).unwrap_or_default();
        let b: String = env.get_string(&body).map(Into::into).unwrap_or_default();
        if t.is_empty() && b.is_empty() {
            return;
        }
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let seq = NOTIF_SEQ.fetch_add(1, Ordering::Relaxed);
        if let Some(eng) = lock_engine().as_ref() {
            eng.send_notification(NotificationEvent {
                id: format!("android-{ts_ms}-{seq}"),
                app_name: app,
                title: t,
                body: b,
                timestamp_unix_ms: ts_ms,
                silent: false,
            });
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_dev_remo_core_NativeBridge_nativeSendFile(
        mut env: JNIEnv,
        _class: JClass,
        file_path: JString,
        transfer_id: JString,
        mime_type: JString,
    ) -> jboolean {
        let path: String = env.get_string(&file_path).map(Into::into).unwrap_or_default();
        let tid: String = env.get_string(&transfer_id).map(Into::into).unwrap_or_default();
        let mime: String = env.get_string(&mime_type).map(Into::into).unwrap_or_else(|_| "application/octet-stream".into());
        let ok = lock_engine()
            .as_ref()
            .map(|eng| eng.offer_file(PathBuf::from(path), tid, mime).is_ok())
            .unwrap_or(false);
        if ok { 1 } else { 0 }
    }
}
