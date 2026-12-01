//! Headless multi-session IPC and live shutdown/restart integration tests for `windows-ime-engine`.

#![cfg(windows)]

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tact_core::ime::{
    BinaryDictV2Builder, DictLayerKind, ImeConfig, InputMode, LayeredDictionary, MmapDictV2,
    RawLexiconEntry,
};
use tact_core::ipc::{
    read_frame, write_frame, HostPassthroughEvent, ImeEngineRequest, ImeEngineResponse,
    ImeKeyModifiers,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_PIPE_BUSY};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
use windows_ime_engine::hub::EngineHub;
use windows_ime_engine::server::ImeEngineServer;

static SEQ: AtomicU32 = AtomicU32::new(1);

fn unique_pipe_and_event(tag: &str) -> (String, String) {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    (
        format!(r"\\.\pipe\TactInputImeEngineTest_{tag}_{pid}_{id}"),
        format!(r"Local\TactInputImeEngineTestShutdown_{tag}_{pid}_{id}"),
    )
}

fn make_test_layered_dict(extra_words: &[(&str, &[&str], u32)]) -> Arc<LayeredDictionary> {
    let mut b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    let mut entries = vec![
        RawLexiconEntry {
            text: "你好".to_string(),
            syllables: vec!["ni".to_string(), "hao".to_string()],
            weight: 100_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "世界".to_string(),
            syllables: vec!["shi".to_string(), "jie".to_string()],
            weight: 90_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "输入法".to_string(),
            syllables: vec!["shu".to_string(), "ru".to_string(), "fa".to_string()],
            weight: 85_000,
            is_english: false,
            is_mixed_en: false,
        },
    ];
    for (text, syls, w) in extra_words {
        entries.push(RawLexiconEntry {
            text: (*text).to_string(),
            syllables: syls.iter().map(|s| (*s).to_string()).collect(),
            weight: *w,
            is_english: false,
            is_mixed_en: false,
        });
    }
    b.add_entries(entries);
    let mmap = MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap();
    Arc::new(LayeredDictionary::from_layers(Some(mmap), None, Vec::new()))
}

fn connect_pipe_sync(pipe_name: &str) -> std::fs::File {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe_name) {
            Ok(f) => return f,
            Err(_) => {
                // SAFETY: Checking thread-local error / waiting briefly on pipe availability.
                unsafe {
                    if GetLastError() == ERROR_PIPE_BUSY {
                        let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 50);
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out connecting to test pipe {pipe_name}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn send_req(pipe: &mut std::fs::File, req: &ImeEngineRequest) -> ImeEngineResponse {
    write_frame(pipe, req).expect("write request frame");
    pipe.flush().ok();
    read_frame(pipe).expect("read response frame")
}

#[test]
fn multi_session_typing_shift_toggle_and_user_dict_sharing() {
    let (pipe_name, ev_name) = unique_pipe_and_event("multi");
    let dict = make_test_layered_dict(&[("热词同步", &["re", "ci", "tong", "bu"], 120_000)]);
    let hub = Arc::new(Mutex::new(EngineHub::with_dict(dict, ImeConfig::default())));
    let server = ImeEngineServer::start(&pipe_name, &ev_name, hub).expect("start engine server");

    let mut conn = connect_pipe_sync(&pipe_name);
    let mods = ImeKeyModifiers::default();

    // Session 1 types `recitongbu` + Space -> commits `"热词同步"` and learns it in hub.
    for vk in *b"RECITONGBU" {
        let resp = send_req(
            &mut conn,
            &ImeEngineRequest::KeyDown {
                session_id: 1,
                vk: u16::from(vk),
                modifiers: mods,
                pending_passthrough: None,
                preceding_text: None,
            },
        );
        match resp {
            ImeEngineResponse::Action(act) => assert!(act.eaten),
            other => panic!("unexpected response: {other:?}"),
        }
    }
    let commit = match send_req(
        &mut conn,
        &ImeEngineRequest::KeyDown {
            session_id: 1,
            vk: 0x20,
            modifiers: mods,
            pending_passthrough: None,
            preceding_text: None,
        },
    ) {
        ImeEngineResponse::Action(act) => act,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(commit.commit_text.as_deref(), Some("热词同步"));

    // Session 2 uses initials `rctb` -> sees `"热词同步"` learned from Session 1!
    for vk in *b"RCTB" {
        let _ = send_req(
            &mut conn,
            &ImeEngineRequest::KeyDown {
                session_id: 2,
                vk: u16::from(vk),
                modifiers: mods,
                pending_passthrough: None,
                preceding_text: None,
            },
        );
    }
    let s2_commit = match send_req(
        &mut conn,
        &ImeEngineRequest::SelectCandidate {
            session_id: 2,
            index_on_page: 0,
        },
    ) {
        ImeEngineResponse::Action(act) => act,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(s2_commit.commit_text.as_deref(), Some("热词同步"));

    // Real-TSF Shift tap toggles Session 2 via `confirmed_shift_tap: true` even without KeyDown(VK_SHIFT) IPC,
    // and `pending_passthrough` carries idle host digits (`3.14`) and context breaks across IPC cleanly.
    let up = match send_req(
        &mut conn,
        &ImeEngineRequest::KeyUp {
            session_id: 2,
            vk: 0x10,
            modifiers: mods,
            confirmed_shift_tap: true,
        },
    ) {
        ImeEngineResponse::Action(act) => act,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(up.hints.mode, InputMode::English);

    let back_to_zh = match send_req(
        &mut conn,
        &ImeEngineRequest::KeyUp {
            session_id: 2,
            vk: 0x10,
            modifiers: mods,
            confirmed_shift_tap: true,
        },
    ) {
        ImeEngineResponse::Action(act) => act,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(back_to_zh.hints.mode, InputMode::Chinese);

    let dot_after_digit = match send_req(
        &mut conn,
        &ImeEngineRequest::KeyDown {
            session_id: 2,
            vk: 0xBE,
            modifiers: mods,
            pending_passthrough: Some(HostPassthroughEvent::Char('3')),
            preceding_text: None,
        },
    ) {
        ImeEngineResponse::Action(act) => act,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(dot_after_digit.commit_text.as_deref(), Some("."));

    let dot_after_break = match send_req(
        &mut conn,
        &ImeEngineRequest::KeyDown {
            session_id: 2,
            vk: 0xBE,
            modifiers: mods,
            pending_passthrough: Some(HostPassthroughEvent::BreakContext),
            preceding_text: None,
        },
    ) {
        ImeEngineResponse::Action(act) => act,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(dot_after_break.commit_text.as_deref(), Some("。"));

    let info = send_req(&mut conn, &ImeEngineRequest::GetInfo);
    assert!(matches!(
        info,
        ImeEngineResponse::Info {
            active_sessions: 2,
            ..
        }
    ));

    drop(conn);
    server.shutdown();
}

#[test]
fn live_shutdown_event_stops_server_cleanly_for_seamless_restart() {
    let (pipe_name, ev_name) = unique_pipe_and_event("restart");

    // Start Server v1 (generation 1)
    let dict1 = make_test_layered_dict(&[]);
    let hub1 = Arc::new(Mutex::new(EngineHub::with_dict(
        dict1,
        ImeConfig::default(),
    )));
    hub1.lock().unwrap().set_generation(1);
    let srv1 = ImeEngineServer::start(&pipe_name, &ev_name, hub1).expect("start server 1");

    {
        let mut c1 = connect_pipe_sync(&pipe_name);
        match send_req(&mut c1, &ImeEngineRequest::Ping) {
            ImeEngineResponse::Pong {
                dict_generation: 1, ..
            } => {}
            other => panic!("expected gen 1 pong, got {other:?}"),
        }
    }

    // Signal Win32 shutdown event externally (simulating installer stopping engine).
    let ev_wide: Vec<u16> = ev_name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Signaling existing named shutdown event created by `srv1`.
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ev_wide.as_ptr())).unwrap();
        let _ = std::ptr::null::<c_void>();
        SetEvent(h).unwrap();
        let _ = CloseHandle(h);
    }
    srv1.shutdown();

    // Immediately start Server v2 on the SAME pipe & event name (generation 2)!
    let dict2 = make_test_layered_dict(&[("热更新词条", &["re", "geng", "xin"], 150_000)]);
    let hub2 = Arc::new(Mutex::new(EngineHub::with_dict(
        dict2,
        ImeConfig::default(),
    )));
    hub2.lock().unwrap().set_generation(2);
    let srv2 = ImeEngineServer::start(&pipe_name, &ev_name, hub2).expect("start server 2");

    let mut c2 = connect_pipe_sync(&pipe_name);
    match send_req(&mut c2, &ImeEngineRequest::Ping) {
        ImeEngineResponse::Pong {
            dict_generation: 2, ..
        } => {}
        other => panic!("expected gen 2 pong, got {other:?}"),
    }

    drop(c2);
    srv2.shutdown();
}

#[test]
fn hub_applies_surrounding_text_host_app_and_persists_personal_bigrams() {
    use tact_core::ime::{ImeConfig, RawBigramEntry};
    use windows_ime_engine::hot_reload::HotReloadWatcher;

    let (pipe_name, ev_name) = unique_pipe_and_event("context");
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let data_dir = std::env::temp_dir().join(format!("tact_engine_ctx_{pid}_{seq}"));
    let _ = std::fs::remove_dir_all(&data_dir);
    std::fs::create_dir_all(data_dir.join("dicts").join("packs")).unwrap();

    let mut base_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    base_b.add_entries([
        RawLexiconEntry {
            text: "慢慢".to_string(),
            syllables: vec!["man".into(), "man".into()],
            weight: 40_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "的".to_string(),
            syllables: vec!["de".into()],
            weight: 180_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "地".to_string(),
            syllables: vec!["de".into()],
            weight: 25_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "打".to_string(),
            syllables: vec!["da".into()],
            weight: 40_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "神原".to_string(),
            syllables: vec!["shen".into(), "yuan".into()],
            weight: 5_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "深渊".to_string(),
            syllables: vec!["shen".into(), "yuan".into()],
            weight: 2_500,
            is_english: false,
            is_mixed_en: false,
        },
    ]);
    base_b.add_bigrams([RawBigramEntry {
        prev_text: "慢慢".to_string(),
        next_text: "地".to_string(),
        count: 4500,
    }]);
    base_b
        .write_to_file(data_dir.join("dicts").join("base_zh.tactdict"))
        .unwrap();

    let hub = Arc::new(Mutex::new(EngineHub::with_watcher(
        HotReloadWatcher::new(data_dir.clone(), None),
        None,
    )));
    let srv = ImeEngineServer::start(&pipe_name, &ev_name, Arc::clone(&hub)).expect("start server");
    let mut conn = connect_pipe_sync(&pipe_name);
    let mods = ImeKeyModifiers::default();

    let hints = send_req(
        &mut conn,
        &ImeEngineRequest::FocusGained {
            session_id: 1,
            host_app: Some("code.exe".to_string()),
        },
    );
    assert!(matches!(hints, ImeEngineResponse::Hints(_)));

    let _ = send_req(
        &mut conn,
        &ImeEngineRequest::KeyDown {
            session_id: 1,
            vk: u16::from(b'D'),
            modifiers: mods,
            pending_passthrough: None,
            preceding_text: Some("我们慢慢".to_string()),
        },
    );
    let act = match send_req(
        &mut conn,
        &ImeEngineRequest::KeyDown {
            session_id: 1,
            vk: u16::from(b'E'),
            modifiers: mods,
            pending_passthrough: None,
            preceding_text: None,
        },
    ) {
        ImeEngineResponse::Action(a) => a,
        other => panic!("unexpected action: {other:?}"),
    };
    assert_eq!(act.context.candidates[0].text, "地");
    let _ = send_req(&mut conn, &ImeEngineRequest::Reset { session_id: 1 });

    // Teach personal bigram `"打" -> "深渊"` in Session 1, verify Session 2 sees it.
    for vk in b"DA" {
        let _ = send_req(
            &mut conn,
            &ImeEngineRequest::KeyDown {
                session_id: 1,
                vk: u16::from(*vk),
                modifiers: mods,
                pending_passthrough: None,
                preceding_text: None,
            },
        );
    }
    let _ = send_req(
        &mut conn,
        &ImeEngineRequest::SelectCandidate {
            session_id: 1,
            index_on_page: 0,
        },
    );
    for vk in b"SHENYUAN" {
        let _ = send_req(
            &mut conn,
            &ImeEngineRequest::KeyDown {
                session_id: 1,
                vk: u16::from(*vk),
                modifiers: mods,
                pending_passthrough: None,
                preceding_text: None,
            },
        );
    }
    let _ = send_req(
        &mut conn,
        &ImeEngineRequest::SelectCandidate {
            session_id: 1,
            index_on_page: 1,
        },
    );

    for (idx, vk) in b"SHENYUAN".iter().enumerate() {
        let resp = send_req(
            &mut conn,
            &ImeEngineRequest::KeyDown {
                session_id: 2,
                vk: u16::from(*vk),
                modifiers: mods,
                pending_passthrough: None,
                preceding_text: if idx == 0 {
                    Some("晚上去打".to_string())
                } else {
                    None
                },
            },
        );
        if idx + 1 == b"SHENYUAN".len() {
            if let ImeEngineResponse::Action(a) = resp {
                assert_eq!(a.context.candidates[0].text, "深渊");
            }
        }
    }

    drop(conn);
    srv.shutdown();
    drop(hub);
    assert!(data_dir.join("user_context_bigrams.json").is_file());

    let _ = ImeConfig::default();
    let mut hub2 = EngineHub::with_watcher(HotReloadWatcher::new(data_dir.clone(), None), None);
    let mut act2 = None;
    for (idx, vk) in b"SHENYUAN".iter().enumerate() {
        let resp = hub2.handle_request(ImeEngineRequest::KeyDown {
            session_id: 9,
            vk: u16::from(*vk),
            modifiers: mods,
            pending_passthrough: None,
            preceding_text: if idx == 0 {
                Some("打".to_string())
            } else {
                None
            },
        });
        if let ImeEngineResponse::Action(a) = resp {
            act2 = Some(a);
        }
    }
    assert_eq!(
        act2.unwrap().context.candidates[0].text,
        "深渊",
        "restarted EngineHub must reload persisted personal bigrams from disk"
    );

    drop(hub2);
    let _ = std::fs::remove_dir_all(&data_dir);
}
