#!/usr/bin/env python3
"""Reproducible offline base dictionary builder for TactInput V2.

Downloads permissive (MIT / Apache-2.0) Chinese & English lexical corpora into
`target/dict-sources/`, normalizes Pinyin & frequencies, merges curated TactInput
seeds (`assets/dicts/curated_*.{txt,tsv}`), and compiles:
  - `assets/dicts/base_zh.tactdict` (~300k Chinese entries + Bigram table)
  - `assets/dicts/base_en.tactdict` (~20k+ English entries with real casing)
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

SOURCES = {
    "pinyin.txt": "https://raw.githubusercontent.com/mozillazg/pinyin-data/master/pinyin.txt",
    "pinyin_simp.dict.yaml": "https://raw.githubusercontent.com/rime/rime-pinyin-simp/master/pinyin_simp.dict.yaml",
    "large_pinyin.txt": "https://raw.githubusercontent.com/mozillazg/phrase-pinyin-data/master/large_pinyin.txt",
    "jieba_dict.txt": "https://raw.githubusercontent.com/fxsjy/jieba/master/jieba/dict.txt",
    "jieba_dict_big.txt": "https://raw.githubusercontent.com/fxsjy/jieba/master/extra_dict/dict.txt.big",
    "xinhua_idiom.json": "https://raw.githubusercontent.com/pwxcoo/chinese-xinhua/master/data/idiom.json",
    "xinhua_ci.json": "https://raw.githubusercontent.com/pwxcoo/chinese-xinhua/master/data/ci.json",
    "en_20k.txt": "https://raw.githubusercontent.com/first20hours/google-10000-english/master/20k.txt",
}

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


def download_with_retry(url: str, dest: Path, force: bool = False) -> Path:
    if dest.exists() and dest.stat().st_size > 1024 and not force:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    for attempt in range(1, 6):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "TactInput-DictBuilder/0.2.0"})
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
            if not line or line.startswith("#"):
                continue
            if "#" not in line or ":" not in line:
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
                    prev = freqs.get(word, 0)
                    if freq > prev:
                        freqs[word] = freq
    return freqs


def read_core_version(repo_root: Path) -> str:
    cargo_toml = repo_root / "core-rust" / "tact-core" / "Cargo.toml"
    try:
        text = cargo_toml.read_text(encoding="utf-8")
        m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
        if m:
            return m.group(1).strip()
    except OSError:
        pass
    return "0.6.1"


def main() -> int:
    parser = argparse.ArgumentParser(description="Build TactInput V2 base_zh.tactdict, base_en.tactdict, and built-in topic packs")
    parser.add_argument("--force-download", action="store_true")
    parser.add_argument("--max-zh-entries", type=int, default=550_000)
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
        time.sleep(0.15)

    print("2/6 Parsing character pinyin, rime-pinyin-simp, jieba (std+big), xinhua, and large_pinyin...")
    char_map = parse_pinyin_data(downloaded["pinyin.txt"])
    jieba_freq = parse_jieba_freq(downloaded["jieba_dict.txt"])
    jieba_big_freq = parse_jieba_freq(downloaded["jieba_dict_big.txt"])

    # Store (text, space_syllables) -> weight
    zh_entries: dict[tuple[str, str], int] = {}

    def add_zh(text: str, syl_list: list[str], weight: int, override: bool = False) -> None:
        if not text or not syl_list:
            return
        if len(text) > 12 or len(syl_list) > 12:
            return
        syl_str = " ".join(syl_list)
        key = (text, syl_str)
        if override or weight > zh_entries.get(key, 0):
            zh_entries[key] = weight

    # 2a. rime-pinyin-simp (Apache-2.0) — two-pass per-reading share blending so rare/archaic
    # secondary readings never inherit the primary reading's full Jieba frequency.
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
            if not syls or not all(is_cjk(c) for c in text):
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

    ps_chars: set[str] = set()
    ps_texts: set[str] = set()
    for text, readings in ps_raw.items():
        ps_texts.add(text)
        if len(text) == 1:
            ps_chars.add(text)
        jf = jieba_freq.get(text, 0)
        total_non_pct = sum(max(0.0, rv) for _, rv, ip in readings if not ip)
        n_readings = max(1, len(readings))
        for syls, rv, is_pct in readings:
            if is_pct:
                base_total = jf if jf > 0 else 1000
                w = max(10, int(round(base_total * rv)))
            else:
                raw_int = int(round(rv))
                if raw_int <= 0:
                    w = 10
                else:
                    share = (rv / total_non_pct) if total_non_pct > 0 else (1.0 / n_readings)
                    jf_share = int(round(jf * share))
                    if raw_int >= 100 and jf_share > raw_int:
                        w = min(220_000, jf_share)
                    else:
                        w = max(10, raw_int)
            add_zh(text, syls, w)

    # Merge simplified-only jieba_big frequencies without inflating rare traditional variants
    for word, bfreq in jieba_big_freq.items():
        if word not in jieba_freq and all(c in ps_chars for c in word):
            jieba_freq[word] = max(20, bfreq // 2)

    # 2b. Ensure full Unicode Hanzi coverage from mozillazg/pinyin-data without inflating
    # unlisted archaic/rare readings or Jieba UTF-8/GBK mojibake tokens.
    uv_siblings = {"lue": "lve", "lve": "lue", "nue": "nve", "nve": "nue"}
    for ch, syls in char_map.items():
        if not is_cjk(ch):
            continue
        jf = jieba_freq.get(ch, 0)
        in_ps = ch in ps_chars
        for idx, syl in enumerate(syls):
            key = (ch, syl)
            if in_ps:
                if key in zh_entries:
                    continue
                alt = uv_siblings.get(syl)
                if alt and (ch, alt) in zh_entries:
                    base_w = zh_entries[(ch, alt)]
                else:
                    base_w = max(10, 22 - idx * 3)
            else:
                capped_jf = min(150, jf)
                base_w = (
                    max(40, capped_jf // (idx + 1))
                    if capped_jf > 0
                    else max(25, 80 - idx * 20)
                )
            add_zh(ch, [syl], base_w)

    # 2c. Add large_pinyin + xinhua_idiom + unambiguous xinhua_ci phrases weighted by jieba frequency
    extra_phrases: list[tuple[str, list[str], int]] = []
    large_pinyin_map: dict[str, list[str]] = {}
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
            if (text, " ".join(syls)) in zh_entries:
                continue
            jf = jieba_freq.get(text, 0)
            if text in ps_texts:
                w = max(30, min(50_000, jf // 4)) if jf > 0 else 30
                extra_phrases.append((text, syls, w))
            elif jf > 0 or len(text) <= 4:
                lp_w = max(50, min(180_000, jf)) if jf > 0 else 24
                extra_phrases.append((text, syls, lp_w))

    # 2c-2. chinese-xinhua idioms (annotated pinyin directly in idiom.json)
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
            jf = jieba_freq.get(word, 0)
            idiom_w = (max(26, min(90_000, jf)) if jf >= 20 else jf + 18) if jf > 0 else 24
            extra_phrases.append((word, syls, idiom_w))
    except Exception as exc:
        print(f"  WARN: skipping xinhua_idiom.json: {exc}")

    # 2c-3. chinese-xinhua ci.json (~264k simplified compound words, aligned via large_pinyin or monophonic char_map)
    try:
        cis = json.loads(downloaded["xinhua_ci.json"].read_text(encoding="utf-8", errors="ignore"))
        for item in cis:
            word = (item.get("ci") or "").strip()
            if not (2 <= len(word) <= 6) or not all(c in ps_chars for c in word):
                continue
            if word in ps_texts:
                continue
            syls = large_pinyin_map.get(word)
            if syls is None:
                # Only synthesize from unambiguous monophonic simplified characters
                cand = [char_map.get(c, []) for c in word]
                if all(len(alts) == 1 for alts in cand):
                    syls = [alts[0] for alts in cand]
            if not syls or len(syls) != len(word):
                continue
            if (word, " ".join(syls)) in zh_entries:
                continue
            jf = jieba_freq.get(word, 0)
            ci_w = (max(24, min(120_000, jf)) if jf >= 20 else jf + 16) if jf > 0 else 20
            extra_phrases.append((word, syls, ci_w))
    except Exception as exc:
        print(f"  WARN: skipping xinhua_ci.json: {exc}")

    # Also cap rare 2c large_pinyin entries with zero jieba freq so archaic 2-char compounds never hijack common compositional phrases
    # (handled above in loop or clean check: keep len>=3 at 35+, len==2 jf==0 at 28)
    extra_phrases.sort(key=lambda x: x[2], reverse=True)
    for text, syls, w in extra_phrases:
        if len(zh_entries) >= args.max_zh_entries:
            break
        add_zh(text, syls, w)

    # 2d. Apply curated Chinese + mixed ZH-EN entries LAST (highest priority)
    curated_zh = assets_dir / "curated_zh.txt"
    with curated_zh.open("r", encoding="utf-8") as f:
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
            w = int(parts[2]) if len(parts) >= 3 else 150_000
            add_zh(text, syls, w, override=True)

    print(f"3/5 Writing merged Chinese lexicon ({len(zh_entries)} entries) and Bigram table...")
    merged_zh_path = cache_dir / "merged_zh.txt"
    with merged_zh_path.open("w", encoding="utf-8") as out:
        for (text, syl_str), weight in zh_entries.items():
            out.write(f"{text}\t{syl_str}\t{weight}\n")

    # Derive bigram transitions from multi-char jieba compound splitting + curated_bigrams.tsv (curated wins).
    bigrams: dict[tuple[str, str], int] = {}
    word_max_weight: dict[str, int] = {}
    for (text, _), weight in zh_entries.items():
        if weight > word_max_weight.get(text, 0):
            word_max_weight[text] = weight

    for word, freq in jieba_freq.items():
        if not all(is_cjk(c) for c in word):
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
        tlen = len(text)
        if tlen == 4 and weight >= 35 and all(is_cjk(c) for c in text):
            left, right = text[:2], text[2:]
            if word_max_weight.get(left, 0) >= 80 and word_max_weight.get(right, 0) >= 80:
                k = (left, right)
                bigrams[k] = max(bigrams.get(k, 0), min(1800, max(35, weight // 4)))

    with (assets_dir / "curated_bigrams.tsv").open("r", encoding="utf-8") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            parts = s.split("\t")
            if len(parts) >= 3:
                bigrams[(parts[0].strip(), parts[1].strip())] = int(parts[2])

    merged_bg_path = cache_dir / "merged_bigrams.tsv"
    with merged_bg_path.open("w", encoding="utf-8") as out:
        for (p, n), cnt in bigrams.items():
            out.write(f"{p}\t{n}\t{cnt}\n")

    print("4/5 Building merged English lexicon (google 20k + curated real-case tech nouns)...")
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
            # Rank 0..19999 -> weight 80_000 down to 1_000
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
                # Remove lowercase duplicate if curated real-case replaces it at higher weight
                en_entries[(word, key)] = max(en_entries.get((word, key), 0), w)

    merged_en_path = cache_dir / "merged_en.txt"
    with merged_en_path.open("w", encoding="utf-8") as out:
        for (word, key), w in en_entries.items():
            out.write(f"{word}\t{key}\t{w}\n")

    print("5/5 Compiling base_zh.tactdict & base_en.tactdict via tact-dict-builder (release)...")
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
