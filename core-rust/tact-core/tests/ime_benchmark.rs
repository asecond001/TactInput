//! Headless IME V2 accuracy & performance benchmark suite (`ime-v2.md` §5 Phase B).
//!
//! Runs 225+ test cases covering regression disambiguation, 6–16 syllable whole sentences,
//! all 13 fuzzy Pinyin pairs (with zero exact-match regression), mixed Chinese-English,
//! inline capital English, smart digit punctuation, configurable page sizes (`1, 5, 7, 9`),
//! 300k+ entry compilation timing (`< 10s`), lookup latency (`< 50µs`), and full-fuzzy
//! single-key decoding latency (`P99 < 5.0 ms`).

use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tact_core::ime::compiler::{
    parse_bigram_tsv, parse_plain_txt, BinaryDictV2Builder, RawLexiconEntry,
};
use tact_core::ime::config::{ChineseScriptMode, FuzzyPinyinConfig, ImeConfig};
use tact_core::ime::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};
use tact_core::ime::{InputEngine, KeyCode, KeyEvent, PinyinEngineV2};

#[derive(Debug, Deserialize)]
struct BenchmarkSuite {
    cases: Vec<BenchCase>,
}

#[derive(Debug, Deserialize)]
struct BenchCase {
    id: String,
    category: String,
    input: String,
    expected: String,
    #[serde(default)]
    also_in_top3: Option<String>,
    #[serde(default)]
    fuzzy: Option<bool>,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn load_production_or_curated_dict() -> (Arc<LayeredDictionary>, bool) {
    let root = repo_root();
    let base_zh_path = root.join("assets").join("dicts").join("base_zh.tactdict");
    let base_en_path = root.join("assets").join("dicts").join("base_en.tactdict");

    if base_zh_path.is_file() && base_en_path.is_file() {
        let zh = MmapDictV2::open(&base_zh_path).expect("open base_zh.tactdict");
        let en = MmapDictV2::open(&base_en_path).expect("open base_en.tactdict");
        return (
            Arc::new(LayeredDictionary::from_layers(
                Some(zh),
                Some(en),
                Vec::new(),
            )),
            true,
        );
    }

    // Fallback for clean CI checkouts where `assets/dicts/*.tactdict` are not checked in:
    // compile directly from tracked curated seeds (`curated_nouns.txt`, `curated_zh.txt`,
    // `curated_en.txt`, `curated_bigrams.tsv`).
    let zh_txt = fs::read_to_string(root.join("assets").join("dicts").join("curated_zh.txt"))
        .expect("read curated_zh.txt");
    let nouns_txt = fs::read_to_string(root.join("assets").join("dicts").join("curated_nouns.txt"))
        .unwrap_or_default();
    let en_txt = fs::read_to_string(root.join("assets").join("dicts").join("curated_en.txt"))
        .expect("read curated_en.txt");
    let bg_tsv = fs::read_to_string(
        root.join("assets")
            .join("dicts")
            .join("curated_bigrams.tsv"),
    )
    .expect("read curated_bigrams.tsv");

    let mut zh_builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    if !nouns_txt.is_empty() {
        zh_builder.add_entries(parse_plain_txt(&nouns_txt, None, false).unwrap());
    }
    zh_builder.add_entries(parse_plain_txt(&zh_txt, None, false).unwrap());
    zh_builder.add_bigrams(parse_bigram_tsv(&bg_tsv).unwrap());
    let zh = MmapDictV2::from_bytes(Arc::from(zh_builder.build().unwrap())).unwrap();

    let mut en_builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
    en_builder.add_entries(parse_plain_txt(&en_txt, None, true).unwrap());
    let en = MmapDictV2::from_bytes(Arc::from(en_builder.build().unwrap())).unwrap();

    (
        Arc::new(LayeredDictionary::from_layers(
            Some(zh),
            Some(en),
            Vec::new(),
        )),
        false,
    )
}

#[test]
fn ime_benchmark_200_plus_cases_accuracy_and_features() {
    let cases_path = repo_root()
        .join("tests")
        .join("ime_benchmark")
        .join("cases.json");
    let suite: BenchmarkSuite =
        serde_json::from_str(&fs::read_to_string(&cases_path).expect("read cases.json"))
            .expect("parse cases.json");
    assert!(
        suite.cases.len() >= 200,
        "expected >= 200 benchmark cases, found {}",
        suite.cases.len()
    );

    let (dict, is_full_320k) = load_production_or_curated_dict();
    let cfg_exact = ImeConfig {
        page_size: 5,
        ..ImeConfig::default()
    };
    let cfg_fuzzy = ImeConfig {
        page_size: 5,
        fuzzy: FuzzyPinyinConfig::all_enabled(),
        ..ImeConfig::default()
    };

    let mut eng_exact = PinyinEngineV2::with_layered_dict(Arc::clone(&dict), cfg_exact);
    let mut eng_fuzzy = PinyinEngineV2::with_layered_dict(Arc::clone(&dict), cfg_fuzzy);

    let mut top1_hits = 0usize;
    let mut top3_hits = 0usize;
    let mut misses = Vec::new();

    for case in &suite.cases {
        let engine = if case.fuzzy.unwrap_or(false) {
            &mut eng_fuzzy
        } else {
            &mut eng_exact
        };
        engine.reset();
        for ch in case.input.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let all = engine.all_candidates();
        let top1 = all.first().map(|c| c.text.as_str()).unwrap_or("");
        let in_top3 = all.iter().take(3).any(|c| c.text == case.expected);

        if top1 == case.expected {
            top1_hits += 1;
        } else {
            misses.push(format!(
                "[{}] ({}) '{}' -> got '{}', expected '{}' (top3={:?})",
                case.id,
                case.category,
                case.input,
                top1,
                case.expected,
                all.iter().take(3).map(|c| &c.text).collect::<Vec<_>>()
            ));
        }
        if in_top3 {
            top3_hits += 1;
        }

        if let Some(also) = &case.also_in_top3 {
            assert!(
                all.iter().take(3).any(|c| c.text == *also),
                "[{}] expected '{}' in top3 for '{}', got {:?}",
                case.id,
                also,
                case.input,
                all.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
            );
        }
    }

    let total = suite.cases.len();
    let top1_pct = (top1_hits as f64 / total as f64) * 100.0;
    let top3_pct = (top3_hits as f64 / total as f64) * 100.0;
    println!(
        "[IME Benchmark ({}) | N={total}] Top-1={top1_hits}/{total} ({top1_pct:.2}%) | Top-3={top3_hits}/{total} ({top3_pct:.2}%)",
        if is_full_320k { "Full 320k+20k TACTDICT v2" } else { "Curated Fallback" }
    );
    if !misses.is_empty() {
        println!(
            "Sample misses:\n  {}",
            misses
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n  ")
        );
    }

    assert!(
        top1_pct >= 85.0,
        "Top-1 accuracy {top1_pct:.2}% must be >= 85.0%"
    );
    assert!(
        top3_pct >= 95.0,
        "Top-3 accuracy {top3_pct:.2}% must be >= 95.0%"
    );

    // Explicit mandatory checks from ime-v2.md §5 Phase B:
    for (inp, exp) in [
        ("liangge", "两个"),
        ("fangan", "方案"),
        ("changan", "长安"),
        ("xi'an", "西安"),
        ("github", "GitHub"),
        ("python", "Python"),
        ("vscode", "VSCode"),
        ("cyuyan", "C语言"),
        ("kaishi", "开始"),
        ("woxianz", "我现在"),
        ("jintiantianq", "今天天气"),
        ("womenkaish", "我们开始"),
        ("nihaoshij", "你好世界"),
        ("woxz", "我现在"),
        ("womenks", "我们开始"),
        ("nihaosj", "你好世界"),
    ] {
        eng_exact.set_preedit(inp);
        assert_eq!(
            eng_exact
                .context()
                .candidates
                .first()
                .map(|c| c.text.as_str()),
            Some(exp),
            "mandatory top-1 check failed for '{inp}'"
        );
    }

    // Polyphone rare-reading guard (v0.3.13): ensure common chars' archaic readings (`是=ti`,
    // `和=hu`, `说=shui`, `会=kuai`) never eclipse real primary homophones when full dict loads.
    if is_full_320k {
        for (inp, forbidden_top1) in [
            ("ti", "是"),
            ("hu", "和"),
            ("shui", "说"),
            ("nai", "能"),
            ("jie", "她"),
            ("kuai", "会"),
        ] {
            eng_exact.set_preedit(inp);
            let top1 = eng_exact
                .context()
                .candidates
                .first()
                .map(|c| c.text.clone())
                .unwrap_or_default();
            assert_ne!(
                top1, forbidden_top1,
                "rare reading contamination for '{inp}' returned '{top1}'"
            );
        }
        for (inp, exp) in [
            ("wochi", "我吃"),
            ("takan", "他看"),
            ("yidingbushi", "一定不是"),
            ("bendijishu", "本地技术"),
            ("weixin", "微信"),
            ("zhanghao", "账号"),
            ("yichang", "异常"),
            ("en", "嗯"),
            ("diyige", "第一个"),
            ("douyin", "抖音"),
            ("baocuo", "报错"),
            ("wo'x'z", "我现在"),
            ("wo'xian'z", "我现在"),
            ("wo'men'k's", "我们开始"),
            ("jin'tian't'q", "今天天气"),
            ("wo'm'k's", "我们开始"),
            ("sh'j", "世界"),
            ("zh'g", "中国"),
            ("xi'a", "西安"),
            ("x'a", "西安"),
            ("xi'an'shi", "西安市"),
            ("tian'an'men", "天安门"),
            ("fan'an", "翻案"),
            ("chao'an", "潮安"),
            ("ping'an", "平安"),
            ("'ni''hao'", "你好"),
            ("deepseek", "DeepSeek"),
            ("nginx", "nginx"),
            ("openai", "OpenAI"),
            ("gemini", "Gemini"),
            ("cuda", "CUDA"),
            ("api", "API"),
            ("fangan", "方案"),
            ("fan'gan", "反感"),
            ("ji'ang", "激昂"),
            ("changan", "长安"),
            ("pingan", "平安"),
            ("fanyi", "翻译"),
            ("fangyi", "防疫"),
            ("shange", "山歌"),
            ("shang'e", "上颚"),
            ("zhuanan", "专案"),
            ("xinan", "西南"),
            ("xinanfang", "西南方"),
            ("changancheng", "长安城"),
            ("zhegefanganhenhao", "这个方案很好"),
        ] {
            eng_exact.set_preedit(inp);
            assert_eq!(
                eng_exact
                    .context()
                    .candidates
                    .first()
                    .map(|c| c.text.as_str()),
                Some(exp),
                "rare-compound penalty check failed for '{inp}'"
            );
        }
        eng_exact.set_preedit("shi");
        assert!(
            eng_exact.all_candidates().len() >= 20,
            "standalone 1-syllable 'shi' should expose paging candidates beyond #12"
        );

        // Round 25 (v0.3.26): Exact vs fuzzy calibration on full 320k dict under Southern + All presets.
        let cfg_south = ImeConfig {
            fuzzy: FuzzyPinyinConfig::southern_preset(),
            ..ImeConfig::default()
        };
        let mut eng_south = PinyinEngineV2::with_layered_dict(dict.clone(), cfg_south);
        for (inp, exp) in [
            ("sang", "桑"),
            ("yijin", "一斤"),
            ("jingxing", "惊醒"),
            ("jingtian", "惊天"),
            ("cheshi", "车市"),
            ("sibai", "四百"),
            ("silv", "思虑"),
            ("diyike", "第一颗"),
            ("lanfan", "南方"),
            ("lanjin", "南京"),
        ] {
            eng_south.set_preedit(inp);
            assert_eq!(
                eng_south
                    .context()
                    .candidates
                    .first()
                    .map(|c| c.text.as_str()),
                Some(exp),
                "southern fuzzy exact-vs-fuzzy regression for '{inp}'"
            );
        }

        let cfg_all = ImeConfig {
            fuzzy: FuzzyPinyinConfig::all_enabled(),
            ..ImeConfig::default()
        };
        let mut eng_all = PinyinEngineV2::with_layered_dict(dict.clone(), cfg_all);
        eng_all.set_preedit("xiangzai");
        assert_eq!(
            eng_all
                .context()
                .candidates
                .first()
                .map(|c| c.text.as_str()),
            Some("想在")
        );
    }

    // Inline capital English (`GitHub` + Space -> commits `GitHub`, stays Chinese)
    eng_exact.reset();
    for ch in "GitHub".chars() {
        eng_exact.process_key(KeyEvent::char_key(ch));
    }
    assert_eq!(eng_exact.context().preedit, "GitHub");
    let commit = eng_exact.process_key(KeyEvent::simple(KeyCode::Space));
    assert_eq!(commit.committed.as_deref(), Some("GitHub"));
    assert_eq!(eng_exact.mode(), tact_core::ime::InputMode::Chinese);

    // Dual-track: `man` is valid pinyin -> Chinese #1, `"man"` in candidates 2..=4
    eng_exact.set_preedit("man");
    let man_cands = eng_exact.context().candidates;
    assert!(!man_cands.is_empty());
    assert_ne!(man_cands[0].text, "man");
    assert!(man_cands.iter().take(4).any(|c| c.text == "man"));

    // Page size 1, 5, 7, 9 + out-of-bounds digit protection
    for ps in [1usize, 5, 7, 9] {
        let cfg = ImeConfig {
            page_size: ps,
            ..ImeConfig::default()
        };
        eng_exact.update_config(cfg);
        eng_exact.set_preedit("shi");
        let ctx = eng_exact.context();
        assert!(ctx.candidates.len() <= ps);
        if ps == 1 {
            // Pressing '2' when page_size == 1 must be safely ignored without committing.
            let oob = eng_exact.process_key(KeyEvent::char_key('2'));
            assert!(oob.committed.is_none());
            assert!(!eng_exact.context().preedit.is_empty());
        }
    }

    // Smart digit punctuation: `3.14` and `12:30`
    eng_exact.reset();
    assert!(!eng_exact.process_key(KeyEvent::char_key('3')).handled);
    assert_eq!(
        eng_exact
            .process_key(KeyEvent::char_key('.'))
            .committed
            .as_deref(),
        Some(".")
    );
    assert!(!eng_exact.process_key(KeyEvent::char_key('1')).handled);
    assert!(!eng_exact.process_key(KeyEvent::char_key('2')).handled);
    assert_eq!(
        eng_exact
            .process_key(KeyEvent::char_key(':'))
            .committed
            .as_deref(),
        Some(":")
    );
}

#[test]
fn t300k_compile_speed_lookup_micros_and_full_fuzzy_p99_latency() {
    // 1. Verify 300k+ entry compilation finishes well under 10s.
    let mut entries = Vec::with_capacity(300_000);
    let syl_pool = [
        "ni", "hao", "zhong", "guo", "shi", "jie", "liang", "ge", "fang", "an", "cheng", "xu",
    ];
    for i in 0..300_000usize {
        let s1 = syl_pool[i % syl_pool.len()];
        let s2 = syl_pool[(i / 12) % syl_pool.len()];
        let s3 = syl_pool[(i / 144) % syl_pool.len()];
        entries.push(RawLexiconEntry {
            text: format!("词{i}"),
            syllables: vec![s1.to_string(), s2.to_string(), s3.to_string()],
            weight: ((300_000 - i) % 50_000 + 10) as u32,
            is_english: false,
            is_mixed_en: false,
        });
    }
    let t_compile = Instant::now();
    let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    builder.add_entries(entries);
    let bin = builder.build().expect("300k build");
    let compile_secs = t_compile.elapsed().as_secs_f64();
    println!(
        "[300k TACTDICT v2 Compile] {compile_secs:.3}s ({} bytes)",
        bin.len()
    );
    assert!(
        compile_secs < 10.0,
        "300k compile must take < 10s (took {compile_secs:.3}s)"
    );

    // 2. Load production 320k dict if available (else the synthetic 300k dict) and verify lookup < 50µs.
    let (dict, is_full) = load_production_or_curated_dict();
    let mmap_for_lookup = if is_full {
        dict
    } else {
        let m = MmapDictV2::from_bytes(Arc::from(bin)).unwrap();
        Arc::new(LayeredDictionary::from_layers(Some(m), None, Vec::new()))
    };

    if let Some(base) = mmap_for_lookup.base_zh() {
        let queries = [
            "nihao",
            "zhongguo",
            "liangge",
            "shijie",
            "fangan",
            "nishizhong",
        ];
        // Warm up pages
        for q in &queries {
            let _ = base.lookup_exact(q);
        }
        let iters = 1_000usize;
        let t_lookup = Instant::now();
        for i in 0..iters {
            let _ = base.lookup_exact(queries[i % queries.len()]);
        }
        let avg_us = (t_lookup.elapsed().as_secs_f64() * 1_000_000.0) / iters as f64;
        println!("[MmapDictV2 Exact Lookup Avg] {avg_us:.2} µs");
        assert!(avg_us < 50.0, "lookup avg {avg_us:.2} µs must be < 50 µs");
    }

    // 3. Full-fuzzy (all 13 toggles ON) continuous sentence keystroke P99 latency benchmark.
    let cfg = ImeConfig {
        fuzzy: FuzzyPinyinConfig::all_enabled(),
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(mmap_for_lookup, cfg);

    let sentences = [
        "jintiantianqihenhao",
        "womenyiqiquchifan",
        "lianggefanganzenmexuanze",
        "duandaoduanjiamitongbu",
        "zongguosijielanfang",
    ];

    // Warmup
    for ch in "nihaoshijie".chars() {
        engine.process_key(KeyEvent::char_key(ch));
    }
    engine.reset();

    let mut samples_ms = Vec::new();
    for _ in 0..3 {
        for sent in &sentences {
            engine.reset();
            for ch in sent.chars() {
                let t0 = Instant::now();
                engine.process_key(KeyEvent::char_key(ch));
                samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let n = samples_ms.len();
    let p50 = samples_ms[n / 2];
    let p99 = samples_ms[((n * 99) / 100).min(n - 1)];
    let max_ms = *samples_ms.last().unwrap_or(&0.0);
    println!(
        "[Full-Fuzzy process_key Latency (N={n}, full_dict={is_full})] P50={p50:.3} ms | P99={p99:.3} ms | Max={max_ms:.3} ms"
    );

    // Note: In unoptimized `-O0` debug builds allow `< 24ms` (release enforces strict `< 5ms` redline).
    let limit_ms = if cfg!(debug_assertions) { 24.0 } else { 5.0 };
    assert!(
        p99 < limit_ms,
        "Full-fuzzy P99 latency {p99:.3} ms exceeded {limit_ms:.1} ms"
    );
}

#[test]
fn v020_mixed_en_prefix_and_partial_sentence_regressions() {
    let zh_raw = [
        ("的", &["de"][..], 200_000),
        ("得", &["de"], 150_000),
        ("地", &["de"], 140_000),
        ("德", &["de"], 90_000),
        ("第二", &["de"], 80_000),
        ("他", &["ta"], 200_000),
        ("她", &["ta"], 150_000),
        ("它", &["ta"], 140_000),
        ("塔", &["ta"], 80_000),
        ("踏", &["ta"], 70_000),
        ("是", &["shi"], 220_000),
        ("时", &["shi"], 160_000),
        ("十", &["shi"], 150_000),
        ("事", &["shi"], 140_000),
        ("实", &["shi"], 130_000),
        ("我", &["wo"], 210_000),
        ("我们", &["wo", "men"], 200_000),
        ("你", &["ni"], 210_000),
        ("你好", &["ni", "hao"], 180_000),
        ("你海", &["ni", "hai"], 50),
        ("撒", &["sa"], 120),
        ("瓦", &["wa"], 120),
        ("那", &["na"], 500),
        ("不", &["bu"], 180_000),
        ("满", &["man"], 150_000),
        ("慢", &["man"], 120_000),
        ("曼", &["man"], 90_000),
        ("东", &["dong"], 100_000),
        ("同", &["tong"], 100_000),
        ("从", &["cong"], 100_000),
        ("说", &["shuo"], 150_000),
        ("手", &["shou"], 140_000),
        ("输", &["shu"], 60_000),
        ("输入", &["shu", "ru"], 120_000),
        ("引", &["yin"], 80_000),
        ("音", &["yin"], 75_000),
    ];
    let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    zh_b.add_entries(zh_raw.into_iter().map(|(text, syls, w)| RawLexiconEntry {
        text: text.to_string(),
        syllables: syls.iter().map(|s| s.to_string()).collect(),
        weight: w,
        is_english: false,
        is_mixed_en: false,
    }));
    let zh = MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap();

    let en_raw = [
        ("dead", "dead", 60_000),
        ("deadline", "deadline", 55_000),
        ("table", "table", 60_000),
        ("shield", "shield", 60_000),
        ("shift", "shift", 58_000),
        ("women", "women", 70_000),
        ("don", "don", 50_000),
        ("ton", "ton", 50_000),
        ("con", "con", 50_000),
        ("shop", "shop", 65_000),
        ("man", "man", 68_000),
        ("GitHub", "github", 200_000),
        ("Python", "python", 200_000),
        ("VSCode", "vscode", 200_000),
        ("Rust", "rust", 200_000),
        ("Linux", "linux", 200_000),
        ("Docker", "docker", 200_000),
    ];
    let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
    en_b.add_entries(en_raw.into_iter().map(|(text, key, w)| RawLexiconEntry {
        text: text.to_string(),
        syllables: vec![key.to_string()],
        weight: w,
        is_english: true,
        is_mixed_en: false,
    }));
    let en = MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap();

    let layered = Arc::new(LayeredDictionary::from_layers(
        Some(zh),
        Some(en),
        Vec::new(),
    ));
    let cfg = ImeConfig {
        page_size: 5,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(layered, cfg);

    // 1. Complete Chinese syllables: page 1 must stay 100% Chinese without EN prefix hijack.
    for (py, expected_in_page1) in [
        ("de", &["的", "得", "地"][..]),
        ("ta", &["他", "她", "它"][..]),
        ("shi", &["是", "时", "十"][..]),
        ("wo", &["我"][..]),
        ("ni", &["你"][..]),
        ("bu", &["不"][..]),
    ] {
        engine.set_preedit(py);
        let page1 = engine.context().candidates;
        assert!(
            page1.iter().all(|c| c.comment.as_deref() != Some("EN")),
            "complete syllable '{py}' had EN candidate in page 1: {:?}",
            page1.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        for exp in expected_in_page1 {
            assert!(
                page1.iter().any(|c| c.text == *exp),
                "expected '{exp}' on page 1 for '{py}', got {:?}",
                page1.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
        }
    }

    // 2. Dual-track 3-letter EN exact match (`man`): #1..#3 stay Chinese, `"man"` sits at #4.
    engine.set_preedit("man");
    let man_cands = engine.context().candidates;
    assert_eq!(man_cands[0].text, "满");
    assert_eq!(man_cands[1].text, "慢");
    assert_eq!(man_cands[2].text, "曼");
    assert_eq!(man_cands[3].text, "man");

    // 3. Mid-syllable Chinese typing (`wom`, `don`, `ton`, `con`, `sho`, `shur`): EN must NOT be #1.
    for mid in ["wom", "don", "ton", "con", "sho", "shur"] {
        engine.set_preedit(mid);
        let ctx = engine.context();
        let top1 = ctx.candidates.first().expect("non-empty candidates");
        assert_ne!(
            top1.comment.as_deref(),
            Some("EN"),
            "mid-syllable '{mid}' was hijacked by EN #1: {top1:?}"
        );
    }

    // 4. Non-pinyin English (`github`, `python`, `vscode`, `rust`, `linux`, `docker`) promotes to #1.
    for (inp, exp) in [
        ("github", "GitHub"),
        ("python", "Python"),
        ("vscode", "VSCode"),
        ("rust", "Rust"),
        ("linux", "Linux"),
        ("docker", "Docker"),
    ] {
        engine.set_preedit(inp);
        let ctx = engine.context();
        let top1 = ctx.candidates.first().map(|c| c.text.as_str());
        assert_eq!(
            top1,
            Some(exp),
            "expected English '{exp}' at #1 for '{inp}'"
        );
    }

    // 5. Frequency-ranked prefix lookup (`s`, `w`, `n`, `niha`) beats alphabetical `sa`/`wa`/`na`.
    for (prefix, high_freq) in [("s", "是"), ("w", "我"), ("n", "你"), ("niha", "你好")] {
        engine.set_preedit(prefix);
        let ctx = engine.context();
        let top1 = ctx.candidates.first().map(|c| c.text.as_str());
        assert_eq!(
            top1,
            Some(high_freq),
            "expected '{high_freq}' at #1 for prefix '{prefix}', got {top1:?}"
        );
    }

    // 6. Mid-sentence partial decoding (`shuruyinq`): multi-word partial beam outranks single word.
    engine.set_preedit("shuruyinq");
    let ctx_mid = engine.context();
    let top1_mid = ctx_mid
        .candidates
        .first()
        .map(|c| c.text.as_str())
        .unwrap_or("");
    assert!(
        top1_mid.starts_with("输入引") || top1_mid.starts_with("输入音"),
        "expected multi-word partial beam at #1 for 'shuruyinq', got '{top1_mid}'"
    );
}

#[test]
fn v027_full_dict_initials_and_mixed_en_regressions() {
    let (layered, is_full) = load_production_or_curated_dict();
    if !is_full {
        return;
    }
    let cfg = ImeConfig {
        page_size: 7,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(layered, cfg);

    for (inp, exp) in [
        ("bzd", "不知道"),
        ("zml", "怎么了"),
        ("wsm", "为什么"),
        ("zmy", "怎么样"),
        ("zhg", "中国"),
        ("shm", "什么"),
        ("js", "就是"),
        ("ks", "开始"),
        ("cbd", "差不多"),
        ("dmx", "大模型"),
        ("fa", "发"),
        ("oe", "偶尔"),
        ("ea", "恩爱"),
    ] {
        engine.set_preedit(inp);
        let ctx = engine.context();
        let top1 = ctx
            .candidates
            .first()
            .map(|c| c.text.as_str())
            .unwrap_or("");
        assert_eq!(top1, exp, "full-dict v0.3.27 check failed for '{inp}'");
    }

    engine.set_preedit("shj");
    assert!(
        engine
            .all_candidates()
            .iter()
            .take(5)
            .any(|c| c.text == "世界" || c.text == "时间"),
        "expected 世界/时间 in top 5 for 'shj', got {:?}",
        engine
            .all_candidates()
            .iter()
            .take(5)
            .map(|c| &c.text)
            .collect::<Vec<_>>()
    );

    engine.set_preedit("fa");
    assert!(
        engine.context().candidates.iter().any(|c| c.text == "方案"),
        "expected '方案' on page 1 for 'fa', got {:?}",
        engine
            .context()
            .candidates
            .iter()
            .map(|c| &c.text)
            .collect::<Vec<_>>()
    );

    for (inp, forbidden) in [("b'a", "吧"), ("d'e", "的")] {
        engine.set_preedit(inp);
        let ctx = engine.context();
        let top1 = ctx
            .candidates
            .first()
            .map(|c| c.text.as_str())
            .unwrap_or("");
        assert_ne!(
            top1, forbidden,
            "apostrophe initials '{inp}' must not leak '{forbidden}' at #1"
        );
    }

    engine.set_preedit("li");
    let li_pages = engine.context().total_pages;
    let li_count = engine.all_candidates().len();
    engine.set_preedit("liru");
    let liru_pages = engine.context().total_pages;
    let liru_count = engine.all_candidates().len();
    println!(
        "[Full-dict depth] li: {li_count} cands ({li_pages} pages), liru: {liru_count} cands ({liru_pages} pages)"
    );
    assert!(
        liru_pages >= li_pages && liru_count >= li_count,
        "liru ({liru_count} cands / {liru_pages} pages) must expose >= li ({li_count} cands / {li_pages} pages)"
    );
}

#[test]
fn v080_single_letter_isolation_and_50round_regressions() {
    let (layered, is_full) = load_production_or_curated_dict();
    let cfg = ImeConfig {
        page_size: 7,
        contextual_prediction: true,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(Arc::clone(&layered), cfg);

    // 1. Poison user_dict with high-frequency multi-syllable commits and verify both
    //    clean-CI curated fallback and full-dict keep common 1-letter keys isolated at #1.
    let now_ms = 1_700_000_000_000u64;
    for step in 0..12u64 {
        let ts = now_ms + step * 500;
        engine.set_now_ms_override(Some(ts));
        for &(code, syls, word) in &[
            ("diedai", "die dai", "迭代"),
            ("dierhang", "di er hang", "第二行"),
            ("shuru", "shu ru", "输入"),
            ("shurufa", "shu ru fa", "输入法"),
            ("women", "wo men", "我们"),
            ("nihao", "ni hao", "你好"),
        ] {
            engine
                .user_dict_mut()
                .record_commit(code, syls, word, false, ts, "v080_test");
        }
    }

    for &(code, exp) in &[
        ("d", "的"),
        ("s", "是"),
        ("w", "我"),
        ("n", "你"),
        ("diedai", "迭代"),
        ("dierhang", "第二行"),
        ("nihao", "你好"),
        ("zhongguo", "中国"),
    ] {
        engine.reset();
        engine.set_surrounding_context("");
        for ch in code.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let got1 = engine
            .all_candidates()
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert_eq!(got1, exp, "v080 regression check failed for '{code}'");
    }

    // Rare-compound / multi-char hijack suppression on 1-letter keys
    for &(key, forbidden) in &[
        ("d", "迭代"),
        ("d", "第二行"),
        ("s", "输入"),
        ("s", "输入法"),
    ] {
        engine.reset();
        engine.process_key(KeyEvent::char_key(key.chars().next().unwrap()));
        let got1 = engine
            .all_candidates()
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert_ne!(
            got1, forbidden,
            "single letter '{key}' was hijacked by '{forbidden}'"
        );
    }

    if !is_full {
        return;
    }

    // 2. Full-dict check across all 23 valid single letters under user_dict poisoning
    let all_23 = [
        ("a", "啊"),
        ("b", "不"),
        ("c", "从"),
        ("d", "的"),
        ("e", "饿"),
        ("f", "发"),
        ("g", "个"),
        ("h", "和"),
        ("j", "就"),
        ("k", "可"),
        ("l", "了"),
        ("m", "没"),
        ("n", "你"),
        ("o", "哦"),
        ("p", "平"),
        ("q", "去"),
        ("r", "人"),
        ("s", "是"),
        ("t", "他"),
        ("w", "我"),
        ("x", "想"),
        ("y", "一"),
        ("z", "在"),
    ];
    for &(k, exp) in &all_23 {
        engine.reset();
        engine.process_key(KeyEvent::char_key(k.chars().next().unwrap()));
        let got1 = engine
            .all_candidates()
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert_eq!(got1, exp, "full-dict 23-letter check failed for '{k}'");
    }

    // 3. v0.8.0 50-round core regressions (exact, prefix, apostrophe, context, mixed EN, fuzzy)
    let mut fz_cfg = ImeConfig {
        page_size: 7,
        ..ImeConfig::default()
    };
    fz_cfg.fuzzy = FuzzyPinyinConfig::all_enabled();
    let mut fz_eng = PinyinEngineV2::with_layered_dict(Arc::clone(&layered), fz_cfg);
    fz_eng.set_preedit("lengong");
    assert!(
        fz_eng
            .all_candidates()
            .iter()
            .take(5)
            .any(|c| c.text == "人工"),
        "expected fuzzy '人工' in Top-5 for 'lengong'"
    );

    for &(inp, exp) in &[("ca", "擦"), ("ea", "恩爱"), ("xian'er", "鲜儿")] {
        engine.reset();
        engine.set_preedit(inp);
        assert_eq!(
            engine.all_candidates().first().map(|c| c.text.as_str()),
            Some(exp),
            "expected Top1 '{exp}' for '{inp}'"
        );
    }

    engine.reset();
    engine.set_preedit("fa");
    assert!(engine.context().candidates.iter().any(|c| c.text == "方案"));

    engine.reset();
    engine.set_preedit("jiantieba");
    assert!(engine
        .all_candidates()
        .iter()
        .take(3)
        .any(|c| c.text == "剪贴板"));

    for &(ctx_txt, inp, exp) in &[
        ("穿了两件", "maoyi", "毛衣"),
        ("明天上午", "shidian", "十点"),
    ] {
        engine.reset();
        engine.set_surrounding_context(ctx_txt);
        for ch in inp.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine.all_candidates().first().map(|c| c.text.as_str()),
            Some(exp),
            "context '{ctx_txt}' + '{inp}' expected '{exp}'"
        );
    }

    engine.reset_focus_context();
    engine.set_surrounding_context("");
    let mut mixed_out = String::new();
    for ch in "woyongPython".chars() {
        if let Some(c) = engine.process_key(KeyEvent::char_key(ch)).committed {
            mixed_out.push_str(&c);
        }
    }
    if let Some(c) = engine
        .process_key(KeyEvent::simple(KeyCode::Space))
        .committed
    {
        mixed_out.push_str(&c);
    }
    assert_eq!(mixed_out, "我用Python");

    engine.reset();
    for ch in "ok".chars() {
        engine.process_key(KeyEvent::char_key(ch));
    }
    let ok_top3: Vec<String> = engine
        .all_candidates()
        .into_iter()
        .take(3)
        .map(|c| c.text)
        .collect();
    assert!(ok_top3.iter().any(|t| t == "哦") && ok_top3.iter().any(|t| t == "OK"));
}

#[test]
fn v081_commercial_noun_parity_and_anti_archaic_audit() {
    let (layered, is_full) = load_production_or_curated_dict();
    let cfg = ImeConfig {
        page_size: 7,
        contextual_prediction: true,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(Arc::clone(&layered), cfg);

    // 1. Curated modern Chinese nouns that MUST rank #1 in both Clean-CI and full dict.
    for (inp, exp) in [
        ("weixin", "微信"),
        ("douyin", "抖音"),
        ("xiaohongshu", "小红书"),
        ("zhifubao", "支付宝"),
        ("taobao", "淘宝"),
        ("jingdong", "京东"),
        ("pinduoduo", "拼多多"),
        ("meituan", "美团"),
        ("eleme", "饿了么"),
        ("didi", "滴滴"),
        ("gaode", "高德"),
        ("xiecheng", "携程"),
        ("xianyu", "闲鱼"),
        ("feishu", "飞书"),
        ("dingding", "钉钉"),
        ("shunfeng", "顺丰"),
        ("aliyun", "阿里云"),
        ("biyadi", "比亚迪"),
        ("tesila", "特斯拉"),
        ("ningdeshidai", "宁德时代"),
        ("ruixing", "瑞幸"),
        ("xicha", "喜茶"),
        ("mixuebingcheng", "蜜雪冰城"),
        ("bawangchaji", "霸王茶姬"),
        ("haidilao", "海底捞"),
        ("pangdonglai", "胖东来"),
        ("yingweida", "英伟达"),
        ("taijidian", "台积电"),
        ("asimai", "阿斯麦"),
        ("zhongxinguoji", "中芯国际"),
        ("shuaxinlv", "刷新率"),
        ("shenduqiusuo", "深度求索"),
        ("malatang", "麻辣烫"),
        ("luosifen", "螺蛳粉"),
        ("guobaorou", "锅包肉"),
        ("yangzhiganlu", "杨枝甘露"),
        ("shengyenatie", "生椰拿铁"),
        ("papagan", "耙耙柑"),
        ("shebao", "社保"),
        ("gongjijin", "公积金"),
        ("beidiao", "背调"),
        ("tiaoxiu", "调休"),
        ("xiongan", "雄安"),
        ("chengdu", "成都"),
        ("chongqing", "重庆"),
        ("changsha", "长沙"),
        ("xiamen", "厦门"),
        ("bengbu", "蚌埠"),
    ] {
        engine.reset();
        engine.set_preedit(inp);
        let cands = engine.all_candidates();
        let top1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        assert_eq!(top1, exp, "v081 modern noun '{inp}' expected '{exp}'");
    }

    // 2. Curated contextual disambiguation + secondary homophone parity (Clean-CI & Full).
    for (ctx_txt, inp, exp) in [
        ("穿了两件", "maoyi", "毛衣"),
        ("戴上", "yanjing", "眼镜"),
        ("忘带", "yaoshi", "钥匙"),
        ("写一份", "jianli", "简历"),
        ("异步", "xiecheng", "协程"),
        ("央行", "jiangxi", "降息"),
        ("买一辆", "weilai", "蔚来"),
        ("开", "jike", "极氪"),
        ("买", "luoji", "罗技"),
        ("去", "huaxue", "滑雪"),
        ("听", "boke", "播客"),
        ("买", "fushi", "富士"),
    ] {
        engine.reset();
        engine.set_surrounding_context(ctx_txt);
        for ch in inp.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let cands = engine.all_candidates();
        let top1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        assert_eq!(
            top1, exp,
            "v081 context '{ctx_txt}' + '{inp}' expected '{exp}'"
        );
    }

    // 3. Real-case English modern nouns in base_en.
    for (inp, exp) in [
        ("deepseek", "DeepSeek"),
        ("cursor", "Cursor"),
        ("kimi", "Kimi"),
        ("cloudflare", "Cloudflare"),
        ("obsidian", "Obsidian"),
        ("byd", "BYD"),
        ("etf", "ETF"),
    ] {
        engine.reset();
        engine.set_surrounding_context("");
        engine.set_preedit(inp);
        let cands = engine.all_candidates();
        let top1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        assert_eq!(top1, exp, "v081 English noun '{inp}' expected '{exp}'");
    }

    if !is_full {
        return;
    }

    // 4. Full-dict everyday homophone sanity checks (Sogou / WeChat IME ordering).
    for (inp, exp) in [
        ("dushi", "都市"),
        ("shouci", "首次"),
        ("ziti", "字体"),
        ("youyu", "由于"),
        ("jianli", "建立"),
        ("yanjing", "眼睛"),
        ("yaoshi", "要是"),
        ("maoyi", "贸易"),
        ("anjian", "案件"),
        ("sisuo", "思索"),
        ("zhuban", "主办"),
        ("qidian", "起点"),
        ("weilai", "未来"),
        ("jike", "即可"),
        ("huaxue", "化学"),
        ("luoji", "逻辑"),
        ("huashuo", "话说"),
        ("boke", "博客"),
        ("fushi", "服饰"),
        ("jiangxi", "江西"),
        ("huiche", "回车"),
        ("bisai", "比赛"),
        ("jieshi", "解释"),
        ("jisuan", "计算"),
        ("yijia", "一家"),
        ("zhiding", "制定"),
        ("xiangqi", "想起"),
        ("tianxia", "天下"),
        ("tongji", "统计"),
        ("weiyi", "唯一"),
        ("jingtian", "惊天"),
    ] {
        engine.reset();
        engine.set_surrounding_context("");
        engine.set_preedit(inp);
        let cands = engine.all_candidates();
        let top1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        assert_eq!(
            top1, exp,
            "v081 full-dict everyday sanity '{inp}' expected '{exp}'"
        );
    }

    // 5. Anti-archaic guard: dead classical compounds must never appear in Top-3.
    let archaic_ban = [
        "鲙手", "脍手", "蛮毡", "并纱", "循蜚", "稀诧", "飞翥", "凶闇", "过谩", "坟仓",
    ];
    for inp in [
        "kuaishou", "manzhan", "bingsha", "xunfei", "xicha", "feizhu", "xiongan", "guoman",
        "fencang",
    ] {
        engine.reset();
        engine.set_preedit(inp);
        for c in engine.all_candidates().iter().take(3) {
            assert!(
                !archaic_ban.contains(&c.text.as_str()),
                "archaic word '{}' leaked into top-3 for '{inp}'",
                c.text
            );
        }
    }
}

#[test]
fn v082_simplified_traditional_isolation() {
    use tact_core::ime::{contains_traditional_only_char, simplified_to_traditional};

    let (layered, is_full) = load_production_or_curated_dict();
    let mut cfg = ImeConfig {
        page_size: 7,
        chinese_script: ChineseScriptMode::Simplified,
        contextual_prediction: true,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(Arc::clone(&layered), cfg.clone());

    // 1. Simplified mode MUST contain ZERO Traditional-only characters across common queries.
    let simp_probe_inputs = [
        "dui",
        "shuo",
        "ma",
        "lai",
        "men",
        "guo",
        "xue",
        "kai",
        "che",
        "fa",
        "wei",
        "zhe",
        "hui",
        "dian",
        "hua",
        "shu",
        "dong",
        "jin",
        "zhongguo",
        "diannao",
        "shurufa",
        "toufa",
        "yihou",
        "huanghou",
        "ganjing",
        "ganhuo",
        "mianbao",
        "xiamian",
        "ruanjian",
        "jiantieban",
    ];
    for inp in simp_probe_inputs {
        engine.reset();
        engine.set_preedit(inp);
        for cand in engine.all_candidates() {
            assert!(
                !contains_traditional_only_char(&cand.text),
                "Simplified mode leaked Traditional char in candidate '{}' for '{inp}'",
                cand.text
            );
        }
    }

    // 2. Switch to Traditional mode -> outputs convert accurately with phrase disambiguation.
    cfg.chinese_script = ChineseScriptMode::Traditional;
    engine.update_config(cfg.clone());

    let core_trad_cases = [
        ("zhongguo", "中國"),
        ("diannao", "電腦"),
        ("shurufa", "輸入法"),
        ("dui", "對"),
        ("shuo", "說"),
        ("lai", "來"),
        ("ma", "嗎"),
    ];
    for (inp, expected_trad) in core_trad_cases {
        engine.reset();
        engine.set_preedit(inp);
        let top3: Vec<String> = engine
            .all_candidates()
            .into_iter()
            .take(3)
            .map(|c| c.text)
            .collect();
        assert!(
            top3.iter().any(|t| t == expected_trad),
            "Traditional mode expected '{expected_trad}' in top-3 for '{inp}', got {top3:?}"
        );
    }

    if is_full {
        let full_trad_cases = [
            ("toufa", "頭髮"),
            ("yihou", "以後"),
            ("huanghou", "皇后"),
            ("ganjing", "乾淨"),
            ("ganhuo", "幹活"),
            ("mianbao", "麪包"),
            ("xiamian", "下面"),
            ("ruanjian", "軟件"),
        ];
        for (inp, expected_trad) in full_trad_cases {
            engine.reset();
            engine.set_preedit(inp);
            let top3: Vec<String> = engine
                .all_candidates()
                .into_iter()
                .take(3)
                .map(|c| c.text)
                .collect();
            assert!(
                top3.iter().any(|t| t == expected_trad),
                "Traditional mode expected '{expected_trad}' in top-3 for '{inp}', got {top3:?}"
            );
        }
    }

    // 3. Round-trip isolation: commit in Traditional mode, switch back to Simplified -> zero leaks!
    for inp in ["diannao", "shurufa"] {
        engine.reset();
        for ch in inp.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let committed = engine
            .process_key(KeyEvent::simple(KeyCode::Space))
            .committed
            .unwrap_or_default();
        assert_eq!(
            committed,
            simplified_to_traditional(match inp {
                "diannao" => "电脑",
                "shurufa" => "输入法",
                _ => "",
            })
        );
    }

    cfg.chinese_script = ChineseScriptMode::Simplified;
    engine.update_config(cfg);
    for inp in ["diannao", "shurufa"] {
        engine.reset();
        engine.set_preedit(inp);
        let cands = engine.all_candidates();
        assert!(!cands.is_empty());
        for cand in &cands {
            assert!(
                !contains_traditional_only_char(&cand.text),
                "After Traditional commit, Simplified mode leaked '{}' for '{inp}'",
                cand.text
            );
        }
        assert_eq!(
            cands[0].text,
            match inp {
                "diannao" => "电脑",
                "shurufa" => "输入法",
                _ => "",
            }
        );
    }

    // 4. Contextual bigrams still work seamlessly with Traditional surrounding text!
    if is_full {
        engine.update_config(ImeConfig {
            chinese_script: ChineseScriptMode::Traditional,
            contextual_prediction: true,
            page_size: 7,
            ..ImeConfig::default()
        });
        for (ctx_txt, inp, exp) in [("穿了兩件", "maoyi", "毛衣"), ("戴上", "yanjing", "眼鏡")]
        {
            engine.reset();
            engine.set_surrounding_context(ctx_txt);
            for ch in inp.chars() {
                engine.process_key(KeyEvent::char_key(ch));
            }
            let cands = engine.all_candidates();
            let top1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
            assert_eq!(
                top1, exp,
                "Traditional context '{ctx_txt}' + '{inp}' expected '{exp}', got '{top1}'"
            );
        }
    }
}

#[test]
fn v092_hybrid_mixed_pinyin_and_surrounding_context_regressions() {
    let (dict, is_full) = load_production_or_curated_dict();
    if !is_full {
        eprintln!("SKIP v092_hybrid_mixed_pinyin_and_surrounding_context_regressions: base_zh.tactdict not present");
        return;
    }

    let mut cfg = ImeConfig {
        chinese_script: ChineseScriptMode::Simplified,
        contextual_prediction: true,
        page_size: 7,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(Arc::clone(&dict), cfg.clone());

    // 1. Mixed Full-Pinyin + Initials + Full-Pinyin (`全拼-首字母-全拼`)
    for (inp, expected) in [
        ("woxzai", "我现在"),
        ("woxzaishangban", "我现在上班"),
        ("woxzaiqu", "我现在去"),
        ("woxjintian", "我想今天"),
        ("woyqubeijing", "我要去北京"),
        ("zhegewti", "这个问题"),
        ("womendgzuo", "我们的工作"),
        ("jintianxwu", "今天下午"),
        ("keyishyong", "可以使用"),
        ("tamendshuo", "他们都说"),
        ("xzai", "现在"),
        ("wti", "问题"),
        ("gzuo", "工作"),
        ("shrufa", "输入法"),
        ("buzdao", "不知道"),
        ("woshizgrmin", "我是中国人民"),
        ("rgzhineng", "人工智能"),
        ("woxz", "我现在"),
        ("womxzaish", "我们现在是"),
    ] {
        engine.reset();
        for ch in inp.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let cands = engine.all_candidates();
        assert!(
            cands.iter().take(2).any(|c| c.text == expected),
            "hybrid '{inp}' expected '{expected}' in Top-2, got {:?}",
            cands
                .iter()
                .take(5)
                .map(|c| (&c.text, &c.pinyin, c.weight))
                .collect::<Vec<_>>()
        );
    }

    // 2. Keystroke typo repairs must stay intact alongside hybrid decoding.
    for (inp, expected) in [
        ("wmoen", "我们"),
        ("nhiao", "你好"),
        ("shenem", "什么"),
        ("shnme", "什么"),
        ("jntian", "今天"),
        ("tenxun", "腾讯"),
        ("nihap", "你好"),
        ("xihuna", "喜欢"),
    ] {
        engine.reset();
        for ch in inp.chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let cands = engine.all_candidates();
        assert!(
            cands.iter().take(2).any(|c| c.text == expected),
            "typo '{inp}' expected '{expected}' in Top-2, got {:?}",
            cands.iter().take(4).map(|c| &c.text).collect::<Vec<_>>()
        );
    }

    // 3. Input-box surrounding context: dual-anchor bigram + 64+ char multi-line repetition + EN IDs.
    engine.reset();
    engine.set_surrounding_context("我想去看");
    engine.set_preedit("dianying");
    let dy_cands = engine.all_candidates();
    assert_eq!(
        dy_cands.first().map(|c| c.text.as_str()),
        Some("电影"),
        "dual-anchor '我想去看' + 'dianying' -> '电影': {dy_cands:?}"
    );

    let long_prefix_1 = format!(
        "帮我联系一下李明，{}\n请尽快告诉",
        "这里是一些日常补充说明文字用于拉开窗口长度，".repeat(2)
    );
    engine.reset();
    engine.set_surrounding_context(&long_prefix_1);
    engine.set_preedit("liming");
    let lm_cands = engine.all_candidates();
    assert_eq!(
        lm_cands.first().map(|c| c.text.as_str()),
        Some("李明"),
        "long multi-line surrounding repetition must boost '李明' to #1: {lm_cands:?}"
    );

    let long_prefix_2 = format!(
        "最近在研究量化策略，{}\n接下来分析",
        "这里填充更多上下文文本保证总长度超过六十四字符，".repeat(2)
    );
    engine.reset();
    engine.set_surrounding_context(&long_prefix_2);
    engine.set_preedit("lianghua");
    let lh_cands = engine.all_candidates();
    assert_eq!(
        lh_cands.first().map(|c| c.text.as_str()),
        Some("量化"),
        "long multi-line surrounding repetition must boost '量化' to #1: {lh_cands:?}"
    );

    engine.reset();
    engine.set_surrounding_context("修改 TactInputEngine 的分词逻辑，");
    engine.set_preedit("tactinputengine");
    let en_cands = engine.all_candidates();
    assert_eq!(
        en_cands.first().map(|c| c.text.as_str()),
        Some("TactInputEngine"),
        "surrounding custom English identifier must promote exact casing: {en_cands:?}"
    );

    // Turning off `contextual_prediction` must cleanly disable surrounding EN recovery.
    cfg.contextual_prediction = false;
    engine.update_config(cfg);
    engine.reset();
    engine.set_surrounding_context("修改 TactInputEngine 的分词逻辑，");
    engine.set_preedit("tactinputengine");
    let off_cands = engine.all_candidates();
    assert_ne!(
        off_cands.first().map(|c| c.text.as_str()),
        Some("TactInputEngine"),
        "contextual_prediction=false must not inject surrounding English identifiers"
    );
}
