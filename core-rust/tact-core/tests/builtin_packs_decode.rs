//! End-to-end verification of the curated built-in domain topic packs
//! (`builtin-games`, `builtin-tech-digital`, `builtin-ai-llm`) loaded alongside
//! `base_zh.tactdict` and `base_en.tactdict` through `PinyinEngineV2`.

use std::path::PathBuf;
use std::sync::Arc;
use tact_core::ime::{
    load_layered_dict_or_builtin, parse_plain_txt, ActiveDictManifest, ActivePackRecord,
    BinaryDictV2Builder, BuiltinDictManifest, DictLayerKind, ImeConfig, InputEngine,
    PinyinEngineV2, BUILTIN_MANIFEST_FILENAME,
};
use tempfile::tempdir;

#[test]
fn builtin_domain_packs_compile_autoload_and_rank_cleanly() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let src_packs_dir = repo_root.join("assets").join("dicts").join("packs");
    let asset_dicts_dir = repo_root.join("assets").join("dicts");

    let tmp = tempdir().unwrap();
    let data_dicts = tmp.path().join("data").join("dicts");
    let install_dicts = tmp.path().join("install").join("dicts");
    let install_packs = install_dicts.join("packs");
    std::fs::create_dir_all(&data_dicts).unwrap();
    std::fs::create_dir_all(&install_packs).unwrap();

    // Link or copy base_zh / base_en if built on disk; otherwise builtin fallback still loads.
    let base_zh_src = asset_dicts_dir.join("base_zh.tactdict");
    let base_en_src = asset_dicts_dir.join("base_en.tactdict");
    let has_full_base_zh = base_zh_src.is_file();
    if has_full_base_zh {
        std::fs::copy(&base_zh_src, install_dicts.join("base_zh.tactdict")).unwrap();
    }
    if base_en_src.is_file() {
        std::fs::copy(&base_en_src, install_dicts.join("base_en.tactdict")).unwrap();
    }

    let mut builtin_records = Vec::new();
    for id in ["builtin-games", "builtin-tech-digital", "builtin-ai-llm"] {
        let txt_path = src_packs_dir.join(format!("{id}.txt"));
        let raw = std::fs::read_to_string(&txt_path)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", txt_path.display()));
        let entries = parse_plain_txt(&raw, None, false)
            .unwrap_or_else(|e| panic!("failed parsing {id}.txt: {e}"));
        assert!(
            entries.len() >= 200,
            "{id} should contain comprehensive curated entries (got {})",
            entries.len()
        );

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
        builder.add_entries(entries);
        let out_file = format!("{id}.tactdict");
        builder
            .write_to_file(install_packs.join(&out_file))
            .unwrap();

        builtin_records.push(ActivePackRecord {
            id: id.to_string(),
            name: id.to_string(),
            version: "0.5.0".to_string(),
            filename: out_file,
            enabled: true,
            priority_bias: -1000,
            ..ActivePackRecord::default()
        });
    }

    let builtin_manifest = BuiltinDictManifest {
        schema_version: 1,
        packs: builtin_records,
    };
    builtin_manifest
        .save_atomic(&install_packs.join(BUILTIN_MANIFEST_FILENAME))
        .unwrap();

    // Load with completely empty `ActiveDictManifest` (zero user setup required).
    let layered = Arc::new(load_layered_dict_or_builtin(
        Some(&data_dicts),
        Some(&install_dicts),
        &ActiveDictManifest::default(),
    ));
    assert_eq!(layered.topic_packs().len(), 3);

    let cfg = ImeConfig {
        page_size: 7,
        ..ImeConfig::default()
    };
    let mut engine = PinyinEngineV2::with_layered_dict(layered, cfg);

    let mut top_candidates = |code: &str| -> Vec<String> {
        engine.set_preedit(code);
        engine
            .context()
            .candidates
            .iter()
            .map(|c| c.text.clone())
            .collect()
    };

    // Games terms & characters
    assert_eq!(top_candidates("leidianjiangjun")[0], "雷电将军");
    assert_eq!(top_candidates("funingna")[0], "芙宁娜");
    assert_eq!(top_candidates("heishenhuawukong")[0], "黑神话悟空");
    assert_eq!(top_candidates("aierdengfahuan")[0], "艾尔登法环");
    assert_eq!(top_candidates("wuweiqiyue")[0], "无畏契约");
    assert!(
        top_candidates("valorant").iter().any(|c| c == "Valorant"),
        "expected Valorant in {:?}",
        top_candidates("valorant")
    );
    assert!(
        top_candidates("dlss").iter().any(|c| c == "DLSS"),
        "expected DLSS in {:?}",
        top_candidates("dlss")
    );

    // Tech & Digital terms
    assert_eq!(top_candidates("yingweida")[0], "英伟达");
    assert_eq!(top_candidates("guangkeji")[0], "光刻机");
    assert_eq!(top_candidates("jixiejianpan")[0], "机械键盘");
    assert_eq!(top_candidates("gutaiyingpan")[0], "固态硬盘");
    assert!(
        top_candidates("rtx4090").iter().any(|c| c == "RTX4090"),
        "expected RTX4090 in {:?}",
        top_candidates("rtx4090")
    );
    assert!(
        top_candidates("miniled").iter().any(|c| c == "MiniLED"),
        "expected MiniLED in {:?}",
        top_candidates("miniled")
    );

    // AI & LLM terms
    assert_eq!(top_candidates("dayuyanmoxing")[0], "大语言模型");
    assert_eq!(top_candidates("zhuyilijizhi")[0], "注意力机制");
    assert_eq!(top_candidates("qianghuaxuexi")[0], "强化学习");
    assert_eq!(top_candidates("tishicigongcheng")[0], "提示词工程");
    assert!(
        top_candidates("vllm").iter().any(|c| c == "vLLM"),
        "expected vLLM in {:?}",
        top_candidates("vllm")
    );
    assert!(
        top_candidates("comfyui").iter().any(|c| c == "ComfyUI"),
        "expected ComfyUI in {:?}",
        top_candidates("comfyui")
    );
    assert!(
        top_candidates("langgraph").iter().any(|c| c == "LangGraph"),
        "expected LangGraph in {:?}",
        top_candidates("langgraph")
    );

    // Everyday Chinese non-regression when full base_zh.tactdict is present
    if has_full_base_zh {
        assert_eq!(top_candidates("kaishi")[0], "开始");
        assert_eq!(top_candidates("xianzai")[0], "现在");
        let zhongli = top_candidates("zhongli");
        assert_eq!(zhongli[0], "重力", "got zhongli={zhongli:?}");
        assert!(
            zhongli.iter().take(3).any(|c| c == "钟离"),
            "expected 钟离 in top 3 of {zhongli:?}"
        );
    }
}
