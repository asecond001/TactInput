#!/usr/bin/env python3
"""Reproducible offline base dictionary builder for TactInput V2.

Downloads permissive (MIT / Apache-2.0 / WTFPL) Chinese & English lexical corpora into
`target/dict-sources/`, normalizes Pinyin & frequencies with polyphone protection, merges
curated TactInput seeds (`assets/dicts/curated_*.{txt,tsv}`), and compiles:
  - `assets/dicts/base_zh.tactdict` (~550k+ Chinese entries + statistical Bigram table)
  - `assets/dicts/base_en.tactdict` (~20k+ English entries with real casing)
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import subprocess
import time
import urllib.parse
import urllib.request
from pathlib import Path

SOURCES = {
    # Core Pinyin & base corpora (MIT / Apache-2.0)
    "pinyin.txt": "https://raw.githubusercontent.com/mozillazg/pinyin-data/master/pinyin.txt",
    "pinyin_simp.dict.yaml": "https://raw.githubusercontent.com/rime/rime-pinyin-simp/master/pinyin_simp.dict.yaml",
    "large_pinyin.txt": "https://raw.githubusercontent.com/mozillazg/phrase-pinyin-data/master/large_pinyin.txt",
    "overwrite.txt": "https://raw.githubusercontent.com/mozillazg/phrase-pinyin-data/master/overwrite.txt",
    "jieba_dict.txt": "https://raw.githubusercontent.com/fxsjy/jieba/master/jieba/dict.txt",
    "jieba_dict_big.txt": "https://raw.githubusercontent.com/fxsjy/jieba/master/extra_dict/dict.txt.big",
    "xinhua_idiom.json": "https://raw.githubusercontent.com/pwxcoo/chinese-xinhua/master/data/idiom.json",
    "xinhua_ci.json": "https://raw.githubusercontent.com/pwxcoo/chinese-xinhua/master/data/ci.json",
    "en_20k.txt": "https://raw.githubusercontent.com/first20hours/google-10000-english/master/20k.txt",
    # THUOCL — Sogou-frequency domain noun lexicons (MIT License)
    "thuocl_IT.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_IT.txt",
    "thuocl_caijing.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_caijing.txt",
    "thuocl_car.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_car.txt",
    "thuocl_chengyu.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_chengyu.txt",
    "thuocl_diming.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_diming.txt",
    "thuocl_food.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_food.txt",
    "thuocl_law.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_law.txt",
    "thuocl_lishimingren.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_lishimingren.txt",
    "thuocl_medical.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_medical.txt",
    "thuocl_animal.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_animal.txt",
    "thuocl_poem.txt": "https://raw.githubusercontent.com/thunlp/THUOCL/master/data/THUOCL_poem.txt",
    # HanLP 1.x core modern dictionary, ngram table, pinyin & supplementary modern nouns (Apache-2.0)
    "hanlp_core.txt": "https://raw.githubusercontent.com/hankcs/HanLP/1.x/data/dictionary/CoreNatureDictionary.txt",
    "hanlp_ngram.txt": "https://raw.githubusercontent.com/hankcs/HanLP/1.x/data/dictionary/CoreNatureDictionary.ngram.mini.txt",
    "hanlp_pinyin.txt": "https://raw.githubusercontent.com/hankcs/HanLP/1.x/data/dictionary/pinyin/pinyin.txt",
    "hanlp_modern_ext.txt": "https://raw.githubusercontent.com/hankcs/HanLP/1.x/data/dictionary/custom/"
    + urllib.parse.quote("现代汉语补充词库.txt"),
    # China administrative divisions — provinces / cities / districts / HK-MO-TW (WTFPL)
    "admindiv_provinces.json": "https://raw.githubusercontent.com/modood/Administrative-divisions-of-China/master/dist/provinces.json",
    "admindiv_cities.json": "https://raw.githubusercontent.com/modood/Administrative-divisions-of-China/master/dist/cities.json",
    "admindiv_areas.json": "https://raw.githubusercontent.com/modood/Administrative-divisions-of-China/master/dist/areas.json",
    "admindiv_hkmotw.json": "https://raw.githubusercontent.com/modood/Administrative-divisions-of-China/master/dist/HK-MO-TW.json",
    # OpenCC Simplified/Traditional character tables (Apache-2.0) for complete script isolation
    "STCharacters.txt": "https://raw.githubusercontent.com/BYVoid/OpenCC/master/data/dictionary/STCharacters.txt",
    "TSCharacters.txt": "https://raw.githubusercontent.com/BYVoid/OpenCC/master/data/dictionary/TSCharacters.txt",
}

OPENCC_GB2312_TRAD_ONLY_KEEP = {"後", "夥"}

TONE_MAP = str.maketrans({
    "ā": "a", "á": "a", "ǎ": "a", "à": "a",
    "ē": "e", "é": "e", "ě": "e", "è": "e",
    "ī": "i", "í": "i", "ǐ": "i", "ì": "i",
    "ō": "o", "ó": "o", "ǒ": "o", "ò": "o",
    "ū": "u", "ú": "u", "ǔ": "u", "ù": "u",
    "ǖ": "v", "ǘ": "v", "ǚ": "v", "ǜ": "v", "ü": "v",
    "ń": "n", "ň": "n", "ǹ": "n",
    "ḿ": "m",
})

RE_NON_ALNUM = re.compile(r"[^a-z0-9]")

# Characters whose readings depend heavily on word context; never synthesize phrase pinyin
# from single-char defaults if a phrase-level mapping is absent unless explicitly disambiguated.
RISKY_POLYPHONES = set(
    "重长行乐朝厦阿弹调背降率校数差参传藏宁蔚六蚌单解查曾朴区任宿和得地着了都省什卡泊涡铅茜哪那还少给为发间分中好干看落难倒假只打结发应没强"
)

# High-confidence default readings in compound place/noun suffixes & unambiguous modern morphemes.
SAFE_CHAR_DEFAULT = {
    "市": "shi", "省": "sheng", "区": "qu", "县": "xian", "镇": "zhen", "乡": "xiang",
    "村": "cun", "路": "lu", "街": "jie", "站": "zhan", "院": "yuan", "馆": "guan",
    "园": "yuan", "山": "shan", "河": "he", "湖": "hu", "江": "jiang", "海": "hai",
    "岛": "dao", "湾": "wan", "港": "gang", "城": "cheng", "州": "zhou", "阳": "yang",
    "安": "an", "平": "ping", "华": "hua", "新": "xin", "大": "da", "小": "xiao",
    "国": "guo", "北": "bei", "南": "nan", "东": "dong", "西": "xi", "高": "gao",
    "低": "di", "工": "gong", "程": "cheng", "学": "xue", "网": "wang", "络": "luo",
    "电": "dian", "脑": "nao", "机": "ji", "车": "che", "房": "fang", "保": "bao",
    "税": "shui", "金": "jin", "银": "yin", "险": "xian", "药": "yao", "病": "bing",
    "炎": "yan", "痛": "tong", "癌": "ai", "汤": "tang", "面": "mian", "粉": "fen",
    "肉": "rou", "鱼": "yu", "鸡": "ji", "鸭": "ya", "牛": "niu", "羊": "yang",
    "猪": "zhu", "蛋": "dan", "奶": "nai", "茶": "cha", "酒": "jiu", "饼": "bing",
    "饭": "fan", "菜": "cai", "果": "guo", "瓜": "gua", "豆": "dou", "花": "hua",
    "都": "du", "中": "zhong", "分": "fen", "好": "hao", "发": "fa", "间": "jian",
    "落": "luo", "结": "jie", "应": "ying", "看": "kan", "干": "gan",
}

THUOCL_CORE_DOMAINS = (
    ("thuocl_IT.txt", 42_000, 1.0, 150),
    ("thuocl_food.txt", 38_000, 1.0, 150),
    ("thuocl_car.txt", 34_000, 0.95, 150),
    ("thuocl_caijing.txt", 34_000, 0.90, 300),
    ("thuocl_medical.txt", 32_000, 0.90, 200),
    ("thuocl_chengyu.txt", 30_000, 0.90, 200),
)

THUOCL_SPECIALIZED_DOMAINS = (
    ("thuocl_diming.txt", 18_000, 0.65, 500),
    ("thuocl_law.txt", 14_000, 0.65, 300),
    ("thuocl_animal.txt", 12_000, 0.60, 300),
    ("thuocl_lishimingren.txt", 10_000, 0.55, 500),
    ("thuocl_poem.txt", 8_000, 0.50, 500),
)

ADMIN_GENERIC_SKIP = {
    "市辖区", "县", "省", "城区", "郊区", "矿区", "开发区", "高新区",
    "示范区", "管理区", "自治县", "自治州", "地区", "林区", "特区", "盟", "旗",
}


def normalize_syllable(raw: str) -> str:
    s = raw.strip().lower().translate(TONE_MAP).replace("u:", "v")
    s = RE_NON_ALNUM.sub("", s)
    s = re.sub(r"[1-5]", "", s)
    if s.startswith(("jv", "qv", "xv", "yv")):
        s = s[0] + "u" + s[2:]
    return s


def is_cjk(ch: str) -> bool:
    code = ord(ch)
    return (0x4E00 <= code <= 0x9FFF) or (0x3400 <= code <= 0x4DBF)


def is_cjk_ext_a(ch: str) -> bool:
    code = ord(ch)
    return 0x3400 <= code <= 0x4DBF


def is_gb2312(ch: str) -> bool:
    try:
        ch.encode("gb2312")
        return True
    except UnicodeEncodeError:
        return False


def parse_opencc_char_map(path: Path) -> dict[str, str]:
    mapping: dict[str, str] = {}
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#") or "\t" not in line:
                continue
            k, v_raw = line.split("\t", 1)
            k = k.strip()
            targets = v_raw.strip().split()
            if len(k) == 1 and targets and len(targets[0]) == 1:
                mapping[k] = targets[0]
    return mapping


def download_with_retry(url: str, dest: Path, force: bool = False) -> Path:
    if dest.exists() and dest.stat().st_size > 256 and not force:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    for attempt in range(1, 6):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "TactInput-DictBuilder/0.9.1"})
            with urllib.request.urlopen(req, timeout=30) as resp:
                data = resp.read()
            tmp.write_bytes(data)
            tmp.replace(dest)
            return dest
        except Exception as exc:
            if attempt == 5:
                raise RuntimeError(f"Failed downloading {url}: {exc}") from exc
            time.sleep(0.8 * attempt)
    return dest


def parse_pinyin_data(path: Path) -> dict[str, list[str]]:
    char_map: dict[str, list[str]] = {}
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#") or "#" not in line or ":" not in line:
                continue
            left, comment = line.split("#", 1)
            ch = comment.strip()
            if len(ch) != 1:
                continue
            _, py_part = left.split(":", 1)
            syls = []
            for tok in py_part.split(","):
                norm = normalize_syllable(tok)
                if norm and norm not in syls:
                    syls.append(norm)
            if syls:
                char_map[ch] = syls
    return char_map


def parse_jieba_freq(path: Path) -> dict[str, int]:
    freqs: dict[str, int] = {}
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) >= 2:
                word = parts[0].strip()
                try:
                    freq = int(parts[1])
                except ValueError:
                    continue
                if word and freq > 0:
                    if freq > freqs.get(word, 0):
                        freqs[word] = freq
    return freqs


def parse_overwrite_pinyin(path: Path) -> dict[str, list[str]]:
    phrase_map: dict[str, list[str]] = {}
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.split("#", 1)[0].strip()
            if not s or ":" not in s:
                continue
            text_raw, py_raw = s.split(":", 1)
            text = text_raw.split("_", 1)[0].strip()
            if not (2 <= len(text) <= 8) or not all(is_cjk(c) for c in text):
                continue
            syls = [normalize_syllable(t) for t in py_raw.split()]
            syls = [x for x in syls if x]
            if len(syls) == len(text) and text not in phrase_map:
                phrase_map[text] = syls
    return phrase_map


def parse_hanlp_pinyin(path: Path) -> dict[str, list[str]]:
    phrase_map: dict[str, list[str]] = {}
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not s or "=" not in s:
                continue
            text, py_raw = s.split("=", 1)
            text = text.strip()
            if not (2 <= len(text) <= 8) or not all(is_cjk(c) for c in text):
                continue
            syls = [normalize_syllable(t) for t in py_raw.split(",")]
            syls = [x for x in syls if x]
            if len(syls) == len(text) and text not in phrase_map:
                phrase_map[text] = syls
    return phrase_map


def parse_hanlp_core(path: Path) -> tuple[dict[str, int], set[str]]:
    """Return scaled HanLP word frequencies and set of nominal words."""
    freqs: dict[str, int] = {}
    nouns: set[str] = set()
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 3:
                continue
            word = parts[0].strip()
            if not word or len(word) > 8 or not all(is_cjk(c) for c in word):
                continue
            total = 0
            is_noun = False
            i = 1
            while i + 1 < len(parts):
                pos = parts[i]
                try:
                    cnt = int(parts[i + 1])
                except ValueError:
                    i += 2
                    continue
                total += cnt
                if pos.startswith("n"):
                    is_noun = True
                i += 2
            if total <= 0:
                continue
            # Scale HanLP counts conservatively (~1..1M -> ~10..70k) so rare verbs (e.g. cnt=20)
            # stay below Jieba / rare-compound thresholds while frequent modern nouns still surface.
            scaled = max(15, min(70_000, total * 2))
            if scaled > freqs.get(word, 0):
                freqs[word] = scaled
            if is_noun:
                nouns.add(word)
    return freqs, nouns


def parse_hanlp_modern_ext(path: Path) -> dict[str, int]:
    """Parse HanLP 现代汉语补充词库.txt (word\\tpos\\tfreq), excluding noisy foreign transliterations."""
    entries: dict[str, int] = {}
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 3:
                continue
            word = parts[0].strip()
            if not (2 <= len(word) <= 6) or not all(is_cjk(c) for c in word):
                continue
            pos = parts[1].strip()
            if not pos or pos == "nrf" or pos[0] not in ("n", "v", "a", "i", "l"):
                continue
            try:
                cnt = int(parts[2])
            except ValueError:
                continue
            if cnt < 60:
                continue
            w = max(20, min(360, int(round(20 + 95 * math.log10(cnt + 1)))))
            if w > entries.get(word, 0):
                entries[word] = w
    return entries


def parse_thuocl_file(
    path: Path, max_w: int, boost: float, min_freq: int = 150
) -> list[tuple[str, int]]:
    items: list[tuple[str, int]] = []
    with path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            parts = s.split()
            if len(parts) < 2:
                continue
            word = parts[0].strip()
            if not (2 <= len(word) <= 8) or not all(is_cjk(c) for c in word):
                continue
            try:
                freq = int(parts[1])
            except ValueError:
                continue
            if freq <= 0:
                continue
            # Keep tail terms present without ever letting obscure <1k Sogou entries overtake common words.
            if freq < min_freq:
                scaled = max(12, min(45, freq // 5))
            else:
                log_val = math.log10(freq + 1.0)
                norm = max(0.0, min(1.0, (log_val - 2.2) / 4.2))
                scaled = int(round((25 + (max_w - 25) * (norm ** 2.35)) * boost))
                scaled = max(25, min(max_w, scaled))
            items.append((word, scaled))
    return items


def read_core_version(repo_root: Path) -> str:
    cargo_toml = repo_root / "core-rust" / "tact-core" / "Cargo.toml"
    try:
        text = cargo_toml.read_text(encoding="utf-8")
        m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
        if m:
            return m.group(1).strip()
    except OSError:
        pass
    return "0.9.1"


def main() -> int:
    parser = argparse.ArgumentParser(description="Build TactInput V2 base_zh.tactdict, base_en.tactdict, and built-in topic packs")
    parser.add_argument("--force-download", action="store_true")
    parser.add_argument("--max-zh-entries", type=int, default=520_000)
    parser.add_argument("--pack-version", type=str, default=None)
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    assets_dir = repo_root / "assets" / "dicts"
    cache_dir = repo_root / "target" / "dict-sources"
    cache_dir.mkdir(parents=True, exist_ok=True)

    print("1/6 Downloading permissive open-source lexicons (cached in target/dict-sources/)...")
    downloaded: dict[str, Path] = {}
    for name, url in SOURCES.items():
        print(f"  -> {name}")
        downloaded[name] = download_with_retry(url, cache_dir / name, force=args.force_download)
        time.sleep(0.05)

    print("2/6 Parsing character pinyin, rime-pinyin-simp, jieba, HanLP, THUOCL, AdminDiv & phrase pinyin...")
    opencc_st = parse_opencc_char_map(downloaded["STCharacters.txt"])
    opencc_ts = parse_opencc_char_map(downloaded["TSCharacters.txt"])
    trad_only_chars: set[str] = {
        t
        for t, s in opencc_ts.items()
        if t != s
        and t not in opencc_st
        and ((not is_gb2312(t)) or (t in OPENCC_GB2312_TRAD_ONLY_KEEP))
    }

    def has_trad_only(text: str) -> bool:
        return any(c in trad_only_chars for c in text)

    char_map = parse_pinyin_data(downloaded["pinyin.txt"])
    jieba_freq = parse_jieba_freq(downloaded["jieba_dict.txt"])
    jieba_big_freq = parse_jieba_freq(downloaded["jieba_dict_big.txt"])
    hanlp_freq, hanlp_nouns = parse_hanlp_core(downloaded["hanlp_core.txt"])
    hanlp_modern_ext = parse_hanlp_modern_ext(downloaded["hanlp_modern_ext.txt"])
    overwrite_py = parse_overwrite_pinyin(downloaded["overwrite.txt"])
    hanlp_py = parse_hanlp_pinyin(downloaded["hanlp_pinyin.txt"])

    # Store (text, space_syllables) -> weight
    zh_entries: dict[tuple[str, str], int] = {}
    filtered_trad_zh = 0

    def add_zh(text: str, syl_list: list[str], weight: int, override: bool = False) -> None:
        nonlocal filtered_trad_zh
        if not text or not syl_list:
            return
        if has_trad_only(text):
            filtered_trad_zh += 1
            return
        if len(text) > 12 or len(syl_list) > 12:
            return
        syl_str = " ".join(syl_list)
        key = (text, syl_str)
        if override or weight > zh_entries.get(key, 0):
            zh_entries[key] = weight

    # 2a. rime-pinyin-simp (Apache-2.0) — two-pass per-reading share blending + polyphone share tracking
    ps_raw: dict[str, list[tuple[list[str], float, bool]]] = {}
    in_body = False
    with downloaded["pinyin_simp.dict.yaml"].open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not in_body:
                if s == "...":
                    in_body = True
                continue
            if not s or s.startswith("#"):
                continue
            parts = line.rstrip("\r\n").split("\t")
            if len(parts) < 2:
                continue
            text = parts[0].strip()
            syls = [normalize_syllable(t) for t in parts[1].split()]
            syls = [x for x in syls if x]
            if not syls or not all(is_cjk(c) for c in text) or has_trad_only(text):
                continue
            raw_val = 100.0
            is_pct = False
            if len(parts) >= 3:
                w_str = parts[2].strip()
                if w_str.endswith("%"):
                    try:
                        raw_val = max(0.0, min(1.0, float(w_str[:-1]) / 100.0))
                        is_pct = True
                    except ValueError:
                        raw_val = 100.0
                else:
                    try:
                        raw_val = float(w_str)
                    except ValueError:
                        raw_val = 100.0
            ps_raw.setdefault(text, []).append((syls, raw_val, is_pct))

    # Build modern_freq combining Jieba + scaled HanLP without letting HanLP inflate core 1-char particles
    modern_freq: dict[str, int] = dict(jieba_freq)
    ps_chars: set[str] = {t for t in ps_raw if len(t) == 1}
    ps_texts: set[str] = set(ps_raw.keys())
    for word, bfreq in jieba_big_freq.items():
        if word not in modern_freq and all(c in ps_chars for c in word):
            modern_freq[word] = max(20, bfreq // 2)
    for word, hfreq in hanlp_freq.items():
        if len(word) >= 2 and all(c in ps_chars for c in word):
            # Only let HanLP enrich words missing or strong in modern corpus, without inflating Jieba rare verbs
            if word in jieba_freq and jieba_freq[word] < 100 and hfreq < 400:
                continue
            if word in hanlp_nouns:
                modern_freq[word] = max(modern_freq.get(word, 0), min(32_000, hfreq))
            elif hfreq >= 100:
                modern_freq[word] = max(modern_freq.get(word, 0), min(12_000, hfreq // 2))

    # Populate primary base entries from rime-pinyin-simp AND record best reading per phrase/char
    ps_best_phrase: dict[str, tuple[list[str], int]] = {}
    char_primary_reading: dict[str, tuple[str, float]] = {}

    for text, readings in ps_raw.items():
        jf = jieba_freq.get(text, 0)
        mf = modern_freq.get(text, 0)
        effective_f = jf if jf > 0 else mf
        total_non_pct = sum(max(0.0, rv) for _, rv, ip in readings if not ip)
        n_readings = max(1, len(readings))

        char_scores: list[tuple[str, float]] = []
        for syls, rv, is_pct in readings:
            if is_pct:
                base_total = effective_f if effective_f > 0 else 1000
                w = max(10, int(round(base_total * rv)))
                char_scores.append((syls[0], rv))
            else:
                raw_int = int(round(rv))
                if raw_int <= 0:
                    w = 10
                else:
                    share = (rv / total_non_pct) if total_non_pct > 0 else (1.0 / n_readings)
                    jf_share = int(round(effective_f * share))
                    if raw_int >= 100 and jf_share > raw_int:
                        w = min(220_000, jf_share)
                    else:
                        w = max(10, raw_int)
                    char_scores.append((syls[0], share))
            add_zh(text, syls, w)
            if len(text) >= 2 and len(syls) == len(text):
                prev_best = ps_best_phrase.get(text)
                if prev_best is None or w > prev_best[1]:
                    ps_best_phrase[text] = (syls, w)

        if len(text) == 1 and char_scores:
            char_scores.sort(key=lambda x: x[1], reverse=True)
            char_primary_reading[text] = char_scores[0]

    # Compute modern character frequency to recognize archaic characters cleanly
    char_modern_freq: dict[str, int] = {}
    for ch in ps_chars:
        char_modern_freq[ch] = max(jieba_freq.get(ch, 0), hanlp_freq.get(ch, 0) // 4)
    for word, wfreq in modern_freq.items():
        if len(word) >= 2 and wfreq >= 30 and all(c in ps_chars for c in word):
            for c in word:
                char_modern_freq[c] = max(char_modern_freq.get(c, 0), min(5000, wfreq))

    # 2b. Full Unicode Hanzi coverage from mozillazg/pinyin-data without inflating unlisted archaic readings
    uv_siblings = {"lue": "lve", "lve": "lue", "nue": "nve", "nve": "nue"}
    for ch, syls in char_map.items():
        if not is_cjk(ch) or ch in trad_only_chars:
            continue
        jf = jieba_freq.get(ch, 0)
        in_ps = ch in ps_chars
        ext_a = is_cjk_ext_a(ch)
        for idx, syl in enumerate(syls):
            key = (ch, syl)
            if in_ps:
                if key in zh_entries:
                    continue
                alt = uv_siblings.get(syl)
                if alt and (ch, alt) in zh_entries:
                    base_w = zh_entries[(ch, alt)]
                else:
                    base_w = max(8, 18 - idx * 3)
            elif ext_a and jf == 0:
                # Suppress obscure CJK Extension-A rare glyphs (e.g. 彂/勶) behind BMP characters.
                base_w = max(1, 4 - idx)
            else:
                capped_jf = min(100, jf)
                base_w = (
                    max(30, capped_jf // (idx + 1))
                    if capped_jf > 0
                    else max(12, 40 - idx * 10)
                )
            add_zh(ch, [syl], base_w)

    # Load curated_nouns.txt & curated_zh.txt phrase readings early for polyphone resolution priority,
    # while applying their final override weights AFTER all corpus merges.
    curated_noun_rows: list[tuple[str, list[str], int]] = []
    curated_zh_rows: list[tuple[str, list[str], int]] = []
    curated_phrase_py: dict[str, list[str]] = {}

    def read_curated_file(path: Path, default_w: int) -> list[tuple[str, list[str], int]]:
        rows: list[tuple[str, list[str], int]] = []
        if not path.is_file():
            return rows
        with path.open("r", encoding="utf-8") as f:
            for line in f:
                s = line.strip()
                if not s or s.startswith("#"):
                    continue
                parts = s.split("\t")
                if len(parts) < 2:
                    continue
                text = parts[0].strip()
                syls = [normalize_syllable(t) for t in parts[1].split()]
                syls = [x for x in syls if x]
                w = int(parts[2]) if len(parts) >= 3 else default_w
                if text and syls:
                    rows.append((text, syls, w))
                    if len(text) == len(syls) and all(is_cjk(c) for c in text):
                        curated_phrase_py.setdefault(text, syls)
        return rows

    curated_noun_rows = read_curated_file(assets_dir / "curated_nouns.txt", 30_000)
    curated_zh_rows = read_curated_file(assets_dir / "curated_zh.txt", 150_000)

    # 2c. Parse large_pinyin.txt to build fallback phrase pinyin lookup
    large_pinyin_map: dict[str, list[str]] = {}
    large_pinyin_rows: list[tuple[str, list[str]]] = []
    with downloaded["large_pinyin.txt"].open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#") or ":" not in s:
                continue
            text_raw, py_raw = s.split(":", 1)
            text = text_raw.strip()
            if not (2 <= len(text) <= 8) or not all(is_cjk(c) for c in text):
                continue
            syls = [normalize_syllable(t) for t in py_raw.split()]
            syls = [x for x in syls if x]
            if len(syls) != len(text):
                continue
            large_pinyin_map.setdefault(text, syls)
            large_pinyin_rows.append((text, syls))

    def resolve_phrase_pinyin(word: str) -> list[str] | None:
        if word in curated_phrase_py:
            return curated_phrase_py[word]
        if word in overwrite_py:
            return overwrite_py[word]
        if word in ps_best_phrase:
            return ps_best_phrase[word][0]
        if word in large_pinyin_map:
            return large_pinyin_map[word]
        if word in hanlp_py:
            return hanlp_py[word]
        if not all(c in ps_chars for c in word):
            return None
        # Polyphone-safe synthesis from dominant single-char readings only
        out: list[str] = []
        for c in word:
            if c in SAFE_CHAR_DEFAULT:
                out.append(SAFE_CHAR_DEFAULT[c])
                continue
            if c in RISKY_POLYPHONES:
                return None
            cm = char_map.get(c, [])
            if len(cm) == 1:
                out.append(cm[0])
                continue
            prim = char_primary_reading.get(c)
            if prim and prim[1] >= 0.88:
                out.append(prim[0])
                continue
            return None
        return out if len(out) == len(word) else None

    # 2d. Integrate modern open-source noun corpora (THUOCL + HanLP + Administrative Divisions + large_pinyin + xinhua)
    extra_phrases: list[tuple[str, list[str], int]] = []

    # large_pinyin.txt (with modern_freq, suppressing rare/archaic zero-freq 2-char noise)
    for text, syls in large_pinyin_rows:
        if (text, " ".join(syls)) in zh_entries:
            continue
        mf = modern_freq.get(text, 0)
        if text in ps_texts:
            w = max(25, min(50_000, mf // 4)) if mf > 0 else 18
            extra_phrases.append((text, syls, w))
        elif mf > 0:
            w = max(45, min(140_000, mf))
            extra_phrases.append((text, syls, w))
        elif len(text) <= 4 and all(c in ps_chars for c in text):
            min_cf = min(char_modern_freq.get(c, 0) for c in text)
            if len(text) == 2 and min_cf < 120:
                continue
            extra_phrases.append((text, syls, 8 if len(text) == 2 else 10))

    # THUOCL — Sogou-frequency domain nouns (MIT License)
    # Apply domain-jargon caps on 2-char entries so niche car/finance/IT abbreviations (e.g. 前保/多重/连网)
    # do not override everyday general words in BaseZh.
    thuocl_added = 0
    for fname, max_w, boost, min_freq in THUOCL_CORE_DOMAINS + THUOCL_SPECIALIZED_DOMAINS:
        is_niche_domain = fname in (
            "thuocl_car.txt",
            "thuocl_caijing.txt",
            "thuocl_law.txt",
            "thuocl_diming.txt",
            "thuocl_animal.txt",
            "thuocl_lishimingren.txt",
            "thuocl_poem.txt",
            "thuocl_medical.txt",
        )
        for word, scaled_w in parse_thuocl_file(downloaded[fname], max_w, boost, min_freq=min_freq):
            if not all(c in ps_chars for c in word):
                continue
            syls = resolve_phrase_pinyin(word)
            if not syls:
                continue
            if len(word) == 2:
                if word not in ps_texts:
                    scaled_w = min(scaled_w, 800 if is_niche_domain else 1_600)
                else:
                    scaled_w = min(scaled_w, 3_000 if is_niche_domain else 4_500)
            extra_phrases.append((word, syls, scaled_w))
            thuocl_added += 1

    # HanLP CoreNatureDictionary nouns missing from jieba/pinyin_simp + HanLP 现代汉语补充词库
    hanlp_added = 0
    for word, hfreq in hanlp_freq.items():
        if not (2 <= len(word) <= 6) or word in ps_texts or not all(c in ps_chars for c in word):
            continue
        if hfreq < 100:
            continue
        syls = resolve_phrase_pinyin(word)
        if not syls:
            continue
        cap = 28_000 if word in hanlp_nouns else 10_000
        extra_phrases.append((word, syls, max(25, min(cap, hfreq))))
        hanlp_added += 1

    for word, hw in hanlp_modern_ext.items():
        if word in ps_texts or not all(c in ps_chars for c in word):
            continue
        syls = resolve_phrase_pinyin(word)
        if syls:
            extra_phrases.append((word, syls, hw))
            hanlp_added += 1

    # China Administrative Divisions (provinces, cities, counties/districts, HK-MO-TW)
    admindiv_added = 0

    def add_admin_place(
        raw_name: str, weight: int, strip_suffixes: tuple[str, ...], short_mult: float = 1.05
    ) -> None:
        nonlocal admindiv_added
        name = raw_name.strip()
        if not name or name in ADMIN_GENERIC_SKIP or not (2 <= len(name) <= 8) or not all(is_cjk(c) for c in name):
            return
        variants = [(name, weight)]
        for suf in strip_suffixes:
            if name.endswith(suf) and len(name) - len(suf) >= 2:
                short = name[: -len(suf)]
                if short not in ADMIN_GENERIC_SKIP:
                    variants.append((short, int(round(weight * short_mult))))
                break
        for vname, vw in variants:
            syls = resolve_phrase_pinyin(vname)
            if syls:
                extra_phrases.append((vname, syls, vw))
                admindiv_added += 1

    try:
        for item in json.loads(downloaded["admindiv_provinces.json"].read_text(encoding="utf-8")):
            add_admin_place(item.get("name", ""), 32_000, ("特别行政区", "维吾尔自治区", "壮族自治区", "回族自治区", "自治区", "省", "市"), 1.15)
        for item in json.loads(downloaded["admindiv_cities.json"].read_text(encoding="utf-8")):
            cname = (item.get("name") or "").strip()
            cshort = cname[:-1] if cname.endswith("市") and len(cname) >= 3 else cname
            city_pop = max(modern_freq.get(cname, 0), modern_freq.get(cshort, 0))
            city_w = 5_000 + min(25_000, city_pop)
            add_admin_place(cname, city_w, ("自治州", "地区", "林区", "盟", "市"), 0.90)
        for item in json.loads(downloaded["admindiv_areas.json"].read_text(encoding="utf-8")):
            add_admin_place(item.get("name", ""), 300, ("自治县", "新区", "区", "县", "市"), 0.60)
        hk_tree = json.loads(downloaded["admindiv_hkmotw.json"].read_text(encoding="utf-8"))

        def walk_hkmotw(node: object, depth: int) -> None:
            if isinstance(node, dict):
                for k, v in node.items():
                    w = 24_000 if depth == 0 else 1_200
                    add_admin_place(k, w, ("特别行政区", "县", "市", "区"), 0.85 if depth > 0 else 1.0)
                    walk_hkmotw(v, depth + 1)
            elif isinstance(node, list):
                for entry in node:
                    if isinstance(entry, str):
                        add_admin_place(entry, 250, ("区", "市", "乡", "镇"), 0.60)

        walk_hkmotw(hk_tree, 0)
    except Exception as exc:
        print(f"  WARN: skipping AdminDiv JSON: {exc}")

    # chinese-xinhua idioms
    try:
        idioms = json.loads(downloaded["xinhua_idiom.json"].read_text(encoding="utf-8", errors="ignore"))
        for item in idioms:
            word = (item.get("word") or "").strip()
            py_raw = (item.get("pinyin") or "").strip()
            if not (3 <= len(word) <= 8) or not all(c in ps_chars for c in word):
                continue
            syls = [normalize_syllable(t) for t in py_raw.replace("\u3000", " ").split()]
            syls = [x for x in syls if x]
            if len(syls) != len(word) or (word, " ".join(syls)) in zh_entries:
                continue
            mf = modern_freq.get(word, 0)
            idiom_w = (max(24, min(90_000, mf)) if mf >= 20 else mf + 14) if mf > 0 else 12
            extra_phrases.append((word, syls, idiom_w))
    except Exception as exc:
        print(f"  WARN: skipping xinhua_idiom.json: {exc}")

    # chinese-xinhua ci.json — suppress archaic rare-char zero-frequency 2-char compounds aggressively
    try:
        cis = json.loads(downloaded["xinhua_ci.json"].read_text(encoding="utf-8", errors="ignore"))
        for item in cis:
            word = (item.get("ci") or "").strip()
            if not (2 <= len(word) <= 6) or not all(c in ps_chars for c in word):
                continue
            if word in ps_texts:
                continue
            mf = modern_freq.get(word, 0)
            if mf == 0 and any(char_modern_freq.get(c, 0) < 150 for c in word):
                continue
            syls = large_pinyin_map.get(word)
            if syls is None:
                cand = [char_map.get(c, []) for c in word]
                if all(len(alts) == 1 for alts in cand):
                    syls = [alts[0] for alts in cand]
            if not syls or len(syls) != len(word):
                continue
            if (word, " ".join(syls)) in zh_entries:
                continue
            ci_w = (max(20, min(110_000, mf)) if mf >= 20 else mf + 10) if mf > 0 else 6
            extra_phrases.append((word, syls, ci_w))
    except Exception as exc:
        print(f"  WARN: skipping xinhua_ci.json: {exc}")

    print(f"    Added pools: THUOCL={thuocl_added}, HanLP={hanlp_added}, AdminDiv={admindiv_added}, total extra={len(extra_phrases)}")
    extra_phrases.sort(key=lambda x: x[2], reverse=True)
    for text, syls, w in extra_phrases:
        if len(zh_entries) >= args.max_zh_entries:
            break
        add_zh(text, syls, w)

    # 2e. Apply curated modern nouns + everyday disambiguation seeds LAST (curated_zh wins overlaps)
    for text, syls, w in curated_noun_rows:
        add_zh(text, syls, w, override=True)
    for text, syls, w in curated_zh_rows:
        add_zh(text, syls, w, override=True)

    print(f"3/6 Writing merged Chinese lexicon ({len(zh_entries)} entries, filtered_trad_only={filtered_trad_zh}) and Bigram table...")
    merged_zh_path = cache_dir / "merged_zh.txt"
    with merged_zh_path.open("w", encoding="utf-8") as out:
        for (text, syl_str), weight in zh_entries.items():
            out.write(f"{text}\t{syl_str}\t{weight}\n")

    # Derive bigram transitions: HanLP real statistical ngrams + multi-char Jieba splits + curated_bigrams.tsv
    bigrams: dict[tuple[str, str], int] = {}
    word_max_weight: dict[str, int] = {}
    for (text, _), weight in zh_entries.items():
        if weight > word_max_weight.get(text, 0):
            word_max_weight[text] = weight

    # 3a. HanLP CoreNatureDictionary.ngram.mini.txt (capped per-prev to keep compact & fast)
    hanlp_bg_by_prev: dict[str, list[tuple[int, str]]] = {}
    with downloaded["hanlp_ngram.txt"].open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not s or "@" not in s:
                continue
            parts = s.split("\t")
            if len(parts) < 2:
                continue
            pair = parts[0]
            try:
                cnt = int(parts[1])
            except ValueError:
                continue
            if cnt < 5:
                continue
            prev_w, next_w = pair.split("@", 1)
            if (
                not prev_w
                or not next_w
                or not (1 <= len(prev_w) <= 4)
                or not (1 <= len(next_w) <= 4)
                or not all(is_cjk(c) for c in prev_w)
                or not all(is_cjk(c) for c in next_w)
                or has_trad_only(prev_w)
                or has_trad_only(next_w)
            ):
                continue
            if word_max_weight.get(prev_w, 0) < 200 or word_max_weight.get(next_w, 0) < 200:
                continue
            hanlp_bg_by_prev.setdefault(prev_w, []).append((cnt, next_w))

    hanlp_bg_flat: list[tuple[int, str, str]] = []
    for prev_w, edges in hanlp_bg_by_prev.items():
        edges.sort(reverse=True)
        for cnt, next_w in edges[:20]:
            hanlp_bg_flat.append((cnt, prev_w, next_w))
    hanlp_bg_flat.sort(reverse=True)
    for cnt, prev_w, next_w in hanlp_bg_flat[:125_000]:
        sc = min(3_200, max(45, cnt * 2))
        k = (prev_w, next_w)
        bigrams[k] = max(bigrams.get(k, 0), sc)

    # 3b. Jieba & phrase-split statistical bigrams
    for word, freq in jieba_freq.items():
        if not all(is_cjk(c) for c in word) or has_trad_only(word):
            continue
        wlen = len(word)
        if wlen == 2 and freq >= 80:
            left, right = word[:1], word[1:]
            if word_max_weight.get(left, 0) >= 800 and word_max_weight.get(right, 0) >= 800:
                k = (left, right)
                bigrams[k] = max(bigrams.get(k, 0), min(450, max(20, freq // 20)))
        elif wlen == 4 and freq >= 2:
            left, right = word[:2], word[2:]
            lw = word_max_weight.get(left, 0)
            rw = word_max_weight.get(right, 0)
            if (freq >= 20 and lw > 0 and rw > 0) or (lw >= 50 and rw >= 50):
                k = (left, right)
                bigrams[k] = max(bigrams.get(k, 0), min(2400, max(35, freq // 2)))
        elif wlen == 3 and freq >= 60:
            splits = (
                (word[:1], word[1:], min(550, max(30, freq // 5))),
                (word[:2], word[2:], min(550, max(30, freq // 5))),
            )
            for left, right, sc in splits:
                if (
                    len(left) > 1 or left in ("在", "从", "对", "向", "把", "被", "将", "给", "和", "与", "更", "最", "很", "太", "真", "不", "没", "别", "可", "能", "会", "要", "去", "来", "吃", "喝", "看", "听", "写", "做", "买", "打", "开", "关", "发", "点", "多", "少", "大", "小", "新", "老")
                ) and word_max_weight.get(left, 0) >= 250 and word_max_weight.get(right, 0) >= 250:
                    k = (left, right)
                    bigrams[k] = max(bigrams.get(k, 0), sc)
        elif wlen in (5, 6) and freq >= 5:
            if wlen == 5:
                splits = (
                    (word[:2], word[2:], min(1400, max(40, freq // 2))),
                    (word[:3], word[3:], min(1400, max(40, freq // 2))),
                )
            else:
                splits = (
                    (word[:2], word[2:], min(1400, max(40, freq // 2))),
                    (word[:3], word[3:], min(1400, max(40, freq // 2))),
                    (word[:2], word[2:4], min(1100, max(40, freq // 3))),
                    (word[2:4], word[4:], min(1100, max(40, freq // 3))),
                )
            for left, right, sc in splits:
                if word_max_weight.get(left, 0) >= 120 and word_max_weight.get(right, 0) >= 120:
                    k = (left, right)
                    bigrams[k] = max(bigrams.get(k, 0), sc)

    for (text, _), weight in zh_entries.items():
        if len(text) == 4 and weight >= 120 and all(is_cjk(c) for c in text):
            left, right = text[:2], text[2:]
            if word_max_weight.get(left, 0) >= 150 and word_max_weight.get(right, 0) >= 150:
                k = (left, right)
                bigrams[k] = max(bigrams.get(k, 0), min(1800, max(35, weight // 4)))

    # 3c. Curated bigrams win unconditionally
    with (assets_dir / "curated_bigrams.tsv").open("r", encoding="utf-8") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            parts = s.split("\t")
            if len(parts) >= 3:
                p_tok, n_tok = parts[0].strip(), parts[1].strip()
                if not has_trad_only(p_tok) and not has_trad_only(n_tok):
                    bigrams[(p_tok, n_tok)] = int(parts[2])

    merged_bg_path = cache_dir / "merged_bigrams.tsv"
    with merged_bg_path.open("w", encoding="utf-8") as out:
        for (p, n), cnt in bigrams.items():
            out.write(f"{p}\t{n}\t{cnt}\n")

    print("4/6 Building merged English lexicon (google 20k + curated real-case tech/brand/office nouns)...")
    pinyin_noise_3 = {
        "shi", "zhe", "sha", "shu", "chu", "zhu", "zha", "zhi", "ren", "hen",
        "wen", "fen", "gen", "ken", "sen", "bai", "cai", "dai", "gai", "hai",
        "kai", "lai", "mai", "nai", "pai", "sai", "tai", "wai", "zai", "bao",
        "cao", "dao", "gao", "hao", "kao", "lao", "mao", "nao", "pao", "sao",
        "tao", "yao", "zao", "bei", "dei", "fei", "gei", "hei", "kei", "lei",
        "mei", "nei", "pei", "sei", "wei", "zei", "dan", "gan", "han", "kan",
        "lan", "nan", "san", "wan", "yan", "zan", "jin", "lin", "min", "nin",
        "qin", "xin", "yin", "bie", "jie", "mie", "nie", "qie", "xie", "diu",
        "jiu", "liu", "miu", "niu", "qiu", "xiu", "cou", "dou", "fou", "gou",
        "hou", "kou", "lou", "mou", "nou", "pou", "rou", "sou", "tou",
    }
    en_entries: dict[tuple[str, str], int] = {}
    with downloaded["en_20k.txt"].open("r", encoding="utf-8", errors="ignore") as f:
        for rank, line in enumerate(f):
            word = line.strip()
            if not word or not word.isascii():
                continue
            key = RE_NON_ALNUM.sub("", word.lower())
            if not key or len(key) <= 2 or key in pinyin_noise_3:
                continue
            weight = max(1_000, 80_000 - rank * 3)
            en_entries[(word, key)] = weight

    with (assets_dir / "curated_en.txt").open("r", encoding="utf-8") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            parts = s.split("\t")
            if len(parts) >= 2:
                word = parts[0].strip()
                key = parts[1].strip().lower()
                w = int(parts[2]) if len(parts) >= 3 else 200_000
                en_entries[(word, key)] = max(en_entries.get((word, key), 0), w)

    merged_en_path = cache_dir / "merged_en.txt"
    with merged_en_path.open("w", encoding="utf-8") as out:
        for (word, key), w in en_entries.items():
            out.write(f"{word}\t{key}\t{w}\n")

    print("5/6 Compiling base_zh.tactdict & base_en.tactdict via tact-dict-builder (release)...")
    env = os.environ.copy()
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    if cargo_bin not in env.get("PATH", ""):
        env["PATH"] = f"{cargo_bin}{os.pathsep}{env.get('PATH', '')}"
    cargo_exe = shutil.which("cargo", path=env["PATH"]) or "cargo"

    base_zh_out = assets_dir / "base_zh.tactdict"
    base_en_out = assets_dir / "base_en.tactdict"
    builder_manifest = repo_root / "tools" / "tact-dict-builder" / "Cargo.toml"

    subprocess.run(
        [
            cargo_exe, "build", "--release",
            "--manifest-path", str(builder_manifest),
        ],
        check=True,
        env=env,
    )
    meta_raw = subprocess.check_output(
        [cargo_exe, "metadata", "--manifest-path", str(builder_manifest), "--no-deps", "--format-version", "1"],
        env=env,
        text=True,
    )
    target_dir = Path(json.loads(meta_raw)["target_directory"])
    builder_exe = target_dir / "release" / ("tact-dict-builder.exe" if os.name == "nt" else "tact-dict-builder")

    t0 = time.perf_counter()
    subprocess.run(
        [
            str(builder_exe), "compile",
            "--input", str(merged_zh_path),
            "--bigram", str(merged_bg_path),
            "--kind", "base-zh",
            "--bias", "0",
            "--output", str(base_zh_out),
        ],
        check=True,
        env=env,
    )
    zh_elapsed = time.perf_counter() - t0

    t1 = time.perf_counter()
    subprocess.run(
        [
            str(builder_exe), "compile",
            "--input", str(merged_en_path),
            "--kind", "base-en",
            "--bias", "0",
            "--output", str(base_en_out),
        ],
        check=True,
        env=env,
    )
    en_elapsed = time.perf_counter() - t1

    print(f"DONE in {zh_elapsed:.2f}s (base_zh) + {en_elapsed:.2f}s (base_en).")
    subprocess.run([str(builder_exe), "inspect", str(base_zh_out), "--query", "liangge"], check=True, env=env)
    subprocess.run([str(builder_exe), "inspect", str(base_en_out), "--query", "github"], check=True, env=env)

    print("6/6 Compiling built-in domain topic packs (Games, Tech/Digital, AI/LLM) + builtin_manifest.json...")
    packs_src_dir = assets_dir / "packs"
    builtin_root = assets_dir / "builtin"
    builtin_packs_dir = builtin_root / "packs"
    builtin_packs_dir.mkdir(parents=True, exist_ok=True)
    for old_pack in builtin_packs_dir.glob("*.tactdict"):
        old_pack.unlink()

    builtin_ids = ("builtin-games", "builtin-tech-digital", "builtin-ai-llm")
    for pack_id in builtin_ids:
        src_txt = packs_src_dir / f"{pack_id}.txt"
        if not src_txt.is_file():
            raise FileNotFoundError(f"Missing built-in dictionary source: {src_txt}")
        out_pack = builtin_packs_dir / f"{pack_id}.tactdict"
        subprocess.run(
            [
                str(builder_exe), "compile",
                "--input", str(src_txt),
                "--kind", "topic",
                "--bias", "-1000",
                "--output", str(out_pack),
            ],
            check=True,
            env=env,
        )

    pack_version = (args.pack_version or "").strip() or read_core_version(repo_root)
    dict_meta_json = packs_src_dir / "meta.json"
    dict_manifest_out = builtin_root / "dict-manifest.json"
    builtin_manifest_out = builtin_packs_dir / "builtin_manifest.json"
    subprocess.run(
        [
            str(builder_exe), "build-manifest",
            "--dir", str(builtin_packs_dir),
            "--base-url", "https://github.com/asecond001/TactInput/releases/latest/download",
            "--out", str(dict_manifest_out),
            "--builtin-out", str(builtin_manifest_out),
            "--meta", str(dict_meta_json),
            "--pack-version", pack_version,
        ],
        check=True,
        env=env,
    )
    print(f"DONE built-in packs ({len(builtin_ids)} packs, version={pack_version}) -> {builtin_packs_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
