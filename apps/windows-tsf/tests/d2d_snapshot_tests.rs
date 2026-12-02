//! Automated Direct2D + DirectWrite + WIC offscreen snapshot tests (100%, 150%, 200% DPI)
//! and high-frequency frame render latency benchmark (`P99 < 8.0 ms`).

use std::path::PathBuf;

use tact_core::ime::{InputEngine, KeyEvent, PinyinEngine};
use tact_core::ipc::{ClipboardHistoryEntry, SyncConnectionState};
use tactinput_tsf::pipe_client::ClipboardSnapshot;
use tactinput_tsf::ui::model::{CandidateViewModel, ClipboardViewModel};
use tactinput_tsf::ui::renderer::{D2DRenderer, BASE_DPI};

fn snapshots_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
}

fn build_nihao_candidate_vm() -> CandidateViewModel {
    let mut engine = PinyinEngine::new_builtin();
    for ch in ['n', 'i', 'h', 'a', 'o'] {
        engine.process_key(KeyEvent::char_key(ch));
    }
    let ctx = engine.context();
    assert_eq!(ctx.preedit, "nihao");
    assert!(!ctx.candidates.is_empty());
    assert_eq!(ctx.candidates[0].text, "你好");
    CandidateViewModel::from_context(&ctx, 0)
}

fn build_sample_clipboard_vm() -> ClipboardViewModel {
    let snapshot = ClipboardSnapshot {
        daemon_online: true,
        sync_state: SyncConnectionState::LanAndRelay { peer_count: 2 },
        connected_peers: 2,
        total_history: 3,
        entries: vec![
            ClipboardHistoryEntry {
                id: "clip-1".to_string(),
                text: "你好，TactInput 端到端加密剪贴板同步".to_string(),
                content_hash: "hash1".to_string(),
                source_device_id: "win-desktop".to_string(),
                created_at_ms: 1_700_000_000_000,
                is_local: true,
            },
            ClipboardHistoryEntry {
                id: "clip-2".to_string(),
                text: "cargo test --all-targets && dumpbin /imports".to_string(),
                content_hash: "hash2".to_string(),
                source_device_id: "macos-book".to_string(),
                created_at_ms: 1_700_000_005_000,
                is_local: false,
            },
            ClipboardHistoryEntry {
                id: "clip-3".to_string(),
                text: "Zero-network TSF IME verified on Windows 11".to_string(),
                content_hash: "hash3".to_string(),
                source_device_id: "ios-phone".to_string(),
                created_at_ms: 1_700_000_010_000,
                is_local: false,
            },
        ],
        notice: None,
    };
    ClipboardViewModel::from_snapshot(&snapshot, 0)
}

#[test]
fn d2d_candidate_window_offscreen_snapshots_100_150_200_dpi() {
    let renderer = D2DRenderer::new().expect("Direct2D/DirectWrite/WIC init must succeed");
    let vm = build_nihao_candidate_vm();
    let out_dir = snapshots_dir();

    let mut base_logical: Option<(f32, f32)> = None;

    for (label, dpi) in [
        ("100dpi", 96.0_f32),
        ("150dpi", 144.0_f32),
        ("200dpi", 192.0_f32),
    ] {
        let frame_a = renderer
            .render_candidate_offscreen(&vm, dpi)
            .expect("candidate offscreen render must succeed");
        let frame_b = renderer
            .render_candidate_offscreen(&vm, dpi)
            .expect("repeat candidate offscreen render must succeed");

        // 1. Deterministic pixel-identical snapshot consistency.
        assert_eq!(
            frame_a.width, frame_b.width,
            "width determinism failed at {label}"
        );
        assert_eq!(
            frame_a.height, frame_b.height,
            "height determinism failed at {label}"
        );
        assert_eq!(
            frame_a.bgra_pixels, frame_b.bgra_pixels,
            "Direct2D offscreen render must be byte-deterministic at {label}"
        );

        // 2. Exact DPI scaling verification relative to logical DIP size.
        let scale = dpi / BASE_DPI;
        let expected_w = (frame_a.layout.logical_width * scale).round() as u32;
        let expected_h = (frame_a.layout.logical_height * scale).round() as u32;
        assert_eq!(frame_a.width, expected_w, "scaled pixel width at {label}");
        assert_eq!(frame_a.height, expected_h, "scaled pixel height at {label}");

        if let Some((lw, lh)) = base_logical {
            assert!(
                (frame_a.layout.logical_width - lw).abs() <= 1.0,
                "logical width should remain DPI-independent across scales"
            );
            assert!(
                (frame_a.layout.logical_height - lh).abs() <= 1.0,
                "logical height should remain DPI-independent across scales"
            );
        } else {
            base_logical = Some((frame_a.layout.logical_width, frame_a.layout.logical_height));
        }

        // 3. Zero text truncation, zero clipping, zero item overlap.
        frame_a
            .layout
            .assert_clean_layout()
            .unwrap_or_else(|e| panic!("candidate layout defect at {label}: {e}"));
        assert_eq!(frame_a.layout.item_rects.len(), vm.candidates.len());

        // 4. Hit-testing center of candidate 0 succeeds in physical pixels at this DPI.
        let r0 = frame_a.layout.item_rects[0];
        let cx_px = ((r0.left + r0.right) * 0.5) * scale;
        let cy_px = ((r0.top + r0.bottom) * 0.5) * scale;
        assert_eq!(
            frame_a.layout.hit_test_pixel(cx_px, cy_px),
            Some(0),
            "hit test for candidate 0 at {label}"
        );

        // 5. Non-empty rendered image with rich color depth (card, border, badge, highlight, glyphs).
        assert!(
            frame_a.non_empty_pixel_count() > (frame_a.width * frame_a.height) as usize / 2,
            "rendered candidate frame must not be blank at {label}"
        );
        assert!(
            frame_a.distinct_color_count() >= 8,
            "expected card/border/badge/highlight/glyph tones at {label}, got {}",
            frame_a.distinct_color_count()
        );

        // 6. Export native WIC PNG artifact and verify PNG signature.
        let png_path = out_dir.join(format!("candidate_{label}.png"));
        renderer
            .save_frame_png(&frame_a, &png_path)
            .expect("WIC PNG save must succeed");
        let png_bytes = std::fs::read(&png_path).expect("saved PNG must be readable");
        assert!(
            png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            "saved file must be a valid PNG: {}",
            png_path.display()
        );
    }
}

#[test]
fn d2d_clipboard_popup_offscreen_snapshots_100_150_200_dpi() {
    let renderer = D2DRenderer::new().expect("Direct2D/DirectWrite/WIC init must succeed");
    let vm = build_sample_clipboard_vm();
    let out_dir = snapshots_dir();

    for (label, dpi) in [
        ("100dpi", 96.0_f32),
        ("150dpi", 144.0_f32),
        ("200dpi", 192.0_f32),
    ] {
        let frame_a = renderer
            .render_clipboard_offscreen(&vm, dpi)
            .expect("clipboard offscreen render must succeed");
        let frame_b = renderer
            .render_clipboard_offscreen(&vm, dpi)
            .expect("repeat clipboard offscreen render must succeed");

        assert_eq!(
            frame_a.bgra_pixels, frame_b.bgra_pixels,
            "clipboard offscreen render must be byte-deterministic at {label}"
        );

        let scale = dpi / BASE_DPI;
        assert_eq!(
            frame_a.width,
            (frame_a.layout.logical_width * scale).round() as u32
        );
        assert_eq!(
            frame_a.height,
            (frame_a.layout.logical_height * scale).round() as u32
        );

        frame_a
            .layout
            .assert_clean_layout()
            .unwrap_or_else(|e| panic!("clipboard layout defect at {label}: {e}"));
        assert_eq!(frame_a.layout.item_rects.len(), 3);
        assert!(frame_a.non_empty_pixel_count() > (frame_a.width * frame_a.height) as usize / 2);
        assert!(frame_a.distinct_color_count() >= 8);

        let png_path = out_dir.join(format!("clipboard_{label}.png"));
        renderer
            .save_frame_png(&frame_a, &png_path)
            .expect("WIC PNG save must succeed");
        let png_bytes = std::fs::read(&png_path).expect("saved PNG must be readable");
        assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    }

    // Also validate graceful offline banner popup snapshot.
    let offline_vm = ClipboardViewModel::from_snapshot(
        &ClipboardSnapshot::offline("同步守护进程未运行（纯离线模式）"),
        0,
    );
    let offline_frame = renderer
        .render_clipboard_offscreen(&offline_vm, 144.0)
        .expect("offline clipboard render must succeed");
    offline_frame
        .layout
        .assert_clean_layout()
        .expect("offline clipboard popup layout must have zero clipping");
}

#[test]
fn d2d_frame_latency_benchmark_p99_under_8ms() {
    let renderer = D2DRenderer::new().expect("Direct2D/DirectWrite/WIC init must succeed");
    let dpi = 144.0_f32; // Test under 150% High-DPI workload!

    // Pre-build a realistic sequence of rapid typing candidate frames (>= 30 updates/sec simulation).
    let words = [
        "nihao", "zhongwen", "shurufa", "ceshi", "shijie", "nihao", "zhongguo", "diannao",
    ];
    let mut frames_vm = Vec::new();
    for word in words {
        let mut engine = PinyinEngine::new_builtin();
        for ch in word.chars() {
            engine.process_key(KeyEvent::char_key(ch));
            let ctx = engine.context();
            frames_vm.push(CandidateViewModel::from_context(&ctx, 0));
            if ctx.candidates.len() > 1 {
                frames_vm.push(CandidateViewModel::from_context(&ctx, 1));
            }
        }
    }
    assert!(frames_vm.len() >= 30);

    // Pre-allocate reusable Direct2D WIC surface (mirrors steady-state live HWND render target).
    let mut surface = renderer
        .create_offscreen_surface(900, 160, dpi)
        .expect("create reusable WIC surface");

    // Warm up DirectWrite glyph cache.
    for vm in frames_vm.iter().take(12) {
        let _ = renderer
            .draw_candidate_into_surface(&mut surface, vm)
            .expect("warmup draw");
    }

    // Measure 150 rapid consecutive candidate-update frames.
    let total_frames = 150usize;
    let mut samples_ms = Vec::with_capacity(total_frames);
    for i in 0..total_frames {
        let vm = &frames_vm[i % frames_vm.len()];
        let (metrics, elapsed) = renderer
            .draw_candidate_into_surface(&mut surface, vm)
            .expect("benchmark draw must succeed");
        metrics
            .assert_clean_layout()
            .expect("every benchmark frame must have clean layout");
        samples_ms.push(elapsed.as_secs_f64() * 1000.0);
    }

    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = samples_ms[total_frames / 2];
    let p95 = samples_ms[(total_frames * 95) / 100];
    let p99 = samples_ms[((total_frames * 99) / 100).min(total_frames - 1)];
    let max_ms = *samples_ms.last().unwrap_or(&0.0);

    println!(
        "[D2D Frame Latency @ 150% DPI, N={total_frames}] P50={p50:.3} ms | P95={p95:.3} ms | P99={p99:.3} ms | Max={max_ms:.3} ms"
    );

    assert!(
        p99 < 8.0,
        "Direct2D P99 frame render time must be < 8.0 ms (measured P99={p99:.3} ms, P50={p50:.3} ms, P95={p95:.3} ms)"
    );
}

#[test]
fn d2d_adaptive_page_size_5_7_9_multi_row_100_150_200_dpi() {
    use tactinput_tsf::ui::model::CandidateItem;

    let renderer = D2DRenderer::new().expect("create D2DRenderer");
    for ps in [5usize, 7, 9] {
        let candidates: Vec<CandidateItem> = (0..ps)
            .map(|i| CandidateItem {
                index_label: format!("{}.", i + 1),
                text: match i {
                    0 => "两个方案".to_string(),
                    1 => "良好".to_string(),
                    2 => "亮个相".to_string(),
                    3 => "俩个".to_string(),
                    4 => "粮谷".to_string(),
                    5 => "凉糕".to_string(),
                    6 => "量感".to_string(),
                    7 => "梁国".to_string(),
                    _ => "谅解备忘录".to_string(),
                },
                comment: None,
                is_selected: i == 0,
            })
            .collect();

        let vm = CandidateViewModel {
            mode: tact_core::ime::InputMode::Chinese,
            preedit: "liang'ge".to_string(),
            segmented_preedit: "liang'ge".to_string(),
            candidates,
            selected_index: 0,
            page_index: 0,
            total_pages: 2,
            has_prev_page: false,
            has_next_page: true,
            ..CandidateViewModel::default()
        };

        for (scale_pct, dpi) in [(100, 96.0_f32), (150, 144.0_f32), (200, 192.0_f32)] {
            let frame = renderer
                .render_candidate_offscreen(&vm, dpi)
                .expect("offscreen wrapped render must succeed");
            frame
                .layout
                .assert_clean_layout()
                .unwrap_or_else(|e| panic!("clipping at page_size={ps} {scale_pct}% DPI: {e}"));
            assert_eq!(frame.layout.item_rects.len(), ps);
            assert!(!frame.bgra_pixels.is_empty());
        }
    }

    // Also measure wrapped 9-candidate latency at 150% DPI (< 8ms).
    let vm9 = CandidateViewModel {
        mode: tact_core::ime::InputMode::Chinese,
        preedit: "gong'zuo'wan'shang".to_string(),
        segmented_preedit: "工作|wan'shang".to_string(),
        candidates: (0..9)
            .map(|i| CandidateItem {
                index_label: format!("{}.", i + 1),
                text: format!("候选词组合{}", i + 1),
                comment: None,
                is_selected: i == 0,
            })
            .collect(),
        selected_index: 0,
        page_index: 0,
        total_pages: 3,
        has_prev_page: false,
        has_next_page: true,
        ..CandidateViewModel::default()
    };
    let mut surface = renderer
        .create_offscreen_surface(900, 260, 144.0)
        .expect("create wrapped WIC surface");
    for _ in 0..8 {
        let _ = renderer
            .draw_candidate_into_surface(&mut surface, &vm9)
            .unwrap();
    }
    let mut samples = Vec::with_capacity(60);
    for _ in 0..60 {
        let (m, elapsed) = renderer
            .draw_candidate_into_surface(&mut surface, &vm9)
            .unwrap();
        m.assert_clean_layout().unwrap();
        samples.push(elapsed.as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let p99 = samples[(samples.len() * 99) / 100];
    assert!(p99 < 8.0, "Wrapped 9-item P99 {p99:.3} ms exceeded 8.0 ms");
}

#[test]
fn d2d_horizontal_seven_long_candidates_stay_on_single_row() {
    use tact_core::ime::{CandidateOrientation, CandidateUiConfig};
    use tactinput_tsf::ui::model::CandidateItem;

    let renderer = D2DRenderer::new().expect("create D2DRenderer");
    let long_texts = [
        "我现在就开始处理这个问题",
        "今天天气真不错",
        "端到端加密剪贴板",
        "输入法候选词布局",
        "人工智能辅助开发",
        "开源跨平台输入法",
        "单行显示不换行",
    ];
    let candidates: Vec<CandidateItem> = long_texts
        .iter()
        .enumerate()
        .map(|(i, t)| CandidateItem {
            index_label: format!("{}.", i + 1),
            text: (*t).to_string(),
            comment: Some("pianyi".to_string()),
            is_selected: i == 0,
        })
        .collect();

    let vm = CandidateViewModel {
        mode: tact_core::ime::InputMode::Chinese,
        preedit: "woxianzaijiukaishichuli".to_string(),
        segmented_preedit: "wo'xian'zai'jiu'kai'shi'chu'li".to_string(),
        candidates,
        selected_index: 0,
        page_index: 0,
        total_pages: 2,
        has_prev_page: false,
        has_next_page: true,
        ui: CandidateUiConfig {
            orientation: CandidateOrientation::Horizontal,
            ..CandidateUiConfig::default()
        },
    };

    for (pct, dpi) in [(100, 96.0_f32), (150, 144.0_f32), (200, 192.0_f32)] {
        let frame = renderer
            .render_candidate_offscreen(&vm, dpi)
            .expect("single-row 7-long-candidate render must succeed");
        frame
            .layout
            .assert_clean_layout()
            .unwrap_or_else(|e| panic!("clipping at {pct}% DPI: {e}"));
        assert!(
            !frame
                .layout
                .text_bounds
                .iter()
                .any(|b| b.label.starts_with("mode:")),
            "default CandidateUiConfig must hide mode badge (`中`/`EN`)"
        );
        assert!(
            frame.layout.logical_width <= 1280.0,
            "7-long-candidate bar width {} DIPs exceeded 1280 DIPs at {pct}% DPI",
            frame.layout.logical_width
        );
        assert_eq!(frame.layout.item_rects.len(), 7);
        let first_top = frame.layout.item_rects[0].top;
        let first_bottom = frame.layout.item_rects[0].bottom;
        let scale = dpi / BASE_DPI;
        for (idx, rect) in frame.layout.item_rects.iter().enumerate() {
            assert!(
                (rect.top - first_top).abs() <= 0.01
                    && (rect.bottom - first_bottom).abs() <= 0.01,
                "candidate #{idx} wrapped onto a second row at {pct}% DPI: top={} bottom={} vs first ({}, {})",
                rect.top,
                rect.bottom,
                first_top,
                first_bottom
            );
            let cx_px = ((rect.left + rect.right) * 0.5) * scale;
            let cy_px = ((rect.top + rect.bottom) * 0.5) * scale;
            assert_eq!(frame.layout.hit_test_pixel(cx_px, cy_px), Some(idx));
        }
    }
}
